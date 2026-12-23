//! handlers/music.go, music_control.go and music_access_scope.go.
//!
//! Go extends the per-response write deadline for Play (45 s) and Search
//! (25 s) past the server's 15 s WriteTimeout, and so do these handlers
//! (linger.rs keeps the deadlines).

use super::service::{AccessScope, Call, Command};
use super::{
    MusicErr, MusicVoice, PERM_MANAGE_CHANNELS, PERM_SPEAK, PERM_VIEW_CHANNEL, metadata,
    parse_uint, tracks_json,
};
use crate::auth::handlers::{query_all, query_get, read_body};
use crate::gojson::{self, Kind, Value};
use crate::goresp::{self, GoError, Sentinel};
use crate::servers::perm;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode};
use std::sync::Arc;

type Res = Response<Body>;

/// maxMusicQueueMutationItems.
const MAX_MUTATION_ITEMS: usize = 200;

/// playWriteDeadline and searchWriteDeadline.
const PLAY_WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);
const SEARCH_WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(25);

fn ok_status() -> Res {
    goresp::success(StatusCode::OK, "{\"status\":\"ok\"}")
}

fn no_user() -> Res {
    goresp::error_message(StatusCode::UNAUTHORIZED, "user not found in context")
}

/// pkg.Error(w, err) for a music error.
fn go_error(ctx: &Ctx, err: &MusicErr) -> Res {
    match err {
        MusicErr::Go(g) => goresp::error(g, &ctx.request_id),
        other => {
            eprintln!(
                "ERROR handler.music request_id={} err={other:?}",
                ctx.request_id
            );
            crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &other.text());
            goresp::error(&GoError::bare(Sentinel::Internal), &ctx.request_id)
        }
    }
}

/// musicControlError.
fn control_error(ctx: &Ctx, err: &MusicErr) -> Res {
    match err {
        MusicErr::RateLimited => goresp::error_message(
            StatusCode::TOO_MANY_REQUESTS,
            "too many play requests, please wait",
        ),
        MusicErr::ProtocolRequired => goresp::error_code(
            StatusCode::PRECONDITION_REQUIRED,
            "music protocol 2 metadata required",
            "MUSIC_PROTOCOL_REQUIRED",
        ),
        other => go_error(ctx, other),
    }
}

/// MusicErrorCode: the media reason code, "" for none.
fn music_code(err: &MusicErr) -> Option<String> {
    match err {
        MusicErr::Playback { reason, .. } => Some(reason.code()),
        _ => None,
    }
}

fn is_deadline(err: &MusicErr) -> bool {
    match err {
        MusicErr::Playback { deadline, .. } | MusicErr::Connect { deadline, .. } => *deadline,
        MusicErr::Internal(m) => m.ends_with("context deadline exceeded"),
        _ => false,
    }
}

/// musicFailure: Some(response) when the error is a media failure.
fn music_failure(ctx: &Ctx, err: &MusicErr, operation: &str) -> Option<Res> {
    let code = music_code(err);
    if is_deadline(err) {
        eprintln!(
            "ERROR handler.music operation={operation} request_id={} timeout err={err:?}",
            ctx.request_id
        );
        diagnostic_code(
            504,
            code.as_deref().unwrap_or("MUSIC_NETWORK"),
            "timeout",
            err,
            operation,
        );
        return Some(goresp::write_error(
            StatusCode::GATEWAY_TIMEOUT,
            "YouTube request timed out",
            code.as_deref().unwrap_or("MUSIC_NETWORK"),
            &ctx.request_id,
        ));
    }
    let code = code?;
    eprintln!(
        "ERROR handler.music operation={operation} request_id={} upstream err={err:?}",
        ctx.request_id
    );
    diagnostic_code(502, &code, "upstream", err, operation);
    Some(goresp::write_error(
        StatusCode::BAD_GATEWAY,
        "failed to resolve YouTube track",
        &code,
        &ctx.request_id,
    ))
}

