//! Stream-start notifications of the LiveKit webhook: a fresh screen-share
//! `track_published` is checked against LiveKit
//! (services/voice_stream_verifier.go, VerifyCurrentScreenShare) and the
//! actor's accepted friends in that server get a `system` notification
//! (services/stream_start_notifier.go and
//! repository/sqlite_stream_start_notification.go, PostgreSQL branch).
use crate::logx::err_text;

use super::Voice;
use super::livekit::RoomClient;
use crate::servers::perm;
use sha2::{Digest, Sha256};
use sqlx::{Acquire, PgConnection, Row};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RECIPIENT_LIMIT: i64 = 200;
const MAX_SERVER_MEMBERS: i64 = 200;
const FANOUT_TIMEOUT: Duration = Duration::from_secs(15);
const VERIFICATION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_AGE_SECS: i64 = 2 * 60;
const FUTURE_SKEW_SECS: i64 = 30;

/// livekit.TrackType_VIDEO and livekit.TrackSource_SCREEN_SHARE.
const VIDEO: i64 = 1;
const SCREEN_SHARE: i64 = 3;

/// The event fields notifyScreenShareStart reads.
pub struct Publication<'a> {
    pub room: Option<&'a str>,
    pub identity: Option<&'a str>,
    /// (sid, type, source).
    pub track: Option<(&'a str, i64, i64)>,
    pub created_at: i64,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// IsFreshStreamPublication: not more than 30 s ahead, at most 2 minutes
/// old (time.Unix(created_at, 0) against the current clock).
fn fresh(published: i64) -> bool {
    let now = now_secs();
    let published = published as f64;
    if published > now + FUTURE_SKEW_SECS as f64 {
        return false;
    }
    now - published <= MAX_AGE_SECS as f64
}

/// LiveKitWebhookHandler.notifyScreenShareStart. Err is the
/// "failed to process stream start notification" error (a 503).
pub async fn notify_screen_share_start(
    v: &Arc<Voice>,
    p: &Publication<'_>,
    issuer: &str,
) -> Result<(), String> {
    let (Some((sid, kind, source)), Some(identity), Some(room)) = (p.track, p.identity, p.room)
    else {
        return Ok(());
    };
    if sid.is_empty() || kind != VIDEO || source != SCREEN_SHARE {
        return Ok(());
    }
    let actor = identity.strip_suffix("_ss").unwrap_or(identity);
    if actor.is_empty() || actor.ends_with("_ss") {
        return Ok(());
    }
    let Some((server, channel)) = room
        .split_once(':')
        .filter(|(s, c)| !s.is_empty() && !c.is_empty() && !c.contains(':'))
    else {
        return Err("webhook room name malformed".into());
    };
    if !fresh(p.created_at) {
        return Ok(());
    }
    let work = notify(v, issuer, server, channel, actor, room, sid, p.created_at);
    match tokio::time::timeout(FANOUT_TIMEOUT, work).await {
        Ok(r) => r,
        Err(_) => Err("context deadline exceeded".into()),
    }
}

/// streamStartNotifier.NotifyStreamStart.
#[allow(clippy::too_many_arguments)]
async fn notify(
    v: &Arc<Voice>,
    issuer: &str,
    server: &str,
    channel: &str,
    actor: &str,
    room: &str,
    sid: &str,
    published: i64,
) -> Result<(), String> {
    if issuer.is_empty() || room != format!("{server}:{channel}") {
        return Err("stream start notification dependencies or identifiers invalid".into());
    }
    if !fresh(published) {
        return Ok(());
    }
    if !verify(v, issuer, server, channel, actor, sid)
        .await
        .map_err(|e| format!("verify current screen share: {e}", e = err_text(&e)))?
    {
        return Ok(());
    }
    let publication = publication_id(issuer, room, sid);
    let recipients = due_recipients(&v.pool, &publication, server, actor)
        .await
        .map_err(|e| format!("list stream start recipients: {e}", e = err_text(&e)))?;
    let mut errors: Vec<String> = Vec::new();
    for recipient in recipients {
        if recipient.is_empty() || recipient == actor {
            continue;
        }
        if !fresh(published) {
            break;
        }
        // Re-query the provider so a long loop stops advertising a share
        // that has ended.
        match verify(v, issuer, server, channel, actor, sid).await {
            Err(e) => {
                errors.push(format!(
                    "verify stream before delivery: {e}",
                    e = err_text(&e)
                ));
                break;
            }
            Ok(false) => break,
            Ok(true) => {}
        }
        if !fresh(published) {
            break;
        }
        match deliver(
            &v.pool,
            &publication,
            room,
            sid,
            server,
            channel,
            actor,
            &recipient,
        )
        .await
        {
            Err(e) => errors.push(format!(
                "deliver stream start notification: {e}",
                e = err_text(&e)
            )),
            Ok(Some(json)) => {
                // broadcastNotificationCreate.
                crate::messages::hubcast::to_user(&recipient, "notification_create", &json);
            }
            Ok(None) => {}
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// streamPublicationID: sha256 of instance, room and track joined by NUL.
fn publication_id(instance: &str, room: &str, sid: &str) -> String {
    Sha256::digest(format!("{instance}\0{room}\0{sid}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ------------------------------------------------------------ verifier

/// voiceService.VerifyCurrentScreenShare. Err(ErrScreenShareNotVisible)
/// when LiveKit does not show the publication yet.
async fn verify(
    v: &Arc<Voice>,
    issuer: &str,
    server: &str,
    channel: &str,
    actor: &str,
    sid: &str,
) -> Result<bool, String> {
    if issuer.is_empty()
        || server.is_empty()
        || channel.is_empty()
        || actor.is_empty()
        || sid.is_empty()
        || actor.ends_with("_ss")
    {
        return Err("screen share verifier dependencies or identifiers invalid".into());
    }
    let ch = super::repo::channel(&v.pool, channel)
        .await
        .map_err(|e| format!("load voice channel: {e}", e = err_text(&e)))?
        .ok_or("load voice channel: not found")?;
    if ch.0 != server || ch.1 != "voice" {
        return Ok(false);
    }
    {
        let mut conn = v
            .pool
            .acquire()
            .await
            .map_err(|e| format!("verify voice server membership: {e}", e = err_text(&e)))?;
        if !crate::servers::repo::is_member(&mut conn, server, actor)
            .await
            .map_err(|e| format!("verify voice server membership: {e}", e = err_text(&e)))?
        {
            return Ok(false);
        }
    }
    // currentVoicePermissions; the fence giving up reads
    // "resolve actor voice permissions: forbidden", as Go wraps it.
    let p = super::repo::channel_perms_fresh(&v.pool, actor, channel)
        .await
        .map_err(|e| format!("resolve actor voice permissions: {e}", e = err_text(&e)))?;
    if !perm::has(p, perm::VIEW_CHANNEL)
        || !perm::has(p, super::state::CONNECT_VOICE)
        || !perm::has(p, super::state::STREAM)
    {
        return Ok(false);
    }
    if super::repo::timed_out(&v.pool, server, actor)
        .await
        .map_err(|e| format!("verify actor timeout status: {e}", e = err_text(&e)))?
    {
        return Ok(false);
    }
    if super::repo::banned(&v.pool, server, actor)
        .await
        .map_err(|e| format!("verify actor ban status: {e}", e = err_text(&e)))?
    {
        return Ok(false);
    }
    let in_voice = v
        .user_state(actor)
        .is_some_and(|s| s.channel_id == channel && s.server_id == server);
    if !in_voice {
        return Ok(false);
    }
    let inst = super::repo::instance_by_server(&v.pool, server)
        .await
        .map_err(|e| format!("load current LiveKit assignment: {e}", e = err_text(&e)))?
        .ok_or("load current LiveKit assignment: not found")?;
    if inst.id != issuer || inst.url.is_empty() {
        return Ok(false);
    }
    let key = crate::gocrypto::decrypt(&inst.api_key, &v.key)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .filter(|k| !k.is_empty())
        .ok_or("decrypt current LiveKit API key")?;
    let secret = crate::gocrypto::decrypt(&inst.api_secret, &v.key)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .filter(|s| !s.is_empty())
        .ok_or("decrypt current LiveKit API secret")?;
    let room = format!("{server}:{channel}");
    let client = RoomClient::new(&inst.url, &key, &secret);
    let check = async {
        // Web shares publish on the primary participant; native ones on
        // a distinct `_ss` participant.
        for (identity, what) in [
            (actor.to_string(), "main"),
            (format!("{actor}_ss"), "screen-share"),
        ] {
            match client.get_participant(&room, &identity).await {
                Ok(part) => {
                    if part.tracks.iter().any(|t| {
                        t.sid == sid && t.kind == VIDEO as u64 && t.source == SCREEN_SHARE as u64
                    }) {
                        return Ok(true);
                    }
                }
                Err(e) if e.code == "not_found" => {
                    return Err("authorized screen share not visible yet".to_string());
                }
                Err(e) => {
                    return Err(format!(
                        "verify {what} LiveKit participant: {e}",
                        e = err_text(&e)
                    ));
                }
            }
        }
        Err("authorized screen share not visible yet".to_string())
    };
    match tokio::time::timeout(VERIFICATION_TIMEOUT, check).await {
        Ok(r) => r,
        Err(_) => Err("verify main LiveKit participant: context deadline exceeded".into()),
    }
}

// ------------------------------------------------------------ repository

const ACTIVE_USER: &str = "u.deleted_at IS NULL AND u.is_bot=0 AND u.is_platform_banned=0
		AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)";

/// DueRecipients: at most 200 accepted, unblocked, active friends of the
/// actor in a server of at most 200 members, without a decision yet.
async fn due_recipients(
    pool: &sqlx::PgPool,
    publication: &str,
    server: &str,
    actor: &str,
) -> Result<Vec<String>, String> {
    if publication.trim().is_empty() || server.trim().is_empty() || actor.trim().is_empty() {
        return Err("stream notification requires publication, server, and actor".into());
    }
    let mut conn = pool.acquire().await.map_err(|e| err_text(&e))?;
    let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_members WHERE server_id=$1")
        .bind(server)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| {
            format!(
                "stream notification server membership count: {e}",
                e = err_text(&e)
            )
        })?;
    if members > MAX_SERVER_MEMBERS {
        return Ok(Vec::new());
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM server_members WHERE server_id=$1 AND user_id=$2)",
    )
    .bind(server)
    .bind(actor)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| {
        format!(
            "stream notification actor membership: {e}",
            e = err_text(&e)
        )
    })?;
    let active: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=$1 AND {ACTIVE_USER})"
    )))
    .bind(actor)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("stream notification actor status: {e}", e = err_text(&e)))?;
    if !member || !active {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT CASE WHEN f.user_id=$1 THEN f.friend_id ELSE f.user_id END AS friend_id
		FROM friendships f
		JOIN users u ON u.id=CASE WHEN f.user_id=$2 THEN f.friend_id ELSE f.user_id END
		JOIN server_members sm ON sm.server_id=$3 AND sm.user_id=u.id
		WHERE f.status='accepted' AND (f.user_id=$4 OR f.friend_id=$5)
		AND {ACTIVE_USER}
		AND NOT EXISTS(SELECT 1 FROM friendships b WHERE b.status='blocked' AND
			((b.user_id=$6 AND b.friend_id=u.id) OR (b.user_id=u.id AND b.friend_id=$7)))
		AND NOT EXISTS(SELECT 1 FROM stream_start_deliveries d WHERE d.publication_id=$8 AND d.recipient_id=u.id)
		ORDER BY friend_id ASC LIMIT $9"
    )))
    .bind(actor)
    .bind(actor)
    .bind(server)
    .bind(actor)
    .bind(actor)
    .bind(actor)
    .bind(actor)
    .bind(publication)
    .bind(RECIPIENT_LIMIT)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| format!("stream notification recipients: {e}", e = err_text(&e)))?;
    rows.iter()
        .map(|r| {
            r.try_get::<String, _>(0)
                .map_err(|e| format!("stream notification recipient scan: {e}", e = err_text(&e)))
        })
        .collect()
}

