//! The notification inbox (handlers/notification.go,
//! services/notification_service.go, notification_counts.go and the
//! PostgreSQL branch of repository/sqlite_notification.go): list, unread
//! counts, mark one and mark all read.
//!
//! Rows are written by the domains that own the events (messages, friends,
//! profiles); this module only reads and acknowledges them, and pushes
//! `notification_read` over the hub after an acknowledgement. `push` holds
//! the inbox frames every writer shares.

pub mod handlers;
pub mod online_friends;
pub mod personalization;
pub mod push;
pub mod server_events;

use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::{ZERO_TIME, rfc3339_nano};
use sqlx::{PgConnection, PgPool, Row};

/// services.NotificationPageDefault / NotificationPageMax.
pub const PAGE_DEFAULT: i64 = 20;
pub const PAGE_MAX: i64 = 50;

/// repository/sqlite_group_notifications.go groupIncomingMessagePayload.
const GROUP_INCOMING: &str = r#"{"action":"incoming_message","source":"group"}"#;
const DM_INCOMING: &str = r#"{"action":"incoming_message","source":"dm"}"#;

/// The group-DM visibility predicate every inbox statement shares.
const GROUP_VISIBLE_N: &str = "(group_dm_channel_id IS NULL OR EXISTS(SELECT 1 FROM group_dm_members gm JOIN group_dm_channels gc ON gc.id=gm.group_id JOIN group_dm_messages src ON src.group_id=gm.group_id AND src.id=n.message_id WHERE gm.group_id=n.group_dm_channel_id AND gm.user_id=n.user_id))";
const GROUP_VISIBLE_T: &str = "(group_dm_channel_id IS NULL OR EXISTS(SELECT 1 FROM group_dm_members gm JOIN group_dm_channels gc ON gc.id=gm.group_id JOIN group_dm_messages src ON src.group_id=gm.group_id AND src.id=notifications.message_id WHERE gm.group_id=notifications.group_dm_channel_id AND gm.user_id=notifications.user_id))";

pub struct Notifications {
    pub(crate) pool: PgPool,
}

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.notification {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

/// models.NotificationPage. A payload is a json.RawMessage: pkg.JSON answers
/// 500 for one too deep to write inside the response, the page and its array.
fn page_json(items: &[String], has_more: bool) -> Result<String, GoError> {
    if !items
        .iter()
        .all(|n| crate::gojson::marshals_within(n.as_bytes(), 3))
    {
        return Err(internal("write notifications", "exceeded max depth"));
    }
    Ok(Obj::new()
        .raw("notifications", &format!("[{}]", items.join(",")))
        .bool("has_more", has_more)
        .finish())
}

impl Notifications {
    pub fn new(pool: PgPool) -> Notifications {
        Notifications { pool }
    }

    /// NotificationService.List: the page as JSON (models.NotificationPage).
    pub async fn list(
        &self,
        user_id: &str,
        before: &str,
        unread_only: bool,
        limit: i64,
    ) -> Result<String, GoError> {
        let limit = if limit <= 0 {
            PAGE_DEFAULT
        } else {
            limit.min(PAGE_MAX)
        };
        let mut sql = String::from(
            "SELECT n.id, n.user_id, n.kind, n.actor_id, n.server_id, n.channel_id, n.message_id, n.dm_channel_id, \
             n.payload, ",
        );
        sql.push_str(crate::epoch_micros!("n.read_at"));
        sql.push_str(", ");
        sql.push_str(crate::epoch_micros!("n.created_at"));
        sql.push_str(
            ", n.group_dm_channel_id, u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
        );
        sql.push_str(crate::epoch_micros!("u.created_at"));
        sql.push_str(" FROM notifications n LEFT JOIN users u ON u.id = n.actor_id WHERE n.user_id = $1 AND ");
        sql.push_str(&GROUP_VISIBLE_N.replace("(group_dm_channel_id", "(n.group_dm_channel_id"));
        if unread_only {
            sql.push_str(" AND n.read_at IS NULL");
        }
        let limit_arg = if before.is_empty() { 2 } else { 3 };
        if !before.is_empty() {
            sql.push_str(
                " AND (n.created_at < (SELECT created_at FROM notifications WHERE id = $2 AND user_id = $1) \
                 OR (n.created_at = (SELECT created_at FROM notifications WHERE id = $2 AND user_id = $1) AND n.id < $2))",
            );
        }
        sql.push_str(&format!(
            " ORDER BY n.created_at DESC, n.id DESC LIMIT ${limit_arg}"
        ));
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(user_id);
        if !before.is_empty() {
            q = q.bind(before);
        }
        // Fetch limit+1 to see whether another page exists.
        let rows = q
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| internal("failed to list notifications", e))?;
        let has_more = rows.len() as i64 > limit;
        let mut items = Vec::new();
        for row in rows.iter().take(limit as usize) {
            items.push(scan_row(row).map_err(|e| internal("failed to scan notification", e))?);
        }
        page_json(&items, has_more)
    }

    /// CountUnreadSummary: both aggregates from one snapshot.
    pub async fn counts(&self, user_id: &str) -> Result<(i64, i64), GoError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("count notification aggregates", e))?;
        counts(&mut conn, user_id).await
    }

    /// NotificationService.MarkRead: not found and not owned are one 404.
    pub async fn mark_read(&self, user_id: &str, id: &str) -> Result<(), GoError> {
        let sql = format!(
            "UPDATE notifications SET read_at = COALESCE(read_at, CURRENT_TIMESTAMP) WHERE id = $1 AND user_id = $2 AND {GROUP_VISIBLE_T}"
        );
        let affected = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|e| internal("failed to mark notification as read", e))?
            .rows_affected();
        if affected == 0 {
            return Err(GoError::new(Sentinel::NotFound, "notification not found"));
        }
        // The badge count after this ack; a failure only skips the push.
        match self.counts(user_id).await {
            Ok((unread, badge)) => {
                push::read(user_id, &[id.to_string()], false, unread, Some(badge))
            }
            Err(e) => {
                eprintln!(
                    "ERROR service.notification failed to count unread after mark-read user_id={user_id}"
                );
                crate::logx::Rec::error(
                    "service.notification",
                    "failed to count unread after mark-read",
                )
                .str("user_id", user_id)
                .err("err", &e.message())
                .forward();
            }
        }
        Ok(())
    }

    /// NotificationService.MarkAllRead: how many rows changed.
    pub async fn mark_all_read(&self, user_id: &str) -> Result<u64, GoError> {
        let sql = format!(
            "UPDATE notifications SET read_at = CURRENT_TIMESTAMP WHERE user_id = $1 AND read_at IS NULL AND {GROUP_VISIBLE_T}"
        );
        let marked = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|e| internal("failed to mark all notifications as read", e))?
            .rows_affected();
        // Every unread row was just marked: the remaining count is 0.
        push::read(user_id, &[], true, 0, None);
        Ok(marked)
    }
}

