//! Channel pins: handlers/pin.go, services/pin_service.go and
//! repository/sqlite_pin.go (shared by both databases).
//!
//! A second pin of the same message fails PostgreSQL's unique index; Go
//! looks for SQLite's "UNIQUE constraint" text, which PostgreSQL never
//! writes, so the answer is a 500, here as there.

use super::repo::message_by_id;
use super::service::{can_read, channel_in_server};
use super::shared::{channel_perms, message_json, no_user, user_id};
use super::{Message, Messages, MessagesResult, PublicUser, internal, time_json};
use crate::db::wrap;
use crate::epoch_micros;
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::servers::perm;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use std::sync::Arc;

/// MaxPinsPerChannel.
const MAX_PINS: i64 = 50;

const PERM_PREFIX: &str = "failed to resolve channel permissions: ";

/// models.PinnedMessageWithDetails.
struct Pin {
    id: String,
    message_id: String,
    channel_id: String,
    pinned_by: String,
    /// None is the zero time (a read-back that failed).
    created_at: Option<i64>,
    message: Message,
    pinned_by_user: Option<PublicUser>,
}

impl Pin {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("message_id", &self.message_id)
            .str("channel_id", &self.channel_id)
            .str("pinned_by", &self.pinned_by)
            .raw("created_at", &time_json(self.created_at))
            .raw("message", &self.message.to_json());
        if let Some(u) = &self.pinned_by_user {
            o = o.raw("pinned_by_user", &u.to_json());
        }
        o.finish()
    }
}

fn null_scan(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("converting NULL {what} is unsupported").into())
}

/// The joined user columns at `at`: all nullable, the user only when the
/// id is there.
fn scan_user(row: &PgRow, at: usize) -> Result<Option<PublicUser>, sqlx::Error> {
    let Some(id) = row.try_get::<Option<String>, _>(at)? else {
        return Ok(None);
    };
    Ok(Some(PublicUser {
        id,
        username: row
            .try_get::<Option<String>, _>(at + 1)?
            .unwrap_or_default(),
        display_name: row.try_get(at + 2)?,
        avatar_url: row.try_get(at + 3)?,
        status: row
            .try_get::<Option<String>, _>(at + 4)?
            .unwrap_or_default(),
        custom_status: row.try_get(at + 5)?,
        created_at: row.try_get(at + 6)?,
    }))
}

/// scanPin: the message is the bare row (no reply, mentions, reactions or
/// E2EE columns) with an empty attachment list, which omitempty drops.
fn scan_pin(row: &PgRow) -> Result<Pin, sqlx::Error> {
    let created: Option<i64> = row.try_get(4)?;
    let message = Message {
        id: row
            .try_get::<Option<String>, _>(5)?
            .ok_or_else(|| null_scan("id"))?,
        channel_id: row
            .try_get::<Option<String>, _>(6)?
            .ok_or_else(|| null_scan("channel_id"))?,
        user_id: row
            .try_get::<Option<String>, _>(7)?
            .ok_or_else(|| null_scan("user_id"))?,
        content: row.try_get(8)?,
        edited_at: row
            .try_get::<Option<i64>, _>(9)?
            .map(|m| time_json(Some(m))),
        created_at: Some(
            row.try_get::<Option<i64>, _>(10)?
                .ok_or_else(|| null_scan("created_at"))?,
        ),
        author: scan_user(row, 11)?,
        ..Default::default()
    };
    Ok(Pin {
        id: row.try_get(0)?,
        message_id: row.try_get(1)?,
        channel_id: row.try_get(2)?,
        pinned_by: row.try_get(3)?,
        created_at: Some(created.ok_or_else(|| null_scan("created_at"))?),
        message,
        pinned_by_user: scan_user(row, 18)?,
    })
}

