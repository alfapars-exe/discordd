//! handlers/voice.go: the voice and screen-share tokens and the server's
//! visible voice states.
use crate::logx::err_text;

use super::state::VoiceState;
use crate::auth::handlers::{body_limit, read_body};
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, error_message};
use crate::servers::perm;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

/// pkg.TimeVoiceToken / MarkVoiceTime: Server-Timing entries.
struct Timing {
    last: Instant,
    marks: Vec<String>,
}

impl Timing {
    fn new() -> Timing {
        Timing {
            last: Instant::now(),
            marks: Vec::new(),
        }
    }

    fn mark(&mut self, name: &str) {
        let now = Instant::now();
        let ms = now.duration_since(self.last).as_micros() as f64 / 1000.0;
        self.marks.push(format!("{name};dur={ms:.1}"));
        self.last = now;
    }

    fn apply(self, mut res: Response<Body>) -> Response<Body> {
        for m in self.marks {
            if let Ok(v) = HeaderValue::from_str(&m) {
                res.headers_mut().append("server-timing", v);
            }
        }
        res
    }
}

fn names(ctx: &Ctx) -> (String, String, String) {
    let u = ctx.user.as_ref().expect("auth gate");
    (
        u.id.clone(),
        u.username.clone(),
        u.display_name.clone().unwrap_or_default(),
    )
}

/// The VoiceTokenRequest body: its channel_id, or the refusal.
async fn channel_of(ctx: &mut Ctx) -> Result<String, Response<Body>> {
    let limit = body_limit(ctx);
    let body = read_body(ctx, limit).await;
    let (f, res) = gojson::decode(&body, &[("channel_id", Kind::Str)]);
    if res.is_err() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "invalid request body",
        ));
    }
    let channel = f[0].string();
    if channel.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "channel_id is required",
        ));
    }
    Ok(channel)
}

fn reply(r: Result<String, GoError>, ctx: &Ctx) -> Response<Body> {
    match r {
        Ok(json) => goresp::success(StatusCode::OK, &json),
        Err(e) => goresp::error(&e, &ctx.request_id),
    }
}

/// POST /api/servers/{serverId}/voice/token.
pub fn token(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let mut timing = Timing::new();
        timing.mark("auth");
        let channel = match channel_of(&mut ctx).await {
            Ok(c) => c,
            Err(res) => return timing.apply(res),
        };
        let Some(v) = super::get() else {
            return error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal server error");
        };
        let (user, username, display) = names(&ctx);
        let server = ctx.path_value("serverId");
        let r = super::token::generate_timed(
            &v,
            &user,
            &username,
            &display,
            &server,
            &channel,
            &mut |name: &str| timing.mark(name),
        )
        .await;
        let res = reply(r, &ctx);
        timing.apply(res)
    })
}

/// POST /api/servers/{serverId}/voice/screen-share-token.
pub fn screen_share_token(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = match channel_of(&mut ctx).await {
            Ok(c) => c,
            Err(res) => return res,
        };
        let Some(v) = super::get() else {
            return error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal server error");
        };
        let (user, username, display) = names(&ctx);
        let r = super::token::screen_share(&v, &user, &username, &display, &channel).await;
        reply(r, &ctx)
    })
}

/// The voice channels of `server` the viewer may see, or None when the
/// viewer is not a member.
async fn visible_channels(
    v: &super::Voice,
    viewer: &str,
    server: &str,
    needed: &HashSet<&str>,
) -> Result<HashSet<String>, String> {
    let member: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2 LIMIT 1",
    )
    .bind(server)
    .bind(viewer)
    .fetch_optional(&v.pool)
    .await
    .map_err(|e| err_text(&e))?;
    let mut allowed = HashSet::new();
    if member.is_none() {
        return Ok(allowed);
    }
    let channels: Vec<(String,)> =
        sqlx::query_as("SELECT id FROM channels WHERE server_id = $1 AND type = 'voice'")
            .bind(server)
            .fetch_all(&v.pool)
            .await
            .map_err(|e| err_text(&e))?;
    for (id,) in &channels {
        if !needed.contains(id.as_str()) {
            continue;
        }
        let p = super::repo::channel_perms(&v.pool, viewer, id).await?;
        if perm::has(p, perm::VIEW_CHANNEL) {
            allowed.insert(id.clone());
        }
    }
    Ok(allowed)
}

