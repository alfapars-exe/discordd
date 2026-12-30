//! Channel reactions: handlers/reaction.go, services/reaction_service.go,
//! services/reaction_emoji.go (with EmojiService.ResolveForReaction and
//! models.ParseReactionEmoji), repository/sqlite_reaction.go and the
//! reaction inbox row of sqliteNotificationRepo.CreateReactionIfAbsent.

use super::prefs_decode;
use super::repo::message_by_id;
use super::service::{can_read, channel_in_server};
use super::shared::{channel_perms, decode_body, invalid_body, message_json, no_user, user_id};
use super::{Messages, MessagesResult, internal};
use crate::gojson::Kind;
use crate::goresp::{self, GoError, Obj, Sentinel, error_message, json_string};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use regex::Regex;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use std::sync::{Arc, LazyLock};

/// models.ReactionEmojiMaxRunes.
const MAX_RUNES: usize = 32;

static CUSTOM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^<(a?):([a-f0-9]{16})>$").unwrap());

fn bad(detail: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, detail)
}

/// models.ErrUnknownEmoji.
fn unknown_emoji() -> GoError {
    bad("unknown emoji")
}

/// isBidiControl.
fn is_bidi_control(c: char) -> bool {
    matches!(c as u32, 0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069)
}

/// A parsed reaction value: a Unicode emoji or a custom emoji's id.
#[derive(Debug, PartialEq, Eq)]
enum Emoji {
    Unicode,
    Custom { id: String, animated: bool },
}

/// models.ParseReactionEmoji.
fn parse_emoji(raw: &str) -> Result<Emoji, GoError> {
    let s = super::shared::trim_space(raw);
    if s.is_empty() {
        return Err(bad("emoji is required"));
    }
    if let Some(c) = CUSTOM.captures(s) {
        return Ok(Emoji::Custom {
            id: c[2].to_string(),
            animated: &c[1] == "a",
        });
    }
    if s.starts_with('<') {
        return Err(bad("invalid emoji"));
    }
    if s.chars().count() > MAX_RUNES {
        return Err(bad("emoji too long"));
    }
    if s.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Err(bad("invalid emoji"));
    }
    Ok(Emoji::Unicode)
}

/// EmojiService.ResolveForReaction: Ok(false) is models.ErrUnknownEmoji.
async fn resolve_custom(
    conn: &mut PgConnection,
    user: &str,
    id: &str,
    animated: bool,
) -> MessagesResult<bool> {
    let row = sqlx::query("SELECT e.server_id, e.animated FROM server_emojis e WHERE e.id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| internal("failed to get emoji", e))?;
    let Some(row) = row else {
        return Ok(false);
    };
    let server: String = row
        .try_get(0)
        .map_err(|e| internal("failed to get emoji", e))?;
    // The BIGINT column scans into a bool through driver.Bool: 0 or 1 only.
    let stored: i64 = row
        .try_get(1)
        .map_err(|e| internal("failed to get emoji", e))?;
    let stored = match stored {
        0 => false,
        1 => true,
        n => {
            return Err(internal(
                "failed to get emoji",
                format!("sql/driver: couldn't convert {n} into type bool"),
            ));
        }
    };
    if stored != animated {
        return Ok(false);
    }
    let member =
        sqlx::query("SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2 LIMIT 1")
            .bind(&server)
            .bind(user)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| internal("failed to check emoji server membership", e))?;
    Ok(member.is_some())
}

/// validateReactionEmoji: the key to store and whether the reaction may
/// only be taken back (a custom emoji that no longer resolves).
async fn validate_emoji(
    conn: &mut PgConnection,
    user: &str,
    raw: &str,
) -> MessagesResult<(String, bool)> {
    match parse_emoji(raw)? {
        Emoji::Unicode => Ok((super::shared::trim_space(raw).to_string(), false)),
        Emoji::Custom { id, animated } => {
            let key = if animated {
                format!("<a:{id}>")
            } else {
                format!("<:{id}>")
            };
            let ok = resolve_custom(conn, user, &id, animated).await?;
            Ok((key, !ok))
        }
    }
}

