//! services/game_activity_privacy.go: who may see a user's game activity
//! (CanView) and whether the user publishes it at all (CanPublish), over
//! the PostgreSQL branch of the repository reads it uses. Any error is a
//! denial for the activity service; the join policy propagates it.

use crate::gojson::{self, Value};
use crate::goresp::{GoError, Sentinel, Wrap};
use sqlx::PgPool;
use std::collections::BTreeMap;

pub type PResult<T> = Result<T, GoError>;

fn internal(detail: &str) -> GoError {
    GoError::chain(Sentinel::Internal, detail)
}

/// gameActivityPrivacySettings.
#[derive(Debug, Default, PartialEq)]
pub struct Settings {
    pub share: bool,
    pub new_server_audience: &'static str,
    pub server_overrides: BTreeMap<String, bool>,
}

/// readSettings over a (filtered) preferences document: json.Unmarshal into
/// `struct{Privacy *struct{Share *bool; NewServerAudience *string;
/// ServerOverrides map[string]bool}}` (keys case-insensitive, null resets a
/// pointer or map, a repeated object merges, any type error fails), then
/// the audience, the override count and the override keys are checked.
pub fn read_settings(data: &[u8]) -> Option<Settings> {
    #[derive(Default)]
    struct Privacy {
        share: Option<bool>,
        audience: Option<String>,
        overrides: Option<BTreeMap<String, bool>>,
    }
    let mut settings = Settings {
        new_server_audience: "none",
        ..Settings::default()
    };
    if data.is_empty() {
        return Some(settings);
    }
    let members = match gojson::parse_document(data)? {
        Value::Null => return Some(settings),
        Value::Object(m) => m,
        _ => return None,
    };
    let mut ok = true;
    let mut privacy: Option<Privacy> = None;
    for (key, value) in members {
        if gojson::fold(&key) != "privacy" {
            continue;
        }
        match value {
            Value::Null => privacy = None,
            Value::Object(inner) => {
                let p = privacy.get_or_insert_with(Privacy::default);
                for (k, v) in inner {
                    match (gojson::fold(&k).as_str(), v) {
                        ("sharegameactivity", Value::Null) => p.share = None,
                        ("sharegameactivity", Value::Bool(b)) => p.share = Some(b),
                        ("gameactivitynewserveraudience", Value::Null) => p.audience = None,
                        ("gameactivitynewserveraudience", Value::Str(s)) => p.audience = Some(s),
                        ("gameactivityserveroverrides", Value::Null) => p.overrides = None,
                        ("gameactivityserveroverrides", Value::Object(entries)) => {
                            let map = p.overrides.get_or_insert_with(BTreeMap::new);
                            for (id, flag) in entries {
                                match flag {
                                    Value::Bool(b) => {
                                        map.insert(id, b);
                                    }
                                    Value::Null => {
                                        map.insert(id, false);
                                    }
                                    _ => ok = false,
                                }
                            }
                        }
                        (
                            "sharegameactivity"
                            | "gameactivitynewserveraudience"
                            | "gameactivityserveroverrides",
                            _,
                        ) => ok = false,
                        _ => {}
                    }
                }
            }
            _ => ok = false,
        }
    }
    if !ok {
        return None;
    }
    let Some(p) = privacy else {
        return Some(settings);
    };
    settings.share = p.share.unwrap_or(false);
    if let Some(a) = p.audience {
        settings.new_server_audience = match a.as_str() {
            "all" => "all",
            "small" => "small",
            "none" => "none",
            _ => return None,
        };
    }
    let overrides = p.overrides.unwrap_or_default();
    if overrides.len() > 1024 {
        return None;
    }
    if overrides.keys().any(|id| {
        id.is_empty()
            || id.len() > 256
            || ["__proto__", "constructor", "prototype"].contains(&id.as_str())
    }) {
        return None;
    }
    settings.server_overrides = overrides;
    Some(settings)
}