/// A JSON object member of a map[string]json.RawMessage (the last one
/// wins, as encoding/json does).
fn member(v: &crate::gojson::Value, key: &str) -> Option<crate::gojson::Value> {
    match v {
        crate::gojson::Value::Object(m) => m
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

/// json.Unmarshal into a map: an object, or null (a nil map).
enum Root {
    Invalid,
    Nil,
    Map(crate::gojson::Value),
}

fn as_map(raw: Option<&str>) -> Root {
    let Some(raw) = raw else { return Root::Invalid };
    match crate::gojson::parse_document(raw.as_bytes()) {
        Some(crate::gojson::Value::Null) => Root::Nil,
        Some(v @ crate::gojson::Value::Object(_)) => Root::Map(v),
        _ => Root::Invalid,
    }
}

/// json.Unmarshal(raw, &bool) == nil && enabled; null leaves false.
fn is_true(v: Option<crate::gojson::Value>) -> bool {
    matches!(v, Some(crate::gojson::Value::Bool(true)))
}

/// streamShareConsent: privacy.shareStreamUpdates must be true.
fn share_consent(raw: Option<&str>) -> bool {
    let Root::Map(root) = as_map(raw) else {
        return false;
    };
    let Some(privacy) = member(&root, "privacy") else {
        return false;
    };
    let Root::Map(privacy) = (match privacy {
        crate::gojson::Value::Null => Root::Nil,
        v @ crate::gojson::Value::Object(_) => Root::Map(v),
        _ => Root::Invalid,
    }) else {
        return false;
    };
    is_true(member(&privacy, "shareStreamUpdates"))
}

/// streamNotificationEnabled: no row, no notifications object or no
/// streamNotifications key means enabled.
fn notification_enabled(raw: Option<&str>) -> bool {
    let Some(raw) = raw else { return true };
    let Root::Map(root) = as_map(Some(raw)) else {
        return false;
    };
    let Some(notifications) = member(&root, "notifications") else {
        return true;
    };
    let Root::Map(notifications) = (match notifications {
        crate::gojson::Value::Null => Root::Nil,
        v @ crate::gojson::Value::Object(_) => Root::Map(v),
        _ => Root::Invalid,
    }) else {
        return false;
    };
    match member(&notifications, "streamNotifications") {
        None => true,
        v => is_true(v),
    }
}

/// streamEffectiveChannelPermissions: the roles' bits (ADMIN returns them
/// as they are), then the channel's role overrides.
async fn effective(
    tx: &mut PgConnection,
    user: &str,
    server: &str,
    channel: &str,
) -> Result<i64, sqlx::Error> {
    let bits: Vec<i64> = sqlx::query_scalar(
        "SELECT r.permissions FROM user_roles ur
		JOIN roles r ON r.id=ur.role_id AND r.server_id=ur.server_id
		WHERE ur.user_id=$1 AND ur.server_id=$2",
    )
    .bind(user)
    .bind(server)
    .fetch_all(&mut *tx)
    .await?;
    let base = bits.iter().fold(0, |a, b| a | b);
    if perm::has(base, perm::ADMIN) {
        return Ok(base);
    }
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT cp.allow,cp.deny FROM channel_permissions cp
		JOIN user_roles ur ON ur.role_id=cp.role_id AND ur.server_id=$1
		WHERE ur.user_id=$2 AND cp.channel_id=$3",
    )
    .bind(server)
    .bind(user)
    .bind(channel)
    .fetch_all(&mut *tx)
    .await?;
    let (allow, deny) = rows.iter().fold((0, 0), |(a, d), (x, y)| (a | x, d | y));
    Ok((base & !deny) | allow)
}

/// Deliver: one transaction records the recipient's decision and, when
/// every check passes, the notification. Some is the notification JSON
/// to broadcast after the commit.
#[allow(clippy::too_many_arguments)]
async fn deliver(
    pool: &sqlx::PgPool,
    publication: &str,
    room: &str,
    sid: &str,
    server: &str,
    channel: &str,
    actor: &str,
    recipient: &str,
) -> Result<Option<String>, String> {
    if [publication, room, sid, server, channel, actor, recipient]
        .iter()
        .any(|s| s.trim().is_empty())
        || actor == recipient
    {
        return Err("invalid stream notification identity".into());
    }
    let mut conn = pool.acquire().await.map_err(|e| err_text(&e))?;
    let mut tx = conn.begin().await.map_err(|e| err_text(&e))?;
    let out = deliver_tx(&mut tx, publication, server, channel, actor, recipient)
        .await
        .map_err(|e| crate::logx::db_err_text(&e))?;
    tx.commit().await.map_err(|e| err_text(&e))?;
    Ok(out)
}

async fn deliver_tx(
    tx: &mut PgConnection,
    publication: &str,
    server: &str,
    channel: &str,
    actor: &str,
    recipient: &str,
) -> Result<Option<String>, sqlx::Error> {
    let decided = sqlx::query(
        "INSERT INTO stream_start_deliveries(publication_id,recipient_id,actor_id)
			VALUES($1,$2,$3) ON CONFLICT(publication_id,recipient_id) DO NOTHING",
    )
    .bind(publication)
    .bind(recipient)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    if decided.rows_affected() == 0 {
        return Ok(None);
    }
    let mut users = [actor, recipient];
    users.sort_unstable();
    let mut actor_prefs = None;
    let mut recipient_prefs = None;
    for user in users {
        sqlx::query(
            "INSERT INTO user_preferences(user_id,data)
				SELECT $1,'{}' WHERE EXISTS(SELECT 1 FROM users WHERE id=$2 AND deleted_at IS NULL)
				ON CONFLICT(user_id) DO NOTHING",
        )
        .bind(user)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE user_preferences SET data=data WHERE user_id=$1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id=$1")
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?;
        let raw = raw.flatten();
        if user == actor {
            actor_prefs = raw.clone();
        }
        if user == recipient {
            recipient_prefs = raw;
        }
    }
    // Deterministic user-row and SHARE table locks keep the authorization
    // inputs stable through the commit; NOWAIT fails instead of waiting.
    sqlx::query("SELECT id FROM users WHERE id IN ($1,$2) ORDER BY id FOR SHARE NOWAIT")
        .bind(actor)
        .bind(recipient)
        .fetch_all(&mut *tx)
        .await?;
    sqlx::query(
        "LOCK TABLE bans, channels, channel_permissions, friendships, member_timeouts, roles, server_members, user_roles, account_lifecycle IN SHARE MODE NOWAIT",
    )
    .execute(&mut *tx)
    .await?;
    let pair: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM users u WHERE u.id IN ($1,$2) AND {ACTIVE_USER}"
    )))
    .bind(actor)
    .bind(recipient)
    .fetch_one(&mut *tx)
    .await?;
    if pair != 2 {
        return Ok(None);
    }
    if !share_consent(actor_prefs.as_deref()) || !notification_enabled(recipient_prefs.as_deref()) {
        return Ok(None);
    }
    let eligible: Option<bool> = sqlx::query_scalar(
        "SELECT
			(SELECT COUNT(*) FROM server_members WHERE server_id=$1)<=$2 AND
			EXISTS(SELECT 1 FROM server_members WHERE server_id=$3 AND user_id=$4) AND
			EXISTS(SELECT 1 FROM server_members WHERE server_id=$5 AND user_id=$6)",
    )
    .bind(server)
    .bind(MAX_SERVER_MEMBERS)
    .bind(server)
    .bind(actor)
    .bind(server)
    .bind(recipient)
    .fetch_one(&mut *tx)
    .await?;
    if eligible != Some(true) {
        return Ok(None);
    }
    let ch: Option<(String, String)> =
        sqlx::query_as("SELECT server_id,type FROM channels WHERE id=$1")
            .bind(channel)
            .fetch_optional(&mut *tx)
            .await?;
    match ch {
        Some((s, t)) if s == server && t == "voice" => {}
        _ => return Ok(None),
    }
    let (accepted, blocked): (bool, bool) = sqlx::query_as(
        "SELECT
			EXISTS(SELECT 1 FROM friendships f WHERE f.status='accepted' AND
				((f.user_id=$1 AND f.friend_id=$2) OR (f.user_id=$3 AND f.friend_id=$4))),
			EXISTS(SELECT 1 FROM friendships b WHERE b.status='blocked' AND
				((b.user_id=$5 AND b.friend_id=$6) OR (b.user_id=$7 AND b.friend_id=$8)))",
    )
    .bind(actor)
    .bind(recipient)
    .bind(recipient)
    .bind(actor)
    .bind(actor)
    .bind(recipient)
    .bind(recipient)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    if !accepted || blocked {
        return Ok(None);
    }
    let (banned, timed_out): (bool, bool) = sqlx::query_as(
        "SELECT
			EXISTS(SELECT 1 FROM bans WHERE server_id=$1 AND user_id=$2 AND (expires_at IS NULL OR expires_at>CURRENT_TIMESTAMP)),
			EXISTS(SELECT 1 FROM member_timeouts WHERE server_id=$3 AND user_id=$4 AND expires_at>CURRENT_TIMESTAMP)",
    )
    .bind(server)
    .bind(actor)
    .bind(server)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    if banned || timed_out {
        return Ok(None);
    }
    let actor_bits = effective(tx, actor, server, channel).await?;
    if !perm::has(actor_bits, perm::VIEW_CHANNEL)
        || !perm::has(actor_bits, super::state::CONNECT_VOICE)
        || !perm::has(actor_bits, super::state::STREAM)
    {
        return Ok(None);
    }
    let recipient_bits = effective(tx, recipient, server, channel).await?;
    if !perm::has(recipient_bits, perm::VIEW_CHANNEL) {
        return Ok(None);
    }
    let id = crate::auth::repo::random_hex(8);
    sqlx::query(
        "INSERT INTO notifications(id,user_id,kind,actor_id,payload)
			VALUES($1,$2,$3,$4,$5)",
    )
    .bind(&id)
    .bind(recipient)
    .bind("system")
    .bind(actor)
    .bind(r#"{"action":"stream_start"}"#)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE stream_start_deliveries SET notification_id=$1
			WHERE publication_id=$2 AND recipient_id=$3 AND notification_id IS NULL",
    )
    .bind(&id)
    .bind(publication)
    .bind(recipient)
    .execute(&mut *tx)
    .await?;
    // The notification as Go builds it from the row it just wrote: no
    // server, channel or message ids, the actor's public fields. A failed
    // read fails the delivery, which rolls the row back.
    crate::notifications::push::created_json(tx, &id, true)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_rules_match_go() {
        assert!(!share_consent(None));
        assert!(!share_consent(Some("{}")));
        assert!(!share_consent(Some(r#"{"privacy":null}"#)));
        assert!(!share_consent(Some(
            r#"{"privacy":{"shareStreamUpdates":"true"}}"#
        )));
        assert!(share_consent(Some(
            r#"{"privacy":{"shareStreamUpdates":true}}"#
        )));
        assert!(notification_enabled(None));
        assert!(notification_enabled(Some("{}")));
        assert!(!notification_enabled(Some("null")));
        assert!(!notification_enabled(Some("x")));
        assert!(!notification_enabled(Some(r#"{"notifications":null}"#)));
        assert!(notification_enabled(Some(r#"{"notifications":{}}"#)));
        assert!(!notification_enabled(Some(
            r#"{"notifications":{"streamNotifications":null}}"#
        )));
        assert!(!notification_enabled(Some(
            r#"{"notifications":{"streamNotifications":false}}"#
        )));
        assert!(notification_enabled(Some(
            r#"{"notifications":{"streamNotifications":true}}"#
        )));
    }

    #[test]
    fn publication_ids_hash_the_triple() {
        assert_eq!(publication_id("i", "s:c", "TR").len(), 64);
        assert_ne!(
            publication_id("i", "s:c", "TR"),
            publication_id("i", "s:c", "TS")
        );
    }
}
