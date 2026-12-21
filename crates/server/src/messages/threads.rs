//! Message threads: handlers/thread.go, services/thread_service.go and the
//! thread queries of repository/sqlite_channel.go. A thread is a channel of
//! type "thread" under a text channel, started from one of its messages; it
//! takes the parent's permissions.

use super::repo::message_by_id;
use super::service::can_read;
use super::shared::{channel_perms, decode_body, invalid_body, trim_space};
use super::{Messages, MessagesResult, internal};
use crate::epoch_micros;
use crate::gojson::Kind;
use crate::goresp::{self, GoError, Sentinel, error_code, error_message};
use crate::gotime;
use crate::servers::perm;
use crate::servers::repo::{Channel, channel_by_id, create_channel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::{PgConnection, Row};
use std::sync::Arc;

/// GetThreadsByParent's columns: scanChannel's, then the reply count.
macro_rules! thread_select {
    () => {
        concat!(
            "SELECT id, server_id, name, type, category_id, topic, position, user_limit, bitrate, ",
            epoch_micros!("created_at"),
            ", parent_channel_id, starter_message_id, ",
            epoch_micros!("archived_at"),
            ", (SELECT COUNT(*) FROM messages WHERE messages.channel_id = channels.id) ",
            "FROM channels WHERE parent_channel_id = $1 AND type = 'thread'"
        )
    };
}

fn not_found() -> GoError {
    GoError::bare(Sentinel::NotFound)
}

/// A channel as json.Marshal writes it, with ReplyCount (omitempty) after
/// archived_at; EffectivePermissions is never set here.
fn channel_json(c: &Channel, reply_count: i64) -> String {
    let json = c.to_json(None);
    if reply_count == 0 {
        return json;
    }
    format!(
        "{},\"reply_count\":{reply_count}}}",
        &json[..json.len() - 1]
    )
}

/// The parent of a thread must be a text channel of this server; any
/// lookup failure is a 404.
async fn text_parent(conn: &mut PgConnection, server: &str, id: &str) -> MessagesResult<Channel> {
    match channel_by_id(conn, id).await {
        Ok(Some(c)) if c.server_id == server && c.kind == "text" => Ok(c),
        _ => Err(not_found()),
    }
}

/// threadService.requireRead.
async fn require_read(
    conn: &mut PgConnection,
    user: &str,
    channel: &str,
    send: bool,
) -> MessagesResult<()> {
    let p = channel_perms(conn, "", user, channel).await?;
    if !can_read(p) || (send && !perm::has(p, perm::bit("PermSendMessages").unwrap_or(0))) {
        return Err(GoError::bare(Sentinel::Forbidden));
    }
    Ok(())
}

/// CreateThreadRequest.Validate.
fn validate(name: &str, message: &str) -> Result<String, GoError> {
    let name = trim_space(name);
    let n = name.chars().count();
    if !(1..=100).contains(&n) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "thread name must be between 1 and 100 characters",
        ));
    }
    if crate::auth::validate::contains_steering_chars(name) || trim_space(message).is_empty() {
        return Err(GoError::new(Sentinel::BadRequest, "invalid thread request"));
    }
    Ok(name.to_string())
}