/// The reaction inbox row: its stable id and json.Marshal'd payload.
fn reaction_notification(user: &str, actor: &str, message: &str, emoji: &str) -> (String, String) {
    let identity = format!(
        "[{},{},{},{}]",
        json_string(user),
        json_string(actor),
        json_string(message),
        json_string(emoji)
    );
    let id = format!(
        "reaction-{}",
        Sha256::digest(identity.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let payload = Obj::new()
        .str("subtype", "reaction")
        .str("emoji", emoji)
        .str("title", "New reaction")
        .str("body", "Someone reacted to your message")
        .finish();
    (id, payload)
}

impl Messages {
    /// reactionService.ToggleReaction.
    async fn toggle_reaction(
        &self,
        server: &str,
        message_id: &str,
        user: &str,
        emoji: &str,
    ) -> MessagesResult<()> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        let (emoji, remove_only) = validate_emoji(&mut conn, user, emoji).await?;
        let message = match message_by_id(&mut conn, message_id).await {
            Ok(Some(m)) => m,
            Ok(None) => return Err(GoError::bare(Sentinel::NotFound)),
            Err(e) => return Err(internal("", e)),
        };
        let channel = channel_in_server(&mut conn, server, &message.channel_id).await?;
        if !channel.server_id.is_empty() {
            let active = super::repo::timeout_active(&mut conn, &channel.server_id, user)
                .await
                .map_err(|e| internal("check timeout", e))?;
            if active {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "you are timed out on this server",
                ));
            }
        }
        let p = channel_perms(
            &mut conn,
            "failed to resolve channel permissions: ",
            user,
            &message.channel_id,
        )
        .await?;
        if !can_read(p) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "missing read messages permission for this channel",
            ));
        }
        let delete = "DELETE FROM reactions WHERE message_id = $1 AND user_id = $2 AND emoji = $3";
        let mut added = false;
        if remove_only {
            let done = sqlx::query(delete)
                .bind(message_id)
                .bind(user)
                .bind(&emoji)
                .execute(&mut *conn)
                .await
                .map_err(|e| internal("failed to remove reaction: remove reaction", e))?;
            if done.rows_affected() == 0 {
                return Err(unknown_emoji());
            }
        } else {
            let done = sqlx::query(
                "INSERT INTO reactions (id, message_id, user_id, emoji) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(crate::auth::repo::random_hex(8))
            .bind(message_id)
            .bind(user)
            .bind(&emoji)
            .execute(&mut *conn)
            .await
            .map_err(|e| internal("failed to toggle reaction: toggle reaction insert", e))?;
            if done.rows_affected() > 0 {
                added = true;
            } else {
                sqlx::query(delete)
                    .bind(message_id)
                    .bind(user)
                    .bind(&emoji)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| {
                        internal("failed to toggle reaction: toggle reaction delete", e)
                    })?;
            }
        }
        // GetByMessageID: read for the broadcast; its failure fails the call.
        let rows = sqlx::query(
            "SELECT emoji, COUNT(*) as count, string_agg(user_id, ',') as users FROM reactions \
             WHERE message_id = $1 GROUP BY emoji ORDER BY MIN(created_at) ASC",
        )
        .bind(message_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            internal(
                "failed to get reactions after toggle: get reactions by message",
                e,
            )
        })?;
        let mut groups = Vec::with_capacity(rows.len());
        for row in &rows {
            let users: String = row.try_get(2).map_err(|e| {
                internal(
                    "failed to get reactions after toggle: get reactions by message",
                    e,
                )
            })?;
            groups.push(
                super::ReactionGroup {
                    emoji: row.try_get(0).map_err(|e| {
                        internal(
                            "failed to get reactions after toggle: get reactions by message",
                            e,
                        )
                    })?,
                    count: row.try_get(1).map_err(|e| {
                        internal(
                            "failed to get reactions after toggle: get reactions by message",
                            e,
                        )
                    })?,
                    users: users.split(',').map(str::to_string).collect(),
                }
                .to_json(),
            );
        }
        // A Go map: sorted keys. Only users who can view and read the
        // channel; a failed permission lookup ends the call (no inbox row).
        let data = Obj::new()
            .str("actor_id", user)
            .bool("added", added)
            .str("channel_id", &message.channel_id)
            .str("message_author_id", &message.user_id)
            .str("message_id", message_id)
            .raw("reactions", &format!("[{}]", groups.join(",")))
            .finish();
        // GetOnlineUserIDsForServer(channel.ServerID) and one bulk resolve:
        // Go has no second channel fetch here.
        let allowed = match crate::hub::publish::server_channel_readers(
            &mut conn,
            &channel.server_id,
            &message.channel_id,
        )
        .await
        {
            Ok(allowed) => allowed,
            Err(text) => {
                crate::logx::Rec::error("service.reaction", "bulk permission resolve failed")
                    .str("channel_id", &message.channel_id)
                    .err("err", &text)
                    .log();
                return Ok(());
            }
        };
        super::hubcast::to_users(&allowed, "reaction_update", &data);
        if added && user != message.user_id {
            self.notify_reaction(&mut conn, server, &message, user, &emoji)
                .await;
        }
        Ok(())
    }

    /// createReactionNotification and deliverReactionNotification with
    /// direct=false: only an author who can still read the channel and whose
    /// reactionMode is "all" gets a row. Failures are only logged.
    async fn notify_reaction(
        &self,
        conn: &mut PgConnection,
        server: &str,
        message: &super::Message,
        actor: &str,
        emoji: &str,
    ) {
        match crate::permcache::channel(conn, &message.user_id, &message.channel_id).await {
            Ok(p) if can_read(p) => {}
            _ => return,
        }
        // preferenceRepo.Get: no row is "{}"; a NULL updated_at or a stored
        // document the filter refuses fails the read.
        let row =
            sqlx::query("SELECT data, updated_at::text FROM user_preferences WHERE user_id = $1")
                .bind(&message.user_id)
                .fetch_optional(&mut *conn)
                .await;
        let data = match row {
            Err(e) => {
                crate::logx::Rec::warn("service.reaction", "reaction preference lookup failed")
                    .err("err", &crate::logx::err_text(&e))
                    .log();
                return;
            }
            Ok(None) => "{}".to_string(),
            Ok(Some(r)) => {
                let raw: String = r.try_get(0).unwrap_or_default();
                let updated: Option<String> = r.try_get(1).unwrap_or(None);
                match (updated, crate::users::prefs::filter(raw.as_bytes())) {
                    (Some(_), Some(filtered)) => filtered,
                    _ => {
                        crate::logx::Rec::warn(
                            "service.reaction",
                            "reaction preference lookup failed",
                        )
                        .err("err", "read preferences")
                        .log();
                        return;
                    }
                }
            }
        };
        let mode = match prefs_decode::reaction_mode(&data) {
            Some(m) if !m.is_empty() => m,
            _ => "direct".to_string(),
        };
        if mode != "all" {
            return;
        }
        let (id, payload) = reaction_notification(&message.user_id, actor, &message.id, emoji);
        let done = sqlx::query(
            "INSERT INTO notifications(id,user_id,kind,actor_id,server_id,channel_id,message_id,dm_channel_id,payload) \
             SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9 WHERE NOT EXISTS ( \
             SELECT 1 FROM notifications WHERE user_id=$10 AND kind=$11 AND actor_id=$12 AND message_id=$13 AND payload=$14 \
             ) ON CONFLICT(id) DO NOTHING",
        )
        .bind(&id)
        .bind(&message.user_id)
        .bind("system")
        .bind(actor)
        .bind(server)
        .bind(&message.channel_id)
        .bind(&message.id)
        .bind(None::<String>)
        .bind(&payload)
        .bind(&message.user_id)
        .bind("system")
        .bind(actor)
        .bind(&message.id)
        .bind(&payload)
        .execute(&mut *conn)
        .await;
        match done {
            Err(e) => {
                crate::logx::Rec::warn("service.reaction", "reaction notification create failed")
                    .err(
                        "err",
                        &format!(
                            "notification create reaction: {}",
                            crate::logx::err_text(&e)
                        ),
                    )
                    .log();
            }
            // The frame is the struct CreateReactionIfAbsent filled: a
            // failed read-back leaves created_at empty and a failed actor
            // lookup leaves the actor null, and it is sent either way.
            Ok(d) if d.rows_affected() > 0 => {
                use crate::notifications::push;
                let created_at = push::stored_created_at(conn, &id).await;
                let who = push::actor_json(conn, actor).await;
                let n = push::Built {
                    id: &id,
                    user_id: &message.user_id,
                    kind: "system",
                    actor_id: Some(actor),
                    actor: who.as_deref(),
                    server_id: Some(server),
                    channel_id: Some(&message.channel_id),
                    message_id: Some(&message.id),
                    payload: &payload,
                    created_at: &created_at,
                    ..Default::default()
                };
                push::create(&message.user_id, &n.to_json());
            }
            Ok(_) => {}
        }
    }
}