/// FilterVisibleVoiceStates: the states in channels the viewer can see,
/// in input order, and the error of any server that failed.
pub(crate) async fn filter_visible(
    v: &super::Voice,
    viewer: &str,
    servers: &[String],
    states: Vec<VoiceState>,
) -> (Vec<VoiceState>, Option<String>) {
    let allowed_servers: HashSet<&str> = servers
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut visible: HashSet<(String, String)> = HashSet::new();
    let mut err = None;
    let mut done = HashSet::new();
    for server in servers {
        if !allowed_servers.contains(server.as_str()) || !done.insert(server.clone()) {
            continue;
        }
        let needed: HashSet<&str> = states
            .iter()
            .filter(|s| &s.server_id == server && !s.channel_id.is_empty())
            .map(|s| s.channel_id.as_str())
            .collect();
        if needed.is_empty() {
            continue;
        }
        match visible_channels(v, viewer, server, &needed).await {
            Ok(set) => visible.extend(set.into_iter().map(|c| (server.clone(), c))),
            Err(e) => err = Some(e),
        }
    }
    let out = states
        .into_iter()
        .filter(|s| visible.contains(&(s.server_id.clone(), s.channel_id.clone())))
        .collect();
    (out, err)
}

/// GET /api/servers/{serverId}/voice/states.
pub fn voice_states(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        if ctx.server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "serverId is required");
        }
        let Some(v) = super::get() else {
            return error_message(
                StatusCode::INTERNAL_SERVER_ERROR,
                "voice state visibility is unavailable",
            );
        };
        let mut states = v.all_states();
        states.sort_by(|a, b| a.user_id.cmp(&b.user_id));
        match filter_visible(&v, &user, std::slice::from_ref(&ctx.server_id), states).await {
            (list, None) => {
                let items: Vec<String> = list.iter().map(VoiceState::to_json).collect();
                goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
            }
            (_, Some(e)) => {
                eprintln!(
                    "ERROR failed to resolve voice state visibility request_id={} err={e:?}",
                    ctx.request_id
                );
                crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &e);
                error_message(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to resolve voice state visibility",
                )
            }
        }
    })
}

/// ws.Handler.sendVoiceStatesSync's `d`: the snapshot filtered to what the
/// viewer can see in `servers`, with the epoch and revision it was read at.
pub(crate) async fn states_sync(viewer: &str, servers: &[String]) -> String {
    let epoch = crate::hub::voice_epoch();
    let Some(v) = super::get() else {
        return crate::goresp::Obj::new()
            .raw("states", "[]")
            .str("voice_epoch", epoch)
            .finish();
    };
    let (states, viewers, revision) = v.snapshot();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        filter_visible(&v, viewer, servers, states),
    )
    .await;
    let states = match read {
        Ok((list, err)) => {
            if let Some(e) = err {
                eprintln!(
                    "ERROR ws.handler voice state snapshot visibility filtering failed user_id={viewer} err={e:?}"
                );
                crate::logx::Rec::error(
                    "ws.handler",
                    "voice state snapshot visibility filtering failed",
                )
                .str("user_id", viewer)
                .err("err", &e)
                .forward();
            }
            list
        }
        Err(_) => {
            eprintln!(
                "ERROR ws.handler voice state snapshot visibility filtering failed user_id={viewer} err=\"context deadline exceeded\""
            );
            crate::logx::Rec::error(
                "ws.handler",
                "voice state snapshot visibility filtering failed",
            )
            .str("user_id", viewer)
            .err("err", "context deadline exceeded")
            .forward();
            Vec::new()
        }
    };
    let items: Vec<String> = states
        .iter()
        .map(|s| {
            let json = s.to_json();
            match viewers.get(&s.user_id) {
                Some(list) if s.is_streaming && !list.is_empty() => format!(
                    "{},\"screen_share_viewers\":{}}}",
                    &json[..json.len() - 1],
                    super::state::json_list(list)
                ),
                _ => json,
            }
        })
        .collect();
    let mut o = crate::goresp::Obj::new()
        .raw("states", &format!("[{}]", items.join(",")))
        .str("voice_epoch", epoch);
    if revision != 0 {
        o = o.raw("voice_revision", &revision.to_string());
    }
    o.finish()
}
