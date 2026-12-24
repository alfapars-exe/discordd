//! handlers/clip_recording.go and services/clip_recording_service.go: the
//! consent snapshot of a voice channel (who allowed their voice in clips)
//! and the in-memory recording sessions, logged to app_logs.
use crate::logx::err_text;

use crate::admin::applog::Level;
use crate::auth::handlers::{body_limit, query_get, read_body};
use crate::gojson::{self, Kind, Value};
use crate::goresp::{self, GoError, Obj, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

struct Session {
    owner: String,
    server: String,
    channel: String,
}

#[derive(Default)]
struct Sessions {
    by_id: HashMap<String, Session>,
    by_owner: HashMap<String, String>,
}

static SESSIONS: LazyLock<Mutex<Sessions>> = LazyLock::new(|| Mutex::new(Sessions::default()));

fn sessions() -> std::sync::MutexGuard<'static, Sessions> {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// clipActor: a non-bot user inside a server context.
fn actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    match &ctx.user {
        Some(u) if !u.is_bot && !ctx.server_id.is_empty() => Ok(u.id.clone()),
        _ => Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        )),
    }
}

/// json.Unmarshal of the preferences into
/// struct{Privacy struct{ClipVoiceConsent bool}}: the flag, or None when
/// Go's decode fails.
fn clip_consent(data: &str) -> Option<bool> {
    let mut consent = false;
    match gojson::parse_document(data.as_bytes())? {
        Value::Null => {}
        Value::Object(top) => {
            for (k, v) in top {
                if gojson::field_index(&["privacy"], &k).is_none() {
                    continue;
                }
                match v {
                    Value::Null => {}
                    Value::Object(privacy) => {
                        for (k, v) in privacy {
                            if gojson::field_index(&["clipVoiceConsent"], &k).is_none() {
                                continue;
                            }
                            match v {
                                Value::Null => {}
                                Value::Bool(b) => consent = b,
                                _ => return None,
                            }
                        }
                    }
                    _ => return None,
                }
            }
        }
        _ => return None,
    }
    Some(consent)
}

fn json_ids(ids: &[String]) -> String {
    format!(
        "[{}]",
        ids.iter()
            .map(|s| goresp::json_string(s))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// clipRecordingService.Snapshot: (included, excluded), sorted.
async fn snapshot(
    app: &App,
    owner: &str,
    server: &str,
    channel: &str,
) -> Result<(Vec<String>, Vec<String>), GoError> {
    let voice = crate::voice::get();
    let in_channel = voice
        .as_ref()
        .and_then(|v| v.user_state(owner))
        .is_some_and(|s| s.server_id == server && s.channel_id == channel);
    if !in_channel {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "recorder is not in this voice channel",
        ));
    }
    let participants = voice
        .map(|v| v.channel_participants(channel))
        .unwrap_or_default();
    let (mut included, mut excluded) = (Vec::new(), Vec::new());
    for p in participants {
        let data: Option<String> =
            sqlx::query_scalar("SELECT data::text FROM user_preferences WHERE user_id = $1")
                .bind(&p.user_id)
                .fetch_optional(&app.media.pool)
                .await
                .map_err(|e| {
                    GoError::chain(
                        Sentinel::Internal,
                        format!("read preferences: {e}", e = err_text(&e)),
                    )
                })?;
        let consented = match data {
            None => false,
            Some(d) if d.is_empty() => false,
            Some(d) => clip_consent(&d).ok_or_else(|| {
                GoError::chain(Sentinel::Internal, "invalid preferences document")
            })?,
        };
        if consented {
            included.push(p.user_id);
        } else {
            excluded.push(p.user_id);
        }
    }
    included.sort();
    excluded.sort();
    Ok((included, excluded))
}

fn snapshot_json(recording: Option<&str>, included: &[String], excluded: &[String]) -> String {
    let mut o = Obj::new();
    if let Some(id) = recording {
        o = o.str("recording_id", id);
    }
    o.raw("included_user_ids", &json_ids(included))
        .raw("excluded_user_ids", &json_ids(excluded))
        .finish()
}

fn log(user: &str, server: &str, message: &str, meta: BTreeMap<String, String>, request_id: &str) {
    if let Some(v) = crate::voice::get() {
        v.app_log.log(
            Level::Info,
            "voice",
            Some(user),
            Some(server),
            message,
            &meta,
            request_id,
        );
    }
}