/// CountUnreadSummary on a connection the caller holds.
pub async fn counts(conn: &mut PgConnection, user_id: &str) -> Result<(i64, i64), GoError> {
    unread_summary(conn, user_id)
        .await
        .map_err(|e| internal("count notification aggregates", e))
}

/// NotificationUnreadSummary: the unread and badge counts from one snapshot.
pub async fn unread_summary(
    conn: &mut PgConnection,
    user_id: &str,
) -> Result<(i64, i64), sqlx::Error> {
    let sql = format!(
        "SELECT COUNT(*),COALESCE(SUM(CASE WHEN kind='system' AND actor_id IS NOT NULL AND message_id IS NOT NULL AND server_id IS NULL AND channel_id IS NULL AND ((dm_channel_id IS NOT NULL AND group_dm_channel_id IS NULL AND payload=$1) OR (group_dm_channel_id IS NOT NULL AND dm_channel_id IS NULL AND payload=$2)) THEN 0 ELSE 1 END),0) FROM notifications n WHERE user_id=$3 AND read_at IS NULL AND {GROUP_VISIBLE_N}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(DM_INCOMING)
        .bind(GROUP_INCOMING)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// scanNotificationRow as models.Notification JSON.
pub(crate) fn scan_row(row: &sqlx::postgres::PgRow) -> Result<String, sqlx::Error> {
    let id: String = row.try_get(0)?;
    let user_id: String = row.try_get(1)?;
    let kind: String = row.try_get(2)?;
    let actor_id: Option<String> = row.try_get(3)?;
    let server_id: Option<String> = row.try_get(4)?;
    let channel_id: Option<String> = row.try_get(5)?;
    let message_id: Option<String> = row.try_get(6)?;
    let dm_channel_id: Option<String> = row.try_get(7)?;
    let payload: String = row.try_get(8)?;
    let read_at: Option<i64> = row.try_get(9)?;
    let created_at: i64 = row.try_get(10)?;
    let group: Option<String> = row.try_get(11)?;
    let u_id: Option<String> = row.try_get(12)?;
    let actor = match u_id {
        Some(uid) => {
            let username: Option<String> = row.try_get(13)?;
            let display: Option<String> = row.try_get(14)?;
            let avatar: Option<String> = row.try_get(15)?;
            let status: Option<String> = row.try_get(16)?;
            let custom: Option<String> = row.try_get(17)?;
            let created: Option<i64> = row.try_get(18)?;
            Obj::new()
                .str("id", &uid)
                .str("username", &username.unwrap_or_default())
                .opt_str("display_name", display.as_deref())
                .opt_str("avatar_url", avatar.as_deref())
                .str("status", &status.unwrap_or_default())
                .opt_str("custom_status", custom.as_deref())
                .str(
                    "created_at",
                    &created.map_or_else(|| ZERO_TIME.to_string(), rfc3339_nano),
                )
                .finish()
        }
        None => "null".to_string(),
    };
    // A payload that is not valid JSON is replaced by '{}'.
    let payload = if crate::gojson::parse_document(payload.as_bytes()).is_some() {
        crate::gojson::compact_html(payload.as_bytes())
    } else {
        "{}".to_string()
    };
    let mut o = Obj::new()
        .str("id", &id)
        .str("user_id", &user_id)
        .str("kind", &kind)
        .opt_str("actor_id", actor_id.as_deref())
        .raw("actor", &actor)
        .opt_str("server_id", server_id.as_deref())
        .opt_str("channel_id", channel_id.as_deref())
        .opt_str("message_id", message_id.as_deref())
        .opt_str("dm_channel_id", dm_channel_id.as_deref());
    if let Some(g) = &group {
        o = o.str("group_dm_channel_id", g);
    }
    Ok(o.raw("payload", &payload)
        .opt_str("read_at", read_at.map(rfc3339_nano).as_deref())
        .str("created_at", &rfc3339_nano(created_at))
        .finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The payload stands in its notification, the list, the page and the
    /// response; Go's encoder follows 10000 in all.
    #[test]
    fn a_payload_too_deep_to_write_is_an_error() {
        let item = |depth: usize| {
            let payload = "[".repeat(depth) + &"]".repeat(depth);
            Obj::new().raw("payload", &payload).finish()
        };
        let page = page_json(&[item(1), item(9996)], true).unwrap();
        assert!(page.starts_with(r#"{"notifications":[{"payload":[]},{"payload":[["#));
        assert!(page.ends_with(r#"]]}],"has_more":true}"#));
        assert!(page_json(&[item(1), item(9997)], false).is_err());
    }
}
