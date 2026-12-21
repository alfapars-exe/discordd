//! Channel read state: handlers/read_state.go, services/read_state_service.go
//! and repository/postgres_read_state.go (the numeric source-sequence
//! watermark of migration 049).
//!
//! As in Go, MarkRead checks neither the channel's server nor the caller's
//! permission: the upsert only needs the message to be in the channel.

use super::service::can_read;
use super::shared::{
    channel_perms, decode_body, invalid_body, message_json, no_user, trim_space, user_id,
};
use super::{Messages, MessagesResult, internal};
use crate::gojson::Kind;
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::Row;
use std::sync::Arc;

const UPSERT: &str = "INSERT INTO channel_reads(user_id,channel_id,last_read_message_id,last_read_source_sequence,last_read_at,unread_count)
 SELECT $1,channel_id,id,source_sequence,CURRENT_TIMESTAMP,0 FROM messages WHERE id=$2 AND channel_id=$3
 ON CONFLICT(user_id,channel_id) DO UPDATE SET last_read_message_id=CASE WHEN excluded.last_read_source_sequence>=channel_reads.last_read_source_sequence THEN excluded.last_read_message_id ELSE channel_reads.last_read_message_id END,last_read_source_sequence=GREATEST(channel_reads.last_read_source_sequence,excluded.last_read_source_sequence),last_read_at=CURRENT_TIMESTAMP,unread_count=0";

const MARK_UNREAD: &str = "INSERT INTO channel_reads(user_id,channel_id,last_read_message_id,last_read_source_sequence,last_read_at,unread_count)
 SELECT $1,m.channel_id,(SELECT id FROM messages p WHERE p.channel_id=m.channel_id AND p.source_sequence<m.source_sequence ORDER BY source_sequence DESC LIMIT 1),m.source_sequence-1,CURRENT_TIMESTAMP,0 FROM messages m WHERE m.id=$2 AND m.channel_id=$3
 ON CONFLICT(user_id,channel_id) DO UPDATE SET last_read_message_id=excluded.last_read_message_id,last_read_source_sequence=excluded.last_read_source_sequence,last_read_at=CURRENT_TIMESTAMP,unread_count=0";

const UNREAD_AFTER: &str = "SELECT COUNT(*) FROM messages m JOIN channel_reads r ON r.channel_id=m.channel_id AND r.user_id=$1 WHERE m.channel_id=$2 AND m.user_id<>$3 AND m.source_sequence>r.last_read_source_sequence";

const MARK_ALL: &str = "INSERT INTO channel_reads(user_id,channel_id,last_read_message_id,last_read_source_sequence,last_read_at,unread_count)
 SELECT $1,c.id,(SELECT id FROM messages WHERE channel_id=c.id ORDER BY source_sequence DESC LIMIT 1),c.last_source_sequence,CURRENT_TIMESTAMP,0 FROM channels c WHERE c.server_id=$2 AND c.type IN ('text','voice')
 ON CONFLICT(user_id,channel_id) DO UPDATE SET last_read_message_id=CASE WHEN excluded.last_read_source_sequence>=channel_reads.last_read_source_sequence THEN excluded.last_read_message_id ELSE channel_reads.last_read_message_id END,last_read_source_sequence=GREATEST(channel_reads.last_read_source_sequence,excluded.last_read_source_sequence),last_read_at=CURRENT_TIMESTAMP,unread_count=0";

const UNREAD_COUNTS: &str = "SELECT c.id,COUNT(m.id),COUNT(m.id) FILTER(WHERE EXISTS(SELECT 1 FROM message_mentions mm WHERE mm.message_id=m.id AND mm.user_id=$1) OR EXISTS(SELECT 1 FROM message_role_mentions rm JOIN roles role ON role.id=rm.role_id AND role.server_id=c.server_id WHERE rm.message_id=m.id AND (role.is_default=1 OR EXISTS(SELECT 1 FROM user_roles ur WHERE ur.role_id=role.id AND ur.user_id=$2)))),(ARRAY_AGG(m.id ORDER BY m.source_sequence))[1]
 FROM channels c LEFT JOIN channel_reads r ON r.channel_id=c.id AND r.user_id=$3
 JOIN messages m ON m.channel_id=c.id AND m.source_sequence>COALESCE(r.last_read_source_sequence,0) AND m.user_id<>$4
 WHERE c.server_id=$5 AND c.type IN ('text','voice') GROUP BY c.id";

fn db(e: sqlx::Error) -> GoError {
    internal("read state", e)
}

/// models.UnreadInfo.
struct UnreadInfo {
    channel_id: String,
    unread_count: i64,
    mention_count: i64,
    oldest_unread_message_id: Option<String>,
}

