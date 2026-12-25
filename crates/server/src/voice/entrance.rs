//! entranceService.OnVoiceJoined: a fresh voice join plays the joiner's
//! entrance sound to everyone in the channel, at most once per 30 s.

use super::Voice;
use crate::gojson::{self, Value};
use crate::goresp::Obj;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const COOLDOWN: Duration = Duration::from_secs(30);
const PRUNE_AT: usize = 4096;
const MAX_DURATION_MS: i64 = 5000;
const USE_ENTRANCE_SOUND: i64 = 1 << 21;

static LAST_PLAYED: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn recently_played(user: &str) -> bool {
    let m = LAST_PLAYED.lock().unwrap_or_else(|e| e.into_inner());
    m.get(user).is_some_and(|t| t.elapsed() < COOLDOWN)
}

fn claim_cooldown(user: &str) -> bool {
    let mut m = LAST_PLAYED.lock().unwrap_or_else(|e| e.into_inner());
    if m.get(user).is_some_and(|t| t.elapsed() < COOLDOWN) {
        return false;
    }
    if m.len() >= PRUNE_AT {
        m.retain(|_, t| t.elapsed() < COOLDOWN);
    }
    m.insert(user.to_string(), Instant::now());
    true
}

fn clip_url_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("/api/uploads/entrance/") else {
        return false;
    };
    let Some(hex) = rest.strip_suffix(".wav") else {
        return false;
    };
    hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Fired in the background after a join that changed channel, as a child of
/// that join (voice_state.go:542-544).
pub fn on_voice_joined(v: Arc<Voice>, user: &str, server: &str, channel: &str) {
    let (user, server, channel) = (user.to_string(), server.to_string(), channel.to_string());
    super::lifecycle::spawn_child(async move {
        let _ =
            tokio::time::timeout(Duration::from_secs(5), play(&v, &user, &server, &channel)).await;
    });
}

async fn play(v: &Arc<Voice>, user: &str, server: &str, channel: &str) {
    if recently_played(user) {
        return;
    }
    let settings: Result<Option<(i64, i64)>, _> = sqlx::query_as(
        "SELECT enabled::bigint, max_duration_ms::bigint FROM server_entrance_settings WHERE server_id = $1",
    )
    .bind(server)
    .fetch_optional(&v.pool)
    .await;
    let max_ms = match settings {
        Ok(None) => MAX_DURATION_MS,
        Ok(Some((enabled, max))) if enabled != 0 => max,
        _ => return,
    };
    let exists = |sql: &'static str, a: String, b: Option<String>| {
        let pool = v.pool.clone();
        async move {
            let mut q = sqlx::query_scalar::<_, bool>(sql).bind(a);
            if let Some(b) = b {
                q = q.bind(b);
            }
            q.fetch_one(&pool).await
        }
    };
    if !matches!(
        exists(
            "SELECT EXISTS(SELECT 1 FROM channel_entrance_disabled WHERE channel_id = $1)",
            channel.to_string(),
            None
        )
        .await,
        Ok(false)
    ) {
        return;
    }
    if !matches!(
        exists(
            "SELECT EXISTS(SELECT 1 FROM server_entrance_mutes WHERE server_id = $1 AND user_id = $2)",
            server.to_string(),
            Some(user.to_string())
        )
        .await,
        Ok(false)
    ) {
        return;
    }
    match super::repo::channel_perms(&v.pool, user, channel).await {
        Ok(p) if crate::servers::perm::has(p, USE_ENTRANCE_SOUND) => {}
        _ => return,
    }
    type Selection = (String, Option<String>, Option<i64>, Option<String>);
    let sel: Result<Option<Selection>, _> = sqlx::query_as(
        "SELECT sel.kind, snd.file_url, snd.duration_ms::bigint, sel.preset
		 FROM user_entrance_selection sel
		 LEFT JOIN user_entrance_sounds snd ON snd.id = sel.sound_id AND snd.user_id = sel.user_id
		 WHERE sel.user_id = $1 AND sel.scope_server_id IN ($2, '')
		   AND (sel.kind = 'preset' OR snd.id IS NOT NULL)
		 ORDER BY sel.scope_server_id DESC
		 LIMIT 1",
    )
    .bind(user)
    .bind(server)
    .fetch_optional(&v.pool)
    .await;
    let Ok(Some((kind, url, duration, preset))) = sel else {
        return;
    };
    let mut sound_url = String::new();
    let mut preset_json: Option<String> = None;
    let duration = match kind.as_str() {
        "clip" => {
            let url = url.unwrap_or_default();
            if !clip_url_ok(&url) {
                return;
            }
            sound_url = url;
            duration.unwrap_or(0)
        }
        "preset" => {
            let Some(p) =
                crate::media::entrance::validate_preset(preset.unwrap_or_default().as_bytes())
            else {
                return;
            };
            let d = match gojson::parse_document(p.as_bytes()) {
                Some(Value::Object(m)) => m
                    .into_iter()
                    .find(|(k, _)| k == "duration_ms")
                    .and_then(|(_, v)| match v {
                        Value::Num(n) => gojson::go_int(&n),
                        _ => None,
                    })
                    .unwrap_or(0),
                _ => 0,
            };
            preset_json = Some(p);
            d
        }
        _ => return,
    };
    let play_ms = duration.min(max_ms);
    if v.user_state(user).is_none_or(|s| s.channel_id != channel) {
        return;
    }
    let recipients: Vec<String> = v
        .channel_participants(channel)
        .into_iter()
        .map(|p| p.user_id)
        .collect();
    if !claim_cooldown(user) {
        return;
    }
    let mut o = Obj::new()
        .str("server_id", server)
        .str("channel_id", channel)
        .str("user_id", user)
        .str("kind", &kind);
    if !sound_url.is_empty() {
        o = o.str("sound_url", &sound_url);
    }
    if let Some(p) = &preset_json {
        o = o.raw("preset", p);
    }
    let data = o.raw("play_ms", &play_ms.to_string()).finish();
    crate::hub::publish::to_users(
        &recipients,
        crate::hub::Frame {
            op: "entrance_sound_play",
            data: &data,
            ..crate::hub::Frame::default()
        },
    );
}