async fn pins_by_channel(conn: &mut PgConnection, channel: &str) -> Result<Vec<Pin>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT p.id, p.message_id, p.channel_id, p.pinned_by, ",
        epoch_micros!("p.created_at"),
        ", m.id, m.channel_id, m.user_id, m.content, ",
        epoch_micros!("m.edited_at"),
        ", ",
        epoch_micros!("m.created_at"),
        ", u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
        epoch_micros!("u.created_at"),
        ", pb.id, pb.username, pb.display_name, pb.avatar_url, pb.status, pb.custom_status, ",
        epoch_micros!("pb.created_at"),
        " FROM pinned_messages p LEFT JOIN messages m ON p.message_id = m.id ",
        "LEFT JOIN users u ON m.user_id = u.id LEFT JOIN users pb ON p.pinned_by = pb.id ",
        "WHERE p.channel_id = $1 ORDER BY p.created_at DESC"
    ))
    .bind(channel)
    .fetch_all(conn)
    .await
    .map_err(wrap("failed to get pinned messages"))?;
    rows.iter().map(scan_pin).collect()
}

/// pinService.allowedViewers: nobody when the audience cannot be resolved.
/// A failed permission read is the record Go writes; a failed channel fetch
/// is silent, as in Go. Under services.BroadcastContext, on a connection of
/// its own: a statement it gives up on holds nobody else up.
async fn pin_viewers(pool: &sqlx::PgPool, channel: &str) -> Vec<String> {
    use crate::hub::publish::ViewersError;
    let late = ViewersError::Resolve("context deadline exceeded".into());
    let read = crate::hub::publish::channel_readers(pool, channel);
    match crate::db::by(crate::db::broadcast_deadline(), late, read).await {
        Ok(viewers) => viewers,
        Err(ViewersError::Resolve(text)) => {
            crate::logx::Rec::error("service.pin", "bulk permission resolve failed")
                .str("channel_id", channel)
                .err("err", &text)
                .log();
            Vec::new()
        }
        Err(ViewersError::ChannelFetch(_)) => Vec::new(),
    }
}