/// GET /api/servers/{serverId}/voice/clips/consent.
pub fn consent(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let channel = query_get(ctx.request.uri().query(), "channel_id");
        match snapshot(&app, &user, &ctx.server_id, &channel).await {
            Ok((inc, exc)) => goresp::success(StatusCode::OK, &snapshot_json(None, &inc, &exc)),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/{serverId}/voice/clips/start.
pub fn start(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (fields, result) = gojson::decode(&body, &[("channel_id", Kind::Str)]);
        if result.is_err() || fields[0].string().is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "channel_id is required");
        }
        let channel = fields[0].string();
        let server = ctx.server_id.clone();
        let (inc, exc) = match snapshot(&app, &user, &server, &channel).await {
            Ok(s) => s,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        let id = crate::auth::repo::random_hex(16);
        {
            let mut s = sessions();
            if let Some(previous) = s.by_owner.remove(&user) {
                s.by_id.remove(&previous);
            }
            s.by_id.insert(
                id.clone(),
                Session {
                    owner: user.clone(),
                    server: server.clone(),
                    channel: channel.clone(),
                },
            );
            s.by_owner.insert(user.clone(), id.clone());
        }
        let meta = BTreeMap::from([
            ("recording_id".to_string(), id.clone()),
            ("channel_id".to_string(), channel.clone()),
            ("included_user_ids".to_string(), inc.join(",")),
            ("excluded_user_ids".to_string(), exc.join(",")),
        ]);
        log(
            &user,
            &server,
            "clip_recording_started",
            meta,
            &ctx.request_id,
        );
        goresp::success(StatusCode::CREATED, &snapshot_json(Some(&id), &inc, &exc))
    })
}

/// POST /api/servers/{serverId}/voice/clips/{recordingId}/stop.
pub fn stop(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (fields, result) = gojson::decode(
            &body,
            &[("channel_id", Kind::Str), ("duration_ms", Kind::Int)],
        );
        if result.is_err() || fields[0].string().is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let duration = fields[1].int().unwrap_or(0);
        if !(0..=3_600_000).contains(&duration) {
            return goresp::error(
                &GoError::new(Sentinel::BadRequest, "invalid clip duration"),
                &ctx.request_id,
            );
        }
        let channel = fields[0].string();
        let server = ctx.server_id.clone();
        let recording = ctx.path_value("recordingId");
        let found = {
            let mut s = sessions();
            let ok = s
                .by_id
                .get(&recording)
                .is_some_and(|x| x.owner == user && x.server == server && x.channel == channel);
            if ok {
                s.by_id.remove(&recording);
                s.by_owner.remove(&user);
            }
            ok
        };
        if !found {
            return goresp::error(
                &GoError::new(Sentinel::NotFound, "recording session not found"),
                &ctx.request_id,
            );
        }
        let (inc, exc) = match snapshot(&app, &user, &server, &channel).await {
            Ok(s) => s,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        let meta = BTreeMap::from([
            ("recording_id".to_string(), recording),
            ("channel_id".to_string(), channel),
            ("duration_ms".to_string(), duration.to_string()),
            ("final_included_user_ids".to_string(), inc.join(",")),
            ("final_excluded_user_ids".to_string(), exc.join(",")),
        ]);
        log(
            &user,
            &server,
            "clip_recording_stopped",
            meta,
            &ctx.request_id,
        );
        super::no_content()
    })
}

#[cfg(test)]
mod tests {
    use super::clip_consent;

    #[test]
    fn consent_decodes_like_go() {
        assert_eq!(clip_consent("{}"), Some(false));
        assert_eq!(
            clip_consent(r#"{"privacy":{"clipVoiceConsent":true}}"#),
            Some(true)
        );
        assert_eq!(
            clip_consent(r#"{"PRIVACY":{"clipvoiceconsent":true}}"#),
            Some(true)
        );
        assert_eq!(
            clip_consent(r#"{"privacy":{"clipVoiceConsent":"yes"}}"#),
            None
        );
        assert_eq!(clip_consent(r#"{"privacy":5}"#), None);
        assert_eq!(clip_consent("[]"), None);
    }
}