/// sqlitePreferencesRepo.Get: the filtered document, "{}" without a row.
pub async fn preferences(pool: &PgPool, user: &str) -> PResult<String> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await
            .wrap("read preferences")?;
    match stored {
        None => Ok("{}".into()),
        Some(s) => crate::users::prefs::filter(s.as_bytes())
            .ok_or_else(|| internal("read preferences: invalid stored preferences")),
    }
}

async fn settings(pool: &PgPool, user: &str) -> PResult<Settings> {
    let data = preferences(pool, user)
        .await
        .wrap("game activity privacy: read preferences")?;
    read_settings(data.as_bytes())
        .ok_or_else(|| internal("game activity privacy: decode preferences: invalid settings"))
}

/// sqliteFriendshipRepo.IsBlocked.
pub async fn is_blocked(pool: &PgPool, a: &str, b: &str) -> PResult<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM friendships WHERE status = 'blocked' \
         AND ((user_id = $1 AND friend_id = $2) OR (user_id = $2 AND friend_id = $1)))",
    )
    .bind(a)
    .bind(b)
    .fetch_one(pool)
    .await
    .wrap("friendship is blocked check")
}

/// sqliteFriendshipRepo.GetByPair: the status of the pair's row (a block
/// first, then the viewer's own row), None for pkg.ErrNotFound.
pub async fn friendship_status(pool: &PgPool, a: &str, b: &str) -> PResult<Option<String>> {
    sqlx::query_scalar(
        "SELECT status FROM friendships \
         WHERE (user_id = $1 AND friend_id = $2) OR (user_id = $2 AND friend_id = $1) \
         ORDER BY CASE WHEN status = 'blocked' THEN 0 ELSE 1 END, \
                  CASE WHEN user_id = $1 THEN 0 ELSE 1 END, id LIMIT 1",
    )
    .bind(a)
    .bind(b)
    .fetch_optional(pool)
    .await
    .wrap("friendship get by pair")
}

/// sqliteFriendshipRepo.ListFriends' user ids (accepted, both directions).
pub async fn accepted_friends(pool: &PgPool, user: &str) -> PResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT u.id FROM friendships f JOIN users u ON u.id = f.friend_id \
         WHERE f.user_id = $1 AND f.status = 'accepted' \
         UNION \
         SELECT u.id FROM friendships f JOIN users u ON u.id = f.user_id \
         WHERE f.friend_id = $1 AND f.status = 'accepted'",
    )
    .bind(user)
    .fetch_all(pool)
    .await
    .wrap("friendship list friends")
}

/// GetUserServers' ids, in its order.
pub async fn user_servers(pool: &PgPool, user: &str) -> PResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT s.id FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
         WHERE sm.user_id = $1 ORDER BY sm.position ASC, sm.joined_at ASC",
    )
    .bind(user)
    .fetch_all(pool)
    .await
    .wrap("failed to get user servers")
}

/// ListMemberIDs.
pub async fn member_ids(pool: &PgPool, server: &str) -> PResult<Vec<String>> {
    sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = $1")
        .bind(server)
        .fetch_all(pool)
        .await
        .wrap("failed to list member ids")
}

/// IsMember.
pub async fn is_member(pool: &PgPool, server: &str, user: &str) -> PResult<bool> {
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2 LIMIT 1",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(pool)
    .await
    .wrap("failed to check server membership")?;
    Ok(row.is_some())
}

/// sqliteBanRepo.Exists: an active ban.
pub async fn is_banned(pool: &PgPool, server: &str, user: &str) -> PResult<bool> {
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM bans WHERE server_id = $1 AND user_id = $2 \
         AND (expires_at IS NULL OR expires_at > CURRENT_TIMESTAMP) LIMIT 1",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(pool)
    .await
    .wrap("failed to check ban existence")?;
    Ok(row.is_some())
}