/// pkg.ErrorCtxCode's DiagnosticError with the music extras
/// (`component=music`, `operation`), at Warn (upstream and timeout kinds).
fn diagnostic_code(status: u16, code: &str, kind: &str, err: &MusicErr, operation: &str) {
    if !crate::logx::claim_request_error() {
        return;
    }
    let (rid, method, path, elapsed) = match crate::logx::current() {
        Some(r) => (
            r.request_id.clone(),
            r.method.clone(),
            r.path.clone(),
            r.elapsed_ms(),
        ),
        None => Default::default(),
    };
    crate::logx::Rec::warn("http", "server error")
        .str("event_code", code)
        .str("error_kind", kind)
        .raw("status", status)
        .str("request_id", &rid)
        .str("method", &method)
        .str("path", &path)
        .err("err", &err.text())
        .str("operation", &method)
        .raw("duration_ms", elapsed)
        .str("component", "music")
        .str("operation", operation)
        .ctx()
        .forward();
}

/// pkg.ErrorCtx(ctx, w, 500, msg, err).
fn internal(ctx: &Ctx, message: &str, err: &MusicErr) -> Res {
    eprintln!(
        "ERROR handler.music request_id={} {message} err={err:?}",
        ctx.request_id
    );
    crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &err.text());
    goresp::write_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        message,
        "INTERNAL",
        &ctx.request_id,
    )
}

fn rate_limited(app: &App, user_id: &str, message: impl FnOnce(u64) -> String) -> Option<Res> {
    let limiter = &app.music.play_limiter;
    if limiter.allow(user_id) {
        return None;
    }
    let retry = limiter.cooldown_seconds(user_id);
    let mut res = goresp::error_message(StatusCode::TOO_MANY_REQUESTS, &message(retry));
    res.headers_mut().insert(
        "retry-after",
        HeaderValue::from_str(&retry.to_string()).expect("digits"),
    );
    Some(res)
}

// ---------------------------------------------------------------- access

/// The request values the access checks read (a Ctx is not Sync).
struct Req {
    user_id: String,
    is_bot: bool,
    server_id: String,
}

impl Req {
    fn of(ctx: &Ctx) -> Req {
        let user = ctx.user.as_ref();
        Req {
            user_id: user.map(|u| u.id.clone()).unwrap_or_default(),
            is_bot: user.is_some_and(|u| u.is_bot),
            server_id: ctx.path_value("serverId"),
        }
    }
}

/// requirePerm.
async fn require_perm(
    app: &App,
    req: &Req,
    channel_id: &str,
    required: i64,
) -> Result<(), MusicErr> {
    if req.is_bot {
        return Err(MusicErr::bare(Sentinel::Forbidden));
    }
    let pool = app.music.service.pool();
    let (server_id, kind) = super::service::channel(pool, channel_id).await?;
    if kind != "voice" || server_id != req.server_id {
        return Err(MusicErr::bare(Sentinel::Forbidden));
    }
    let mut conn = pool.acquire().await?;
    let effective = crate::servers::overrides::resolve_channel(&mut conn, &req.user_id, channel_id)
        .await
        .map_err(MusicErr::Internal)?;
    if !perm::has(effective, required) || !perm::has(effective, PERM_VIEW_CHANNEL) {
        return Err(MusicErr::bare(Sentinel::Forbidden));
    }
    // GetUserVoiceChannelID (the voice service through LiveVoice).
    if required != PERM_VIEW_CHANNEL
        && app
            .music
            .service
            .voice()
            .user_voice_channel_id(&req.user_id)
            != channel_id
        && (required != PERM_MANAGE_CHANNELS || !perm::has(effective, PERM_MANAGE_CHANNELS))
    {
        return Err(MusicErr::bare(Sentinel::Forbidden));
    }
    Ok(())
}