/// POST /api/servers/{serverId}/messages/{messageId}/reactions.
pub fn toggle(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let message = ctx.path_value("messageId");
        if ctx.server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "server context required");
        }
        let Some(f) = decode_body(&mut ctx, &[("emoji", Kind::Str)]).await else {
            return invalid_body();
        };
        let Some(user) = user_id(&ctx) else {
            return no_user();
        };
        match app
            .messages
            .toggle_reaction(&ctx.server_id, &message, &user, &f[0].string())
            .await
        {
            Ok(()) => goresp::success(StatusCode::OK, &message_json("reaction toggled")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_rules_follow_go_order() {
        assert_eq!(parse_emoji(" 👍 ").unwrap(), Emoji::Unicode);
        assert_eq!(
            parse_emoji("  ").unwrap_err().message(),
            "bad request: emoji is required"
        );
        assert_eq!(
            parse_emoji("<a:0123456789abcdef>").unwrap(),
            Emoji::Custom {
                id: "0123456789abcdef".into(),
                animated: true
            }
        );
        assert_eq!(
            parse_emoji("<:name:0123456789abcdef>")
                .unwrap_err()
                .message(),
            "bad request: invalid emoji"
        );
        assert_eq!(
            parse_emoji(&"x".repeat(33)).unwrap_err().message(),
            "bad request: emoji too long"
        );
        assert_eq!(
            parse_emoji("a\u{200E}").unwrap_err().message(),
            "bad request: invalid emoji"
        );
        assert_eq!(parse_emoji("👨\u{200D}👩").unwrap(), Emoji::Unicode);
        assert_eq!(
            parse_emoji("a\u{7}").unwrap_err().message(),
            "bad request: invalid emoji"
        );
    }

    #[test]
    fn notification_identity_marshals_like_go() {
        let (id, payload) = reaction_notification("u", "a", "m", "<:0123456789abcdef>");
        assert_eq!(
            payload,
            r#"{"subtype":"reaction","emoji":"\u003c:0123456789abcdef\u003e","title":"New reaction","body":"Someone reacted to your message"}"#
        );
        let identity = r#"["u","a","m","\u003c:0123456789abcdef\u003e"]"#;
        let want: String = Sha256::digest(identity.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(id, format!("reaction-{want}"));
    }
}
