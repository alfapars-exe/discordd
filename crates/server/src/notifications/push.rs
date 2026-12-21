//! The inbox pushes every notification writer shares
//! (services/notification_service.go): broadcastNotificationCreate,
//! broadcastNotificationRead and settleRequestNotifications.

use crate::goresp::Obj;
use crate::hub::{Frame, publish};
use sqlx::PgConnection;

/// broadcastNotificationRead: `{all, badge_unread_count?, ids,
/// refresh_required?, unread_count}` (a map, so sorted keys) to the reader.
/// Above 512 ids only the first 512 go out, with refresh_required.
pub fn read(user: &str, ids: &[String], all: bool, unread: i64, badge: Option<i64>) {
    let shown = &ids[..ids.len().min(512)];
    let list: Vec<String> = shown
        .iter()
        .map(|s| crate::goresp::json_string(s))
        .collect();
    let mut o = Obj::new().bool("all", all);
    match badge {
        Some(b) => o = o.raw("badge_unread_count", &b.to_string()),
        None if all => o = o.raw("badge_unread_count", "0"),
        None => {}
    }
    o = o.raw("ids", &format!("[{}]", list.join(",")));
    if ids.len() > 512 {
        o = o.bool("refresh_required", true);
    }
    let data = o.raw("unread_count", &unread.to_string()).finish();
    publish::to_user(
        user,
        Frame {
            op: "notification_read",
            data: &data,
            ..Frame::default()
        },
    );
}

/// broadcastNotificationCreate: the committed notification to its owner.
pub fn create(user: &str, notification: &str) {
    publish::to_user(
        user,
        Frame {
            op: "notification_create",
            data: notification,
            ..Frame::default()
        },
    );
}

/// settleRequestNotifications after MarkFriendRequestRead /
/// MarkDMRequestRead: nothing when no row was marked; otherwise the fresh
/// counts go out with the ids (a count failure is only logged).
pub async fn settle(conn: &mut PgConnection, user: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    match super::unread_summary(conn, user).await {
        Ok((unread, badge)) => read(user, ids, false, unread, Some(badge)),
        Err(e) => {
            eprintln!(
                "ERROR service.notification failed to count unread after settling request notifications user_id={user} err={e}"
            );
            crate::logx::Rec::error(
                "service.notification",
                "failed to count unread after settling request notifications",
            )
            .str("user_id", user)
            .err("err", &crate::logx::err_text(&e))
            .forward();
        }
    }
}

/// A freshly written notification as models.Notification JSON, the way its
/// writer holds it after Create: read_at null and created_at the stored
/// time. `with_actor` adds the actor's public profile (ToPublicUser);
/// without it `actor` stays null even when actor_id is set.
pub async fn created_json(
    conn: &mut PgConnection,
    id: &str,
    with_actor: bool,
) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT n.id, n.user_id, n.kind, n.actor_id, n.server_id, n.channel_id, n.message_id, n.dm_channel_id, \
         n.payload, NULL::bigint, {}, n.group_dm_channel_id, u.id, u.username, u.display_name, u.avatar_url, \
         u.status, u.custom_status, {} FROM notifications n LEFT JOIN users u ON u.id = n.actor_id AND $2 \
         WHERE n.id = $1",
        crate::epoch_micros!("n.created_at"),
        crate::epoch_micros!("u.created_at"),
    )))
    .bind(id)
    .bind(with_actor)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(super::scan_row).transpose()
}