/// musicAccessContext: the re-check every later step of the command runs.
fn access_context(app: &App, ctx: &Ctx, channel_id: &str, required: i64) -> Result<Call, MusicErr> {
    let user_id = ctx.user.as_ref().expect("authenticated route").id.clone();
    let server_id = ctx.path_value("serverId");
    let sid = ctx.session_id.clone();
    let voice: Arc<dyn MusicVoice> = app.music.service.voice();
    let bind_voice = required != PERM_MANAGE_CHANNELS && required != PERM_VIEW_CHANNEL;
    let mut bound = None;
    if bind_voice {
        // GetUserVoiceState (the voice service through LiveVoice).
        match voice.user_voice_state(&user_id) {
            Some(s)
                if s.channel_id == channel_id && s.server_id == server_id && s.joined_at != 0 =>
            {
                bound = Some((s.joined_at, s.channel_generation));
            }
            _ => return Err(MusicErr::bare(Sentinel::Forbidden)),
        }
    }
    let pool = app.music.service.pool().clone();
    let channel_id = channel_id.to_string();
    let check = move || -> super::BoxFut<'static, Result<(), MusicErr>> {
        let pool = pool.clone();
        let user_id = user_id.clone();
        let server_id = server_id.clone();
        let sid = sid.clone();
        let channel_id = channel_id.clone();
        let voice = voice.clone();
        Box::pin(async move {
            // ValidateSession.
            if sid.is_empty() {
                return Err(MusicErr::new(
                    Sentinel::Unauthorized,
                    "session upgrade required",
                ));
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let mut conn = pool.acquire().await?;
            let active = crate::auth::repo::active_auth_session(&mut conn, &user_id, &sid, now)
                .await
                .map_err(|e| MusicErr::Internal(format!("{e:?}")))?;
            if active.is_none() {
                return Err(MusicErr::new(
                    Sentinel::Unauthorized,
                    "session revoked or expired",
                ));
            }
            let member = crate::servers::repo::is_member(&mut conn, &server_id, &user_id)
                .await
                .map_err(|e| MusicErr::Internal(format!("{e:?}")))?;
            if !member {
                return Err(MusicErr::bare(Sentinel::Forbidden));
            }
            drop(conn);
            let (sid_server, kind) = super::service::channel(&pool, &channel_id).await?;
            if kind != "voice" || sid_server != server_id {
                return Err(MusicErr::bare(Sentinel::Forbidden));
            }
            let mut conn = pool.acquire().await?;
            // ResolveChannelPermissionsFresh: the check returns the error
            // as it is, so the fence giving up is the bare ErrForbidden.
            let effective = crate::permcache::channel_fresh(&mut conn, &user_id, &channel_id)
                .await
                .map_err(|e| match e {
                    crate::permcache::FreshError::Superseded => MusicErr::bare(Sentinel::Forbidden),
                    crate::permcache::FreshError::Read(text) => MusicErr::Internal(text),
                })?;
            if !perm::has(effective, required) || !perm::has(effective, PERM_VIEW_CHANNEL) {
                return Err(MusicErr::bare(Sentinel::Forbidden));
            }
            if let Some((joined_at, generation)) = bound {
                let ok = voice.user_voice_state(&user_id).is_some_and(|s| {
                    s.channel_id == channel_id
                        && s.server_id == server_id
                        && s.joined_at == joined_at
                        && s.channel_generation == generation
                });
                if !ok {
                    return Err(MusicErr::bare(Sentinel::Forbidden));
                }
            }
            Ok(())
        })
    };
    Ok(Call {
        access: Some(AccessScope::new(Box::new(check))),
        ..Call::default()
    })
}

// ---------------------------------------------------------------- decoding

/// The Go field kinds the music request structs use.
#[derive(Clone, Copy)]
enum F {
    Str,
    OptStr,
    U64,
    OptU64,
    Int,
    StrList,
}

#[derive(Debug, Clone, Default)]
struct Got {
    s: String,
    opt_s: Option<String>,
    u: Option<u64>,
    i: i64,
    list: Option<Vec<String>>,
}