impl UnreadInfo {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("channel_id", &self.channel_id)
            .raw("unread_count", &self.unread_count.to_string())
            .raw("mention_count", &self.mention_count.to_string());
        if let Some(id) = &self.oldest_unread_message_id {
            o = o.str("oldest_unread_message_id", id);
        }
        o.finish()
    }
}

impl Messages {
    /// readStateService.MarkRead.
    async fn mark_read(&self, user: &str, channel: &str, message: &str) -> MessagesResult<()> {
        if trim_space(message).is_empty() {
            return Err(GoError::new(Sentinel::BadRequest, "message_id is required"));
        }
        let done = sqlx::query(UPSERT)
            .bind(user)
            .bind(message)
            .bind(channel)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        Ok(())
    }

    /// readStateService.MarkUnreadFrom: the cursor rewound to just before
    /// the message, then the count of other users' messages after it.
    async fn mark_unread(&self, user: &str, channel: &str, message: &str) -> MessagesResult<i64> {
        if trim_space(message).is_empty() {
            return Err(GoError::new(Sentinel::BadRequest, "message_id is required"));
        }
        let mut conn = self.pool.acquire().await.map_err(db)?;
        if !can_read(channel_perms(&mut conn, "", user, channel).await?) {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        let done = sqlx::query(MARK_UNREAD)
            .bind(user)
            .bind(message)
            .bind(channel)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        sqlx::query_scalar(UNREAD_AFTER)
            .bind(user)
            .bind(channel)
            .bind(user)
            .fetch_one(&mut *conn)
            .await
            .map_err(db)
    }

    async fn mark_all_read(&self, user: &str, server: &str) -> MessagesResult<()> {
        sqlx::query(MARK_ALL)
            .bind(user)
            .bind(server)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// GetUnreadCounts, kept to the channels the caller can read; a channel
    /// whose permissions fail to resolve is left out.
    async fn unread_counts(&self, user: &str, server: &str) -> MessagesResult<String> {
        let mut conn = self.pool.acquire().await.map_err(db)?;
        let rows = sqlx::query(UNREAD_COUNTS)
            .bind(user)
            .bind(user)
            .bind(user)
            .bind(user)
            .bind(server)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| internal("get channel unread counts", e))?;
        let mut all = Vec::with_capacity(rows.len());
        for row in &rows {
            all.push(UnreadInfo {
                channel_id: row.try_get(0).map_err(db)?,
                unread_count: row.try_get(1).map_err(db)?,
                mention_count: row.try_get(2).map_err(db)?,
                oldest_unread_message_id: row.try_get(3).map_err(db)?,
            });
        }
        let mut items = Vec::new();
        for info in all {
            if let Ok(p) =
                crate::servers::overrides::resolve_channel(&mut conn, user, &info.channel_id).await
                && can_read(p)
            {
                items.push(info.to_json());
            }
        }
        Ok(format!("[{}]", items.join(",")))
    }
}

fn server_required() -> axum::http::Response<axum::body::Body> {
    error_message(StatusCode::BAD_REQUEST, "server context required")
}

/// POST /api/servers/{serverId}/channels/{id}/read.
pub fn mark_read(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let Some(user) = user_id(&ctx) else {
            return no_user();
        };
        let Some(f) = decode_body(&mut ctx, &[("message_id", Kind::Str)]).await else {
            return invalid_body();
        };
        match app
            .messages
            .mark_read(&user, &channel, &f[0].string())
            .await
        {
            Ok(()) => goresp::success(StatusCode::OK, &message_json("marked as read")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/{serverId}/channels/{id}/unread.
pub fn mark_unread(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let Some(user) = user_id(&ctx) else {
            return no_user();
        };
        let Some(f) = decode_body(&mut ctx, &[("message_id", Kind::Str)]).await else {
            return invalid_body();
        };
        match app
            .messages
            .mark_unread(&user, &channel, &f[0].string())
            .await
        {
            Ok(n) => goresp::success(
                StatusCode::OK,
                &Obj::new().raw("unread_count", &n.to_string()).finish(),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/{serverId}/channels/read-all.
pub fn mark_all_read(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = user_id(&ctx) else {
            return no_user();
        };
        if ctx.server_id.is_empty() {
            return server_required();
        }
        match app.messages.mark_all_read(&user, &ctx.server_id).await {
            Ok(()) => goresp::success(StatusCode::OK, &message_json("all channels marked as read")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/channels/unread.
pub fn unreads(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = user_id(&ctx) else {
            return no_user();
        };
        if ctx.server_id.is_empty() {
            return server_required();
        }
        match app.messages.unread_counts(&user, &ctx.server_id).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
