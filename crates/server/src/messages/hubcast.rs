//! The hub broadcasts the message domains share (channel messages, DMs,
//! group DMs and reminders): notification_create and notification_read as
//! services/notification_service.go sends them, and plain user frames.

use crate::goresp::Obj;
use crate::hub::{Frame, publish};
use sqlx::PgConnection;

/// Hub.BroadcastToUser(user, ws.Event{Op: op, Data: data}).
pub(crate) fn to_user(user: &str, op: &str, data: &str) {
    publish::to_user(
        user,
        Frame {
            op,
            data,
            ..Frame::default()
        },
    );
}

/// Hub.BroadcastToUsers(users, ws.Event{Op: op, Data: data}).
pub(crate) fn to_users(users: &[String], op: &str, data: &str) {
    publish::to_users(
        users,
        Frame {
            op,
            data,
            ..Frame::default()
        },
    );
}

/// A JSON array of strings (`[]string`, never null).
pub(crate) fn strings_json(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| crate::goresp::json_string(s))
        .collect();
    format!("[{}]", parts.join(","))
}

/// One notification row with its actor, as scanNotificationRow gives it
/// (models.Notification JSON). None when it cannot be read.
pub(crate) async fn notification_json(conn: &mut PgConnection, id: &str) -> Option<String> {
    let sql = concat!(
        "SELECT n.id, n.user_id, n.kind, n.actor_id, n.server_id, n.channel_id, n.message_id, n.dm_channel_id, n.payload, ",
        crate::epoch_micros!("n.read_at"),
        ", ",
        crate::epoch_micros!("n.created_at"),
        ", n.group_dm_channel_id, u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
        crate::epoch_micros!("u.created_at"),
        " FROM notifications n LEFT JOIN users u ON u.id = n.actor_id WHERE n.id = $1"
    );
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .ok()??;
    crate::notifications::scan_row(&row).ok()
}

/// broadcastNotificationCreate for a committed row read back by id.
pub(crate) async fn notification_create(conn: &mut PgConnection, user: &str, id: &str) {
    if let Some(json) = notification_json(conn, id).await {
        to_user(user, "notification_create", &json);
    }
}

/// broadcastNotificationRead: a Go map, so the keys are sorted; more than
/// 512 ids are cut to 512 with refresh_required.
pub(crate) fn notification_read(
    user: &str,
    ids: &[String],
    all: bool,
    unread: i64,
    badge: Option<i64>,
) {
    let mut o = Obj::new().bool("all", all);
    match badge {
        Some(b) => o = o.raw("badge_unread_count", &b.to_string()),
        None if all => o = o.raw("badge_unread_count", "0"),
        None => {}
    }
    let refresh = ids.len() > 512;
    let shown = if refresh { &ids[..512] } else { ids };
    // A nil []string marshals as null.
    o = o.raw(
        "ids",
        &if ids.is_empty() {
            "null".to_string()
        } else {
            strings_json(shown)
        },
    );
    if refresh {
        o = o.bool("refresh_required", true);
    }
    to_user(
        user,
        "notification_read",
        &o.raw("unread_count", &unread.to_string()).finish(),
    );
}

/// settleRequestNotifications / the tail of MarkRead: when rows were marked,
/// notification_read with the fresh unread summary (a failed count is only
/// logged).
pub(crate) async fn settle_read(pool: &sqlx::PgPool, user: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    match crate::notifications::Notifications::new(pool.clone())
        .counts(user)
        .await
    {
        Ok((unread, badge)) => notification_read(user, ids, false, unread, Some(badge)),
        Err(e) => {
            eprintln!(
                "ERROR service.notification failed to count unread after settling request notifications user_id={user}"
            );
            crate::logx::Rec::error(
                "service.notification",
                "failed to count unread after settling request notifications",
            )
            .str("user_id", user)
            .err("err", &e.message())
            .forward();
        }
    }
}

/// refreshGroupInbox / the inbox refresh: notification_read with no ids and
/// refresh_required.
pub(crate) async fn refresh_inbox(pool: &sqlx::PgPool, user: &str) {
    match crate::notifications::Notifications::new(pool.clone())
        .counts(user)
        .await
    {
        Ok((unread, badge)) => to_user(
            user,
            "notification_read",
            &Obj::new()
                .bool("all", false)
                .raw("badge_unread_count", &badge.to_string())
                .raw("ids", "[]")
                .bool("refresh_required", true)
                .raw("unread_count", &unread.to_string())
                .finish(),
        ),
        Err(e) => {
            eprintln!(
                "ERROR service.group_dm committed group inbox refresh skipped user_id={user}"
            );
            crate::logx::Rec::error("service.group_dm", "committed group inbox refresh skipped")
                .str("user_id", user)
                .err("err", &e.message())
                .forward();
        }
    }
}