/// json decoding of `value` into a struct with `spec` fields: None for any
/// error Go reports (a syntax error is the caller's).
fn decode_value(value: &Value, spec: &[(&str, F)]) -> Option<Vec<Got>> {
    let mut out = vec![Got::default(); spec.len()];
    let members = match value {
        Value::Null => return Some(out),
        Value::Object(m) => m,
        _ => return None,
    };
    let names: Vec<&str> = spec.iter().map(|(n, _)| *n).collect();
    let mut ok = true;
    for (key, v) in members {
        let Some(i) = gojson::field_index(&names, key) else {
            continue;
        };
        let slot = &mut out[i];
        match (spec[i].1, v) {
            (F::Str, Value::Str(s)) => slot.s = s.clone(),
            (F::Str | F::U64 | F::Int, Value::Null) => {}
            (F::OptStr, Value::Str(s)) => slot.opt_s = Some(s.clone()),
            (F::OptStr, Value::Null) => slot.opt_s = None,
            (F::U64, Value::Num(n)) => match parse_uint(n) {
                Some(u) => slot.u = Some(u),
                None => ok = false,
            },
            (F::OptU64, Value::Num(n)) => match parse_uint(n) {
                Some(u) => slot.u = Some(u),
                None => ok = false,
            },
            (F::OptU64, Value::Null) => slot.u = None,
            (F::Int, Value::Num(n)) => match gojson::go_int(n) {
                Some(x) => slot.i = x,
                None => ok = false,
            },
            (F::StrList, Value::Null) => slot.list = None,
            (F::StrList, Value::Array(items)) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Str(s) => list.push(s.clone()),
                        Value::Null => list.push(String::new()),
                        _ => {
                            ok = false;
                            list.push(String::new());
                        }
                    }
                }
                slot.list = Some(list);
            }
            _ => ok = false,
        }
    }
    ok.then_some(out)
}

/// json.NewDecoder(r.Body).Decode(&req): the first value only.
fn decode_first(body: &[u8], spec: &[(&str, F)]) -> Option<Vec<Got>> {
    let value = gojson::first_value(body).ok()?;
    decode_value(&value, spec)
}

const COMMAND_FIELDS: &[(&str, F)] = &[
    ("session_id", F::Str),
    ("request_id", F::Str),
    ("expected_revision", F::OptU64),
    ("expected_queue_item_id", F::OptStr),
    ("url", F::Str),
    ("queue_item_id", F::Str),
    ("queue_item_ids", F::StrList),
    ("mode", F::Str),
    ("seconds", F::Int),
];

