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

/// A models.Notification as its writer holds it in memory when it calls
/// broadcastNotificationCreate: only what the writer set. Unset pointers
/// print as null, `group_dm_channel_id` is left out when unset (omitempty),
/// and `created_at` is whatever string the writer stored (it may be empty).
#[derive(Default)]
pub struct Built<'a> {
    pub id: &'a str,
    pub user_id: &'a str,
    pub kind: &'a str,
    pub actor_id: Option<&'a str>,
    /// models.PublicUser JSON; None is a nil Actor (also with actor_id set).
    pub actor: Option<&'a str>,
    pub server_id: Option<&'a str>,
    pub channel_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub dm_channel_id: Option<&'a str>,
    pub group_dm_channel_id: Option<&'a str>,
    /// json.RawMessage: marshalled compact and HTML-escaped; empty is null.
    pub payload: &'a str,
    pub read_at: Option<&'a str>,
    pub created_at: &'a str,
}

impl Built<'_> {
    /// json.Marshal(models.Notification).
    pub fn to_json(&self) -> String {
        let payload = if self.payload.is_empty() {
            "null".to_string()
        } else {
            crate::gojson::compact_html(self.payload.as_bytes())
        };
        let mut o = Obj::new()
            .str("id", self.id)
            .str("user_id", self.user_id)
            .str("kind", self.kind)
            .opt_str("actor_id", self.actor_id)
            .raw("actor", self.actor.unwrap_or("null"))
            .opt_str("server_id", self.server_id)
            .opt_str("channel_id", self.channel_id)
            .opt_str("message_id", self.message_id)
            .opt_str("dm_channel_id", self.dm_channel_id);
        if let Some(g) = self.group_dm_channel_id {
            o = o.str("group_dm_channel_id", g);
        }
        o.raw("payload", &payload)
            .opt_str("read_at", self.read_at)
            .str("created_at", self.created_at)
            .finish()
    }
}

/// The read-back that ends NotificationRepository.Create and
/// CreateReactionIfAbsent: the stored `created_at` as database/sql hands a
/// timestamptz to a string (RFC 3339 in UTC, which dbTextToRFC3339 passes
/// through). It is best effort: a failed read leaves the empty string, and
/// the writer still sends its notification.
pub async fn stored_created_at(conn: &mut PgConnection, id: &str) -> String {
    let sql = concat!(
        "SELECT ",
        crate::epoch_micros!("created_at"),
        " FROM notifications WHERE id = $1"
    );
    match sqlx::query_scalar::<_, Option<i64>>(sql)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
    {
        Ok(Some(Some(micros))) => crate::gotime::rfc3339_nano(micros),
        _ => String::new(),
    }
}

/// The actor a reaction notification carries: users.GetByID then
/// ToPublicUser, or nil when the lookup fails.
pub async fn actor_json(conn: &mut PgConnection, actor: &str) -> Option<String> {
    let user = crate::auth::repo::user_by_id(conn, actor).await.ok()??;
    Some(crate::messages::PublicUser::from_user(&user).to_json())
}

/// repository.dbTextToRFC3339: text shaped `YYYY-MM-DD HH:MM:SS` (SQLite's
/// form, with or without a fraction) becomes RFC 3339 in UTC without the
/// fraction; anything else passes through unchanged. PostgreSQL's
/// `CAST(timestamptz AS TEXT)` ends in a zone offset (`+00`), so it always
/// passes through: a frame built from it carries that text as it is.
pub fn db_text_to_rfc3339(s: &str) -> String {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<u32> {
        let part = b.get(from..from + len)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
    };
    let parsed = (|| {
        let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
        let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
        if b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
            return None;
        }
        // time.Parse takes a fraction after the seconds though the layout
        // has none; nothing else may follow.
        match &b[19..] {
            [] => {}
            [b'.' | b',', digits @ ..]
                if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) => {}
            _ => return None,
        }
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        if day < 1 || day > days || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        Some(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        ))
    })();
    parsed.unwrap_or_else(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_text_follows_go() {
        // SQLite's shape converts; a fraction is accepted and dropped.
        assert_eq!(
            db_text_to_rfc3339("2026-12-22 10:11:12"),
            "2026-12-22T10:11:12Z"
        );
        assert_eq!(
            db_text_to_rfc3339("2026-12-22 10:11:12.123456"),
            "2026-12-22T10:11:12Z"
        );
        // PostgreSQL's cast keeps its zone offset: unchanged.
        for raw in [
            "2026-12-22 10:11:12.123456+00",
            "2026-12-22 10:11:12+00",
            "2026-12-22T10:11:12.123456Z",
            "2026-02-30 10:11:12",
            "2026-13-01 10:11:12",
            "2026-12-22 24:00:00",
            "2026-12-22 10:11:12.",
            "2026-12-22 10:11",
            "",
            "infinity",
        ] {
            assert_eq!(db_text_to_rfc3339(raw), raw);
        }
    }

    #[test]
    fn a_built_notification_prints_what_the_writer_set() {
        let n = Built {
            id: "n1",
            user_id: "u1",
            kind: "system",
            actor_id: Some("a1"),
            payload: r#"{ "action": "friend_online", "body": "<b> & co" }"#,
            created_at: "2026-12-22 10:11:12.5+00",
            ..Default::default()
        };
        assert_eq!(
            n.to_json(),
            r#"{"id":"n1","user_id":"u1","kind":"system","actor_id":"a1","actor":null,"server_id":null,"channel_id":null,"message_id":null,"dm_channel_id":null,"payload":{"action":"friend_online","body":"\u003cb\u003e \u0026 co"},"read_at":null,"created_at":"2026-12-22 10:11:12.5+00"}"#
        );
        let g = Built {
            id: "n2",
            user_id: "u1",
            kind: "system",
            group_dm_channel_id: Some("g1"),
            actor: Some(r#"{"id":"a1"}"#),
            ..Default::default()
        };
        assert_eq!(
            g.to_json(),
            r#"{"id":"n2","user_id":"u1","kind":"system","actor_id":null,"actor":{"id":"a1"},"server_id":null,"channel_id":null,"message_id":null,"dm_channel_id":null,"group_dm_channel_id":"g1","payload":null,"read_at":null,"created_at":""}"#
        );
    }
}