impl Messages {
    async fn conn(&self) -> MessagesResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))
    }

    /// threadService.Create.
    async fn create_thread(
        &self,
        server: &str,
        parent: &str,
        user: &str,
        name: &str,
        message: &str,
    ) -> MessagesResult<String> {
        let name = validate(name, message)?;
        let mut conn = self.conn().await?;
        text_parent(&mut conn, server, parent).await?;
        require_read(&mut conn, user, parent, true).await?;
        match message_by_id(&mut conn, message).await {
            Ok(Some(m)) if m.channel_id == parent => {}
            _ => {
                return Err(GoError::new(
                    Sentinel::NotFound,
                    "starter message not found",
                ));
            }
        }
        let mut thread = Channel {
            id: crate::auth::repo::random_hex(8),
            server_id: server.to_string(),
            name,
            kind: "thread".into(),
            category_id: None,
            topic: None,
            position: 0,
            user_limit: 0,
            bitrate: 0,
            created_at: None,
            parent_channel_id: Some(parent.to_string()),
            starter_message_id: Some(message.to_string()),
            archived_at: None,
        };
        create_channel(&mut conn, &mut thread)
            .await
            .map_err(|e| internal("failed to create channel", e))?;
        let json = channel_json(&thread, 0);
        // broadcastVisibleChannel.
        crate::hub::Hub.channel_to_viewers(server, &thread.id, "channel_create", || json.clone());
        Ok(json)
    }

    /// threadService.List: newest first, archived ones only on request.
    async fn list_threads(
        &self,
        server: &str,
        parent: &str,
        user: &str,
        archived: bool,
    ) -> MessagesResult<String> {
        let mut conn = self.conn().await?;
        text_parent(&mut conn, server, parent).await?;
        require_read(&mut conn, user, parent, false).await?;
        let sql = if archived {
            concat!(thread_select!(), " ORDER BY created_at DESC, id DESC")
        } else {
            concat!(
                thread_select!(),
                " AND archived_at IS NULL ORDER BY created_at DESC, id DESC"
            )
        };
        let rows = sqlx::query(sql)
            .bind(parent)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| internal("failed to list threads", e))?;
        let fail = |e: sqlx::Error| internal("failed to scan thread row", e);
        let null = |what: &str| internal("failed to scan thread row", format!("NULL {what}"));
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let c = Channel {
                id: row.try_get(0).map_err(fail)?,
                server_id: row
                    .try_get::<Option<String>, _>(1)
                    .map_err(fail)?
                    .ok_or_else(|| null("server_id"))?,
                name: row.try_get(2).map_err(fail)?,
                kind: row.try_get(3).map_err(fail)?,
                category_id: row.try_get(4).map_err(fail)?,
                topic: row.try_get(5).map_err(fail)?,
                position: row.try_get(6).map_err(fail)?,
                user_limit: row
                    .try_get::<Option<i64>, _>(7)
                    .map_err(fail)?
                    .ok_or_else(|| null("user_limit"))?,
                bitrate: row
                    .try_get::<Option<i64>, _>(8)
                    .map_err(fail)?
                    .ok_or_else(|| null("bitrate"))?,
                created_at: Some(
                    row.try_get::<Option<i64>, _>(9)
                        .map_err(fail)?
                        .ok_or_else(|| null("created_at"))?,
                ),
                parent_channel_id: row.try_get(10).map_err(fail)?,
                starter_message_id: row.try_get(11).map_err(fail)?,
                archived_at: row.try_get(12).map_err(fail)?,
            };
            let replies: i64 = row.try_get(13).map_err(fail)?;
            items.push(channel_json(&c, replies));
        }
        // scanRows leaves nil for no rows: {"threads":null}.
        Ok(if items.is_empty() {
            "null".to_string()
        } else {
            format!("[{}]", items.join(","))
        })
    }

    /// threadService.Get: the thread, once its parent is a readable text
    /// channel of this server.
    async fn thread(
        &self,
        conn: &mut PgConnection,
        server: &str,
        id: &str,
        user: &str,
    ) -> MessagesResult<Channel> {
        let thread = match channel_by_id(conn, id).await {
            Ok(Some(c))
                if c.server_id == server
                    && c.kind == "thread"
                    && c.parent_channel_id
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()) =>
            {
                c
            }
            _ => return Err(not_found()),
        };
        let parent = thread.parent_channel_id.clone().unwrap_or_default();
        let parent = text_parent(conn, server, &parent).await?;
        require_read(conn, user, &parent.id, false).await?;
        Ok(thread)
    }

    async fn get_thread(&self, server: &str, id: &str, user: &str) -> MessagesResult<String> {
        let mut conn = self.conn().await?;
        let thread = self.thread(&mut conn, server, id, user).await?;
        Ok(channel_json(&thread, 0))
    }

    /// threadService.SetArchived: a message manager, or the starter
    /// message's author.
    async fn set_archived(
        &self,
        server: &str,
        id: &str,
        user: &str,
        archived: bool,
    ) -> MessagesResult<String> {
        let mut conn = self.conn().await?;
        let thread = self.thread(&mut conn, server, id, user).await?;
        let parent = thread.parent_channel_id.clone().unwrap_or_default();
        let p = channel_perms(&mut conn, "", user, &parent).await?;
        let mut allowed = perm::has(p, perm::bit("PermManageMessages").unwrap_or(0));
        if !allowed && let Some(starter) = &thread.starter_message_id {
            allowed =
                matches!(message_by_id(&mut conn, starter).await, Ok(Some(m)) if m.user_id == user);
        }
        if !allowed {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        // time.Now().UTC(), stored to the microsecond.
        let value =
            archived.then(|| gotime::rfc3339_nano(gotime::now_nanos().div_euclid(1000) as i64));
        let done = sqlx::query(
            "UPDATE channels SET archived_at=$1::timestamptz WHERE id=$2 AND type='thread'",
        )
        .bind(value)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(|e| internal("failed to update thread lifecycle", e))?;
        if done.rows_affected() == 0 {
            return Err(not_found());
        }
        match channel_by_id(&mut conn, id).await {
            Ok(Some(c)) => {
                let json = channel_json(&c, 0);
                // broadcastVisibleChannel.
                crate::hub::Hub
                    .channel_to_viewers(&c.server_id, &c.id, "channel_update", || json.clone());
                Ok(json)
            }
            Ok(None) => Err(not_found()),
            Err(e) => Err(internal("failed to get channel by id", e)),
        }
    }
}