/// guardedCommand: Err(response) when the guarded path answered; Ok(body)
/// (the request body as read) for the legacy handler.
async fn guarded(app: &App, ctx: &mut Ctx, action: &str, permission: i64) -> Result<Vec<u8>, Res> {
    let mut command = Command::default();
    let mut body = Vec::new();
    if ctx.request.method() == axum::http::Method::DELETE {
        let query = ctx.request.uri().query().map(str::to_string);
        command.session_id = query_get(query.as_deref(), "session_id");
        command.request_id = query_get(query.as_deref(), "request_id");
        command.queue_item_id = ctx.path_value("queueItemId");
        let raw = query_all(query.as_deref(), "expected_revision");
        if let Some(first) = raw.first() {
            match parse_uint(&gojson::go_lossy(first)) {
                Some(v) => command.expected_revision = Some(v),
                None => {
                    return Err(goresp::error(
                        &GoError::bare(Sentinel::BadRequest),
                        &ctx.request_id,
                    ));
                }
            }
        }
    } else {
        body = read_body(ctx, (64 << 10) + 1).await;
        if body.len() > 64 << 10 || crate::linger::body_failed(&ctx.request) {
            return Err(goresp::error(
                &GoError::bare(Sentinel::BadRequest),
                &ctx.request_id,
            ));
        }
        if !body.trim_ascii().is_empty() {
            let decoded =
                gojson::parse_document(&body).and_then(|v| decode_value(&v, COMMAND_FIELDS));
            let Some(f) = decoded else {
                return Err(goresp::error(
                    &GoError::bare(Sentinel::BadRequest),
                    &ctx.request_id,
                ));
            };
            command.session_id = f[0].s.clone();
            command.request_id = f[1].s.clone();
            command.expected_revision = f[2].u;
            command.expected_queue_item_id = f[3].opt_s.clone();
            command.url = f[4].s.clone();
            command.queue_item_id = f[5].s.clone();
            command.queue_item_ids = f[6].list.clone();
            command.mode = f[7].s.clone();
            command.seconds = f[8].i;
        }
    }
    let channel_id = ctx.path_value("channelId");
    let metadata = !command.session_id.is_empty()
        || !command.request_id.is_empty()
        || command.expected_revision.is_some()
        || command.expected_queue_item_id.is_some();
    if !metadata {
        if let Err(e) = app.music.service.check_legacy_control(&channel_id).await {
            return Err(control_error(ctx, &e));
        }
        return Ok(body);
    }
    if command.session_id.is_empty()
        || command.request_id.is_empty()
        || command.expected_revision.is_none()
    {
        return Err(control_error(ctx, &MusicErr::ProtocolRequired));
    }
    let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
        return Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        ));
    };
    if let Err(e) = require_perm(app, &Req::of(ctx), &channel_id, permission).await {
        return Err(go_error(ctx, &e));
    }
    if action == "play" {
        crate::linger::set_write_deadline(&ctx.request, PLAY_WRITE_DEADLINE);
        command.url = command.url.trim().to_string();
        if !command.url.starts_with("https://") && !command.url.starts_with("http://") {
            return Err(goresp::error(
                &GoError::bare(Sentinel::BadRequest),
                &ctx.request_id,
            ));
        }
    }
    command.action = action.to_string();
    let call = match access_context(app, ctx, &channel_id, permission) {
        Ok(c) => c,
        Err(e) => return Err(go_error(ctx, &e)),
    };
    let limiter = &app.music.play_limiter;
    let before = move || -> Result<(), MusicErr> {
        if limiter.allow(&user_id) {
            Ok(())
        } else {
            Err(MusicErr::RateLimited)
        }
    };
    let actor = ctx.user.as_ref().map(|u| u.id.clone()).unwrap_or_default();
    let result = app
        .music
        .service
        .apply_command(
            &call,
            &actor,
            &channel_id,
            command,
            (action == "play")
                .then_some(&before as &(dyn Fn() -> Result<(), MusicErr> + Send + Sync)),
        )
        .await;
    Err(match result {
        Ok(raw) => goresp::success(StatusCode::OK, &gojson::compact_html(raw.as_bytes())),
        Err(e) => match music_code(&e) {
            Some(code) => goresp::error_code(
                StatusCode::BAD_GATEWAY,
                "failed to resolve YouTube track",
                &code,
            ),
            None => control_error(ctx, &e),
        },
    })
}

// ---------------------------------------------------------------- handlers

/// GET .../music/search?q=.
pub fn search(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_user();
        };
        if let Some(res) = rate_limited(&app, &user_id, |_| {
            "too many music searches, please wait".into()
        }) {
            return res;
        }
        let channel_id = ctx.path_value("channelId");
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        let raw = query_get(ctx.request.uri().query(), "q");
        let query = raw.trim();
        if query.is_empty() || query.chars().count() > 100 {
            return goresp::error_message(
                StatusCode::BAD_REQUEST,
                "search query must be 1-100 characters",
            );
        }
        crate::linger::set_write_deadline(&ctx.request, SEARCH_WRITE_DEADLINE);
        match metadata::search(&Default::default(), query).await {
            Ok(tracks) => goresp::success(
                StatusCode::OK,
                &format!("{{\"results\":{}}}", tracks_json(&tracks, false)),
            ),
            Err(e) if e.is(Sentinel::BadRequest) => go_error(&ctx, &e),
            Err(e) => match music_failure(&ctx, &e, "search") {
                Some(res) => res,
                None => internal(&ctx, "failed to search YouTube", &e),
            },
        }
    })
}