/// GetMemberGameActivityAudience: the join-time snapshot (None for a
/// legacy NULL row); no row is pkg.ErrNotFound.
async fn member_audience(pool: &PgPool, server: &str, user: &str) -> PResult<Option<bool>> {
    let row: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT game_activity_audience FROM server_members WHERE server_id = $1 AND user_id = $2",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(pool)
    .await
    .wrap("failed to read member game activity snapshot")?;
    match row {
        None => Err(GoError::bare(Sentinel::NotFound)),
        Some(v) => Ok(v.map(|n| n == 1)),
    }
}

/// gameActivityPrivacyPolicy.CanView.
pub async fn can_view(pool: &PgPool, viewer: &str, target: &str, server: &str) -> PResult<bool> {
    if viewer.is_empty() || target.is_empty() {
        return Err(internal(
            "game activity privacy: viewer and target IDs are required",
        ));
    }
    if viewer == target {
        return Ok(true);
    }
    let settings = settings(pool, target).await?;
    if !settings.share {
        return Ok(false);
    }
    if !crate::hub::publish::is_visible_online(target) {
        return Ok(false);
    }
    if is_blocked(pool, viewer, target)
        .await
        .wrap("game activity privacy: check blocks")?
    {
        return Ok(false);
    }
    let friendship = friendship_status(pool, viewer, target)
        .await
        .wrap("game activity privacy: read friendship")?;
    if server.is_empty() {
        return Ok(friendship.as_deref() == Some("accepted"));
    }
    let viewer_member = is_member(pool, server, viewer)
        .await
        .wrap("game activity privacy: check viewer server membership")?;
    let target_member = is_member(pool, server, target)
        .await
        .wrap("game activity privacy: check target server membership")?;
    if !viewer_member || !target_member {
        return Ok(false);
    }
    let viewer_banned = is_banned(pool, server, viewer)
        .await
        .wrap("game activity privacy: check viewer server ban")?;
    let target_banned = is_banned(pool, server, target)
        .await
        .wrap("game activity privacy: check target server ban")?;
    if viewer_banned || target_banned {
        return Ok(false);
    }
    if let Some(v) = settings.server_overrides.get(server) {
        return Ok(*v);
    }
    Ok(member_audience(pool, server, target)
        .await
        .wrap("game activity privacy: read membership audience snapshot")?
        == Some(true))
}

/// gameActivityPrivacyPolicy.CanPublish: opted in and visibly online.
pub async fn can_publish(pool: &PgPool, target: &str) -> PResult<bool> {
    if target.is_empty() {
        return Err(internal("game activity privacy: target ID is required"));
    }
    let settings = settings(pool, target).await?;
    if !settings.share {
        return Ok(false);
    }
    Ok(crate::hub::publish::is_visible_online(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_decode_like_json_unmarshal() {
        let s = read_settings(br#"{"privacy":{"shareGameActivity":true}}"#).unwrap();
        assert!(s.share);
        assert_eq!(s.new_server_audience, "none");
        let s = read_settings(
            br#"{"PRIVACY":{"ShareGameActivity":true,"gameActivityNewServerAudience":"small","gameActivityServerOverrides":{"s1":true,"s2":null}}}"#,
        )
        .unwrap();
        assert_eq!(s.new_server_audience, "small");
        assert_eq!(s.server_overrides.get("s2"), Some(&false));
        assert!(read_settings(br#"{"privacy":{"shareGameActivity":"yes"}}"#).is_none());
        assert!(read_settings(br#"{"privacy":{"gameActivityNewServerAudience":""}}"#).is_none());
        assert!(
            read_settings(br#"{"privacy":{"gameActivityServerOverrides":{"__proto__":true}}}"#)
                .is_none()
        );
        assert!(read_settings(b"[]").is_none());
        assert!(!read_settings(b"null").unwrap().share);
        let merged = read_settings(
            br#"{"privacy":{"shareGameActivity":true},"privacy":{"gameActivityNewServerAudience":"all"}}"#,
        )
        .unwrap();
        assert!(merged.share);
        assert_eq!(merged.new_server_audience, "all");
    }
}