impl Messages {
    /// requireManageMessages.
    async fn require_manage(
        &self,
        conn: &mut PgConnection,
        user: &str,
        channel: &str,
    ) -> MessagesResult<()> {
        let p = channel_perms(conn, PERM_PREFIX, user, channel).await?;
        if !can_read(p) || !perm::has(p, perm::bit("PermManageMessages").unwrap_or(0)) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "manage messages permission required for this channel",
            ));
        }
        Ok(())
    }

    /// The checks Pin and Unpin share; the message on success.
    async fn pin_target(
        &self,
        conn: &mut PgConnection,
        server: &str,
        channel: &str,
        message: &str,
        user: &str,
    ) -> MessagesResult<Message> {
        channel_in_server(conn, server, channel).await?;
        self.require_manage(conn, user, channel).await?;
        let m = match message_by_id(conn, message).await {
            Ok(Some(m)) => m,
            Ok(None) => return Err(GoError::bare(Sentinel::NotFound)),
            Err(e) => return Err(internal("", e)),
        };
        if m.channel_id != channel {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "message does not belong to this channel",
            ));
        }
        Ok(m)
    }

    /// pinService.GetPinnedMessages.
    async fn pins(&self, server: &str, channel: &str, user: &str) -> MessagesResult<String> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        channel_in_server(&mut conn, server, channel).await?;
        if !can_read(channel_perms(&mut conn, PERM_PREFIX, user, channel).await?) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "missing read messages permission for this channel",
            ));
        }
        let pins = pins_by_channel(&mut conn, channel)
            .await
            .map_err(|e| internal("", e))?;
        let items: Vec<String> = pins.iter().map(Pin::to_json).collect();
        Ok(format!("[{}]", items.join(",")))
    }

    /// pinService.Pin.
    async fn pin(
        &self,
        server: &str,
        message: &str,
        channel: &str,
        user: &str,
    ) -> MessagesResult<String> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        let m = self
            .pin_target(&mut conn, server, channel, message, user)
            .await?;
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pinned_messages WHERE channel_id = $1")
                .bind(channel)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| {
                    internal(
                        "failed to check pin count: failed to count pinned messages",
                        e,
                    )
                })?;
        if count >= MAX_PINS {
            return Err(GoError::new(
                Sentinel::BadRequest,
                format!("channel has reached the maximum number of pins ({MAX_PINS})"),
            ));
        }
        let id = crate::auth::repo::random_hex(8);
        sqlx::query(
            "INSERT INTO pinned_messages (id, message_id, channel_id, pinned_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(&id)
        .bind(message)
        .bind(channel)
        .bind(user)
        .execute(&mut *conn)
        .await
        .map_err(|e| internal("failed to pin message", e))?;
        // The best-effort created_at read-back.
        let created_at = sqlx::query_scalar::<_, Option<i64>>(concat!(
            "SELECT ",
            epoch_micros!("created_at"),
            " FROM pinned_messages WHERE id = $1"
        ))
        .bind(&id)
        .fetch_one(&mut *conn)
        .await
        .ok()
        .flatten();
        let pin = Pin {
            id,
            message_id: message.to_string(),
            channel_id: channel.to_string(),
            pinned_by: user.to_string(),
            created_at,
            message: m,
            pinned_by_user: None,
        };
        let json = pin.to_json();
        // pinService.allowedViewers: the online members who can read it.
        drop(conn);
        let viewers = pin_viewers(&self.pool, channel).await;
        crate::hub::publish::to_users(
            &viewers,
            crate::hub::Frame {
                op: "message_pin",
                data: &json,
                ..Default::default()
            },
        );
        crate::logx::Rec::info("service.pin", "message pinned")
            .str("message_id", message)
            .str("channel_id", channel)
            .str("pinned_by", user)
            .log();
        Ok(json)
    }

    /// pinService.Unpin.
    async fn unpin(
        &self,
        server: &str,
        message: &str,
        channel: &str,
        user: &str,
    ) -> MessagesResult<()> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        self.pin_target(&mut conn, server, channel, message, user)
            .await?;
        let done = sqlx::query("DELETE FROM pinned_messages WHERE message_id = $1")
            .bind(message)
            .execute(&mut *conn)
            .await
            .map_err(|e| internal("failed to unpin message", e))?;
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        // map[string]string: keys sorted.
        let data = crate::goresp::Obj::new()
            .str("channel_id", channel)
            .str("message_id", message)
            .finish();
        drop(conn);
        let viewers = pin_viewers(&self.pool, channel).await;
        crate::hub::publish::to_users(
            &viewers,
            crate::hub::Frame {
                op: "message_unpin",
                data: &data,
                ..Default::default()
            },
        );
        crate::logx::Rec::info("service.pin", "message unpinned")
            .str("message_id", message)
            .str("channel_id", channel)
            .log();
        Ok(())
    }
}

/// The server and user every pin handler checks first.
fn actor(ctx: &Ctx) -> Result<String, axum::http::Response<axum::body::Body>> {
    if ctx.server_id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "server context missing",
        ));
    }
    user_id(ctx).ok_or_else(no_user)
}

/// GET /api/servers/{serverId}/channels/{id}/pins.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.messages.pins(&ctx.server_id, &channel, &user).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/{serverId}/channels/{channelId}/messages/{messageId}/pin.
pub fn pin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let message = ctx.path_value("messageId");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app
            .messages
            .pin(&ctx.server_id, &message, &channel, &user)
            .await
        {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/servers/{serverId}/channels/{channelId}/messages/{messageId}/pin.
pub fn unpin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let message = ctx.path_value("messageId");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app
            .messages
            .unpin(&ctx.server_id, &message, &channel, &user)
            .await
        {
            Ok(()) => goresp::success(StatusCode::OK, &message_json("message unpinned")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    /// The listeners of a pin are looked up under BroadcastContext.
    #[tokio::test]
    async fn the_listeners_of_a_pin_have_a_limit() {
        let (viewers, took) = crate::db::tests::unanswered(async |pool: sqlx::PgPool| {
            super::pin_viewers(&pool, "c").await
        })
        .await;
        assert!(viewers.is_empty());
        assert!(took.as_secs() <= 6, "{took:?}");
    }
}