/// Play's answer to a failed enqueue (handlers/music.go:212-236).
fn play_error(ctx: &Ctx, e: &MusicErr) -> Res {
    if *e == MusicErr::ProtocolRequired {
        return control_error(ctx, e);
    }
    if e.is(Sentinel::Forbidden)
        || e.is(Sentinel::Unauthorized)
        || e.is(Sentinel::Conflict)
        || e.is(Sentinel::NotFound)
    {
        return go_error(ctx, e);
    }
    if let Some(res) = music_failure(ctx, e, "play") {
        return res;
    }
    if e.is(Sentinel::BadRequest) {
        return go_error(ctx, e);
    }
    internal(ctx, "failed to queue track", e)
}

/// POST .../music/play.
pub fn play(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let body = match guarded(&app, &mut ctx, "play", PERM_SPEAK).await {
            Ok(b) => b,
            Err(res) => return res,
        };
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_user();
        };
        if let Some(res) = rate_limited(&app, &user_id, |retry| {
            format!(
                "too many play requests, please wait {}",
                crate::ratelimit::format_retry_message(retry)
            )
        }) {
            return res;
        }
        let channel_id = ctx.path_value("channelId");
        if channel_id.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "channel_id is required");
        }
        let (fields, result) = gojson::decode(&body, &[("url", Kind::Str)]);
        if result.is_err() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let url = fields[0].string().trim().to_string();
        if url.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "url is required");
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return goresp::error_message(
                StatusCode::BAD_REQUEST,
                "url must start with http:// or https://",
            );
        }
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        crate::linger::set_write_deadline(&ctx.request, PLAY_WRITE_DEADLINE);
        let call = match access_context(&app, &ctx, &channel_id, PERM_SPEAK) {
            Ok(c) => c,
            Err(e) => return go_error(&ctx, &e),
        };
        match app
            .music
            .service
            .enqueue(&call, &user_id, &channel_id, &url)
            .await
        {
            Ok((tracks, skipped)) => {
                let mut data = format!("{{\"added_tracks\":{}", tracks_json(&tracks, false));
                if skipped {
                    data.push_str(",\"may_have_skipped_tracks\":true");
                }
                data.push('}');
                goresp::success(StatusCode::OK, &data)
            }
            Err(e) => play_error(&ctx, &e),
        }
    })
}

/// simpleCommand: Skip, Pause, Resume and Stop.
async fn simple(app: &App, ctx: Ctx, required: i64, action: &str) -> Res {
    if ctx.user.is_none() {
        return no_user();
    }
    let channel_id = ctx.path_value("channelId");
    if channel_id.is_empty() {
        return goresp::error_message(StatusCode::BAD_REQUEST, "channel_id is required");
    }
    if let Err(e) = require_perm(app, &Req::of(&ctx), &channel_id, required).await {
        return go_error(&ctx, &e);
    }
    let service = &app.music.service;
    let result = match action {
        "skip" => service.skip(&channel_id).await,
        "pause" => service.set_paused(&channel_id, true).await,
        "resume" => service.set_paused(&channel_id, false).await,
        _ => service.stop(&channel_id).await,
    };
    match result {
        Ok(()) => ok_status(),
        Err(e) => go_error(&ctx, &e),
    }
}

macro_rules! simple_handler {
    ($name:ident, $action:literal, $perm:expr) => {
        pub fn $name(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
            Box::pin(async move {
                if let Err(res) = guarded(&app, &mut ctx, $action, $perm).await {
                    return res;
                }
                simple(&app, ctx, $perm, $action).await
            })
        }
    };
}

simple_handler!(skip, "skip", PERM_SPEAK);
simple_handler!(pause, "pause", PERM_SPEAK);
simple_handler!(resume, "resume", PERM_SPEAK);
simple_handler!(stop, "stop", PERM_MANAGE_CHANNELS);