/// threadContext and threadAccountMatches: the user and server, and the
/// optional expected_user_id guard.
fn thread_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    let user = match &ctx.user {
        Some(u) if !ctx.server_id.is_empty() => u.id.clone(),
        _ => return Err(error_message(StatusCode::UNAUTHORIZED, "unauthorized")),
    };
    let expected = crate::auth::handlers::query_get(ctx.request.uri().query(), "expected_user_id");
    if !expected.is_empty() && expected != user {
        return Err(error_code(
            StatusCode::CONFLICT,
            "thread account changed",
            "THREAD_ACCOUNT_MISMATCH",
        ));
    }
    Ok(user)
}

fn answer(ctx: &Ctx, status: StatusCode, result: MessagesResult<String>) -> Response<Body> {
    match result {
        Ok(json) => goresp::success(status, &json),
        Err(e) => goresp::error(&e, &ctx.request_id),
    }
}

/// POST /api/servers/{serverId}/channels/{channelId}/threads.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match thread_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(f) =
            decode_body(&mut ctx, &[("name", Kind::Str), ("message_id", Kind::Str)]).await
        else {
            return invalid_body();
        };
        let parent = ctx.path_value("channelId");
        let result = app
            .messages
            .create_thread(
                &ctx.server_id,
                &parent,
                &user,
                &f[0].string(),
                &f[1].string(),
            )
            .await;
        answer(&ctx, StatusCode::CREATED, result)
    })
}

/// GET /api/servers/{serverId}/channels/{channelId}/threads.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match thread_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let archived =
            crate::auth::handlers::query_get(ctx.request.uri().query(), "archived") == "true";
        let parent = ctx.path_value("channelId");
        let result = app
            .messages
            .list_threads(&ctx.server_id, &parent, &user, archived)
            .await
            .map(|items| crate::goresp::Obj::new().raw("threads", &items).finish());
        answer(&ctx, StatusCode::OK, result)
    })
}

/// GET /api/servers/{serverId}/threads/{threadId}.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match thread_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let id = ctx.path_value("threadId");
        let result = app.messages.get_thread(&ctx.server_id, &id, &user).await;
        answer(&ctx, StatusCode::OK, result)
    })
}

/// PATCH /api/servers/{serverId}/threads/{threadId}.
pub fn set_archived(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match thread_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let decoded = decode_body(&mut ctx, &[("archived", Kind::Bool)]).await;
        let id = ctx.path_value("threadId");
        let Some(f) = decoded.filter(|_| !trim_space(&id).is_empty()) else {
            return invalid_body();
        };
        let result = app
            .messages
            .set_archived(&ctx.server_id, &id, &user, f[0].boolean())
            .await;
        answer(&ctx, StatusCode::OK, result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_requests_validate_like_go() {
        assert_eq!(validate("  name ", "m").unwrap(), "name");
        assert_eq!(
            validate(" ", "m").unwrap_err().message(),
            "bad request: thread name must be between 1 and 100 characters"
        );
        assert!(validate(&"é".repeat(100), "m").is_ok());
        assert!(validate(&"é".repeat(101), "m").is_err());
        assert_eq!(
            validate("a\u{200B}b", "m").unwrap_err().message(),
            "bad request: invalid thread request"
        );
        assert_eq!(
            validate("ok", " ").unwrap_err().message(),
            "bad request: invalid thread request"
        );
    }
}