/// DELETE .../music/queue/{queueItemId}?revision=.
pub fn remove_queue_item(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = guarded(&app, &mut ctx, "remove", PERM_SPEAK).await {
            return res;
        }
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        let item_id = ctx.path_value("queueItemId");
        if channel_id.is_empty() || item_id.is_empty() {
            return goresp::error_message(
                StatusCode::BAD_REQUEST,
                "channel and queue item are required",
            );
        }
        let Some(revision) = parse_uint(&query_get(ctx.request.uri().query(), "revision")) else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "valid revision is required");
        };
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        match app
            .music
            .service
            .remove_queue_item(&channel_id, &item_id, revision)
            .await
        {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// PUT .../music/queue.
pub fn reorder_queue(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let body = match guarded(&app, &mut ctx, "reorder", PERM_SPEAK).await {
            Ok(b) => b,
            Err(res) => return res,
        };
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        let decoded = decode_first(
            &body,
            &[
                ("queue_item_ids", F::StrList),
                ("expected_revision", F::U64),
            ],
        );
        let Some(f) =
            decoded.filter(|f| f[0].list.as_ref().map_or(0, Vec::len) <= MAX_MUTATION_ITEMS)
        else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid queue order");
        };
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        let ids = f[0].list.clone().unwrap_or_default();
        match app
            .music
            .service
            .reorder_queue(&channel_id, &ids, f[1].u.unwrap_or(0))
            .await
        {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// POST .../music/shuffle.
pub fn shuffle_queue(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let body = match guarded(&app, &mut ctx, "shuffle", PERM_SPEAK).await {
            Ok(b) => b,
            Err(res) => return res,
        };
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        let Some(f) = decode_first(&body, &[("expected_revision", F::U64)]) else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid queue revision");
        };
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        match app
            .music
            .service
            .shuffle_queue(&channel_id, f[0].u.unwrap_or(0))
            .await
        {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// PUT .../music/repeat.
pub fn set_repeat_mode(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let body = match guarded(&app, &mut ctx, "repeat", PERM_SPEAK).await {
            Ok(b) => b,
            Err(res) => return res,
        };
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        let Some(f) = decode_first(&body, &[("mode", F::Str)]) else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid repeat mode");
        };
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        match app
            .music
            .service
            .set_repeat_mode(&channel_id, &f[0].s)
            .await
        {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// POST .../music/seek.
pub fn seek(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let body = match guarded(&app, &mut ctx, "seek", PERM_SPEAK).await {
            Ok(b) => b,
            Err(res) => return res,
        };
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        let Some(f) = decode_first(&body, &[("seconds", F::Int)]).filter(|f| f[0].i >= 0) else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid seek position");
        };
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        match app.music.service.seek(&channel_id, f[0].i).await {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// POST .../music/restore.
pub fn restore(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = guarded(&app, &mut ctx, "restore", PERM_SPEAK).await {
            return res;
        }
        if ctx.user.is_none() {
            return no_user();
        }
        let channel_id = ctx.path_value("channelId");
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        let call = match access_context(&app, &ctx, &channel_id, PERM_SPEAK) {
            Ok(c) => c,
            Err(e) => return go_error(&ctx, &e),
        };
        match app.music.service.restore(&call, &channel_id).await {
            Ok(()) => ok_status(),
            Err(e) => go_error(&ctx, &e),
        }
    })
}

/// GET .../music/state: the sanitized state, or null.
pub fn state(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel_id = ctx.path_value("channelId");
        if ctx.user.is_none() {
            return goresp::error(&GoError::bare(Sentinel::Unauthorized), &ctx.request_id);
        }
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_VIEW_CHANNEL).await {
            return go_error(&ctx, &e);
        }
        match app.music.service.public_state(&channel_id).await {
            Ok(Some(s)) => goresp::success(StatusCode::OK, &s.to_json()),
            Ok(None) => goresp::success(StatusCode::OK, "null"),
            Err(e) => internal(&ctx, "failed to read music state", &e),
        }
    })
}

/// POST .../music/control-session.
pub fn adopt_control(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.user.is_none() {
            return goresp::error(&GoError::bare(Sentinel::Unauthorized), &ctx.request_id);
        }
        let channel_id = ctx.path_value("channelId");
        if let Err(e) = require_perm(&app, &Req::of(&ctx), &channel_id, PERM_SPEAK).await {
            return go_error(&ctx, &e);
        }
        match app.music.service.adopt_control(&channel_id).await {
            Ok(head) => goresp::success(StatusCode::OK, &head.to_json()),
            Err(e) => control_error(&ctx, &e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// U12: what Go's Play answers when connectBotToRoom failed
    /// (tools/lk-connect-http-vectors.go runs the real handler). A text
    /// that only reads like a deadline is none, `timed out publishing
    /// track` neither; an access error keeps its own status.
    ///
    /// Not compared: a cancelled join whose request is gone, where Go
    /// writes nothing. Rust's join does not see the client leave
    /// (web::detached), and an answer to a client that left goes nowhere.
    #[tokio::test]
    async fn connect_failures_answer_like_go() {
        let vectors = include_str!("../../tests/lk_connect_http_go_vectors.txt");
        let route = crate::routes_table::ROUTES
            .iter()
            .find(|r| r.pattern.ends_with("/music/play"))
            .expect("the route");
        let mut compared = 0;
        for line in vectors.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let [name, kind, gone, text, status, body] = f[..] else {
                panic!("{line}");
            };
            if kind == "canceled" && gone == "true" {
                assert_eq!((status, body), ("0", ""));
                continue;
            }
            // As connect_created_bot wraps what connect_bot returned.
            let inner = text.strip_prefix("livekit connect failed: ").unwrap();
            let e = match inner {
                "forbidden" => MusicErr::bare(Sentinel::Forbidden),
                "unauthorized" => MusicErr::bare(Sentinel::Unauthorized),
                "not found" => MusicErr::bare(Sentinel::NotFound),
                "livekit instance lookup: not found" => {
                    MusicErr::bare(Sentinel::NotFound).wrap("livekit instance lookup")
                }
                _ => MusicErr::Connect {
                    text: inner.to_string(),
                    deadline: kind == "deadline",
                },
            }
            .wrap("livekit connect failed");
            assert_eq!(e.text(), text);
            let ctx = Ctx {
                request: axum::http::Request::new(axum::body::Body::empty()),
                params: vec!["s".into(), "c".into()],
                request_id: String::new(),
                route,
                user: None,
                session_id: String::new(),
                server_id: "s".into(),
                conn: None,
            };
            let res = play_error(&ctx, &e);
            assert_eq!(res.status().as_str(), status, "{name}");
            let got = axum::body::to_bytes(res.into_body(), 1 << 16)
                .await
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&got).trim(), body, "{name}");
            compared += 1;
        }
        assert_eq!(compared, 14);
    }

    #[test]
    fn command_decoding_like_go() {
        let v = gojson::parse_document(
            br#"{"SESSION_ID":"s","request_id":"r","expected_revision":3,"queue_item_ids":["a",null],"seconds":-2,"x":1}"#,
        )
        .unwrap();
        let f = decode_value(&v, COMMAND_FIELDS).unwrap();
        assert_eq!(f[0].s, "s");
        assert_eq!(f[2].u, Some(3));
        assert_eq!(f[6].list, Some(vec!["a".to_string(), String::new()]));
        assert_eq!(f[8].i, -2);
        for bad in [
            r#"{"expected_revision":-1}"#,
            r#"{"expected_revision":1.0}"#,
            r#"{"expected_revision":"1"}"#,
            r#"{"session_id":5}"#,
            r#"{"queue_item_ids":[1]}"#,
            r#"[]"#,
        ] {
            let v = gojson::parse_document(bad.as_bytes()).unwrap();
            assert!(decode_value(&v, COMMAND_FIELDS).is_none(), "{bad}");
        }
        let v = gojson::parse_document(b"null").unwrap();
        assert!(decode_value(&v, COMMAND_FIELDS).is_some());
    }
}
