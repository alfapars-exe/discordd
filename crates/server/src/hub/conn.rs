//! handler.go (WS.HandleConnection), bot_gateway.go (WS.HandleBotConnection)
//! and client.go's pumps.
//!
//! Go authenticates before gorilla looks at a single WebSocket header, so the
//! checks run in that order here: the ticket (or the opted-in legacy token),
//! the session, the user row, and only then gorilla's handshake checks
//! (connection/upgrade tokens, method, version, origin, key), with gorilla's
//! status texts. Only a request that passed all of them reaches axum's
//! upgrade, which then cannot refuse it.

use super::inbound::{self, After, RateLimiter};
use super::{Client, Frame, HUB, Kick, UserInfo, add_client, remove_client};
use crate::admin::applog::Level;
use crate::auth::handlers::query_get;
use crate::db::Conn;
use crate::goresp::{self, Obj, Sentinel, json_string};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode};
use base64::Engine;
use sqlx::{PgConnection, PgPool};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::time::Instant;

/// client.go writeWait.
const WRITE_WAIT: Duration = Duration::from_secs(10);
/// How long a dropped connection may still take what is queued for it.
const DROP_FLUSH: Duration = Duration::from_millis(50);
/// gorilla conn.go writeWait: the deadline of the control frames gorilla
/// writes from inside a read (the close echo, 1002 and 1009).
const CONTROL_WAIT: Duration = Duration::from_secs(1);
/// client.go pongWait.
const PONG_WAIT: Duration = Duration::from_secs(90);
/// client.go pingPeriod.
const PING_PERIOD: Duration = Duration::from_secs(30);
/// client.go maxMessageSize.
const MAX_MESSAGE: usize = 32768;
/// models.BotTokenPrefix.
const BOT_TOKEN_PREFIX: &str = "hb_";

/// ws.AllowedOrigins: bootstrap.go initCORS's list, as written (CheckOrigin
/// compares it exactly).
static ALLOWED_ORIGINS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let env = |k: &str| std::env::var(k).ok();
    let mut list: Vec<String> = vec![
        "capacitor://localhost".into(),
        "ionic://localhost".into(),
        "app://hichat".into(),
    ];
    if !env("HICHAT_MOBILE_ORIGINS").is_some_and(|v| v.eq_ignore_ascii_case("off")) {
        list.push("http://localhost".into());
        list.push("https://localhost".into());
    }
    let hichat_env = env("HICHAT_ENV").unwrap_or_default().to_lowercase();
    if hichat_env == "development" || hichat_env == "dev" {
        list.push("http://localhost:3030".into());
        list.push("http://localhost:1420".into());
    }
    if env("SPACE_ID").is_some_and(|v| !v.is_empty())
        || env("SDK_SPACE").is_some_and(|v| !v.is_empty())
    {
        list.push("https://huggingface.co".into());
    }
    if let Some(extra) = env("CORS_ORIGINS") {
        list.extend(
            extra
                .split(',')
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .map(str::to_string),
        );
    }
    list
});

fn http_error(status: StatusCode, text: &str) -> Response<Body> {
    goresp::http_error(status, text)
}

/// Hub.logEvent for a warn or error event: logx.EmitAppEvent through the
/// `ws.hub` logger (the info events go straight to the app log).
fn log_event(
    level: Level,
    category: &str,
    user: Option<&str>,
    message: &str,
    meta: &[(&str, &str)],
) {
    crate::logx::app_event("ws.hub", level, category, user, message, meta);
}

// ---------------------------------------------------------------- gorilla's checks

/// tokenListContainsValue: a comma-separated token in any of the values,
/// compared ASCII-case-insensitively.
fn token_list_contains(headers: &HeaderMap, name: &str, value: &str) -> bool {
    headers.get_all(name).iter().any(|v| {
        String::from_utf8_lossy(v.as_bytes())
            .split(',')
            .any(|t| t.trim_matches([' ', '\t']).eq_ignore_ascii_case(value))
    })
}

/// The upgrader's CheckOrigin (handler.go).
fn check_origin(headers: &HeaderMap) -> bool {
    let origin = headers
        .get("origin")
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    if origin.is_empty() || origin == "null" || origin == "file://" {
        return true;
    }
    let host = headers
        .get("host")
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    if let Some(h) = url_host(&origin)
        && h == host
    {
        return true;
    }
    if ALLOWED_ORIGINS.contains(&origin) {
        return true;
    }
    crate::logx::warn(
        "ws.handler",
        "rejected connection: origin not allowed",
        &[("origin", &format!("{origin:?}"))],
    );
    false
}

/// url.Parse(s).Host for the absolute forms an Origin has.
fn url_host(s: &str) -> Option<String> {
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let colon = s.find(':')?;
    let scheme = &s[..colon];
    if scheme.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Some(String::new());
    }
    let rest = s[colon + 1..].split(['?', '#']).next().unwrap_or("");
    let Some(authority) = rest.strip_prefix("//") else {
        return Some(String::new());
    };
    let authority = authority.split('/').next().unwrap_or("");
    Some(match authority.rsplit_once('@') {
        Some((_, h)) => h.to_string(),
        None => authority.to_string(),
    })
}

/// Upgrader.Upgrade's refusals, in its order; None when it would upgrade.
pub(crate) fn handshake_refusal(parts: &Parts) -> Option<Response<Body>> {
    handshake_error(parts).map(|(res, _)| res)
}

/// handshake_refusal with gorilla's error text.
fn handshake_error(parts: &Parts) -> Option<(Response<Body>, &'static str)> {
    let h = &parts.headers;
    let refuse = |status: StatusCode| {
        let mut res = http_error(status, status.canonical_reason().unwrap_or(""));
        res.headers_mut()
            .insert("sec-websocket-version", HeaderValue::from_static("13"));
        res
    };
    if !token_list_contains(h, "connection", "upgrade") {
        return Some((
            refuse(StatusCode::BAD_REQUEST),
            concat!(
                "websocket: the client is not using the websocket protocol: ",
                "'upgrade' token not found in 'Connection' header"
            ),
        ));
    }
    if !token_list_contains(h, "upgrade", "websocket") {
        let mut res = refuse(StatusCode::UPGRADE_REQUIRED);
        res.headers_mut()
            .insert("upgrade", HeaderValue::from_static("websocket"));
        return Some((
            res,
            concat!(
                "websocket: the client is not using the websocket protocol: ",
                "'websocket' token not found in 'Upgrade' header"
            ),
        ));
    }
    if parts.method != Method::GET {
        return Some((
            refuse(StatusCode::METHOD_NOT_ALLOWED),
            concat!(
                "websocket: the client is not using the websocket protocol: ",
                "request method is not GET"
            ),
        ));
    }
    if !token_list_contains(h, "sec-websocket-version", "13") {
        return Some((
            refuse(StatusCode::BAD_REQUEST),
            "websocket: unsupported version: 13 not found in 'Sec-Websocket-Version' header",
        ));
    }
    if !check_origin(h) {
        return Some((
            refuse(StatusCode::FORBIDDEN),
            "websocket: request origin not allowed by Upgrader.CheckOrigin",
        ));
    }
    let key = h
        .get("sec-websocket-key")
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    let valid = base64::engine::general_purpose::STANDARD
        .decode(key)
        .is_ok_and(|d| d.len() == 16);
    if !valid {
        return Some((
            refuse(StatusCode::BAD_REQUEST),
            "websocket: not a websocket handshake: 'Sec-WebSocket-Key' header must be Base64 encoded value of 16-byte in length",
        ));
    }
    None
}

/// Gorilla's checks, then the upgrade.
async fn upgrade<F, Fut>(mut parts: Parts, run: F) -> Response<Body>
where
    F: FnOnce(WebSocket) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    if let Some(res) = handshake_refusal(&parts) {
        return res;
    }
    match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(ws) => ws.max_message_size(MAX_MESSAGE).on_upgrade(run),
        // The request was hijacked or not over HTTP/1.1 upgrade-capable
        // transport: gorilla's hijack failure.
        Err(_) => http_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
    }
}

// ---------------------------------------------------------------- /ws

/// WS.HandleConnection.
pub fn handle_connection(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (parts, _body) = ctx.request.into_parts();
        let query = parts.uri.query().map(str::to_string);
        // r.RemoteAddr, for the refusal events.
        let ctx_remote = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0.to_string())
            .unwrap_or_default();

        // resolveConnectionAuth: the one-shot ticket, else the legacy token.
        let ticket = query_get(query.as_deref(), "ticket");
        let (user_id, token_version, session_id) = if !ticket.is_empty() {
            match app.auth.ws_tickets.consume(&ticket) {
                Some(t) => (t.user_id, t.token_version, t.session_id),
                None => {
                    log_event(
                        Level::Warn,
                        "auth",
                        None,
                        "WS connect: invalid ticket",
                        &[("error", "invalid or expired ws ticket")],
                    );
                    return http_error(StatusCode::UNAUTHORIZED, "invalid ticket");
                }
            }
        } else {
            let legacy = std::env::var("HICHAT_ALLOW_LEGACY_WS_TOKEN").is_ok_and(|v| v == "1");
            let token = query_get(query.as_deref(), "token");
            if !token.is_empty() && !legacy {
                let agent = parts
                    .headers
                    .get("user-agent")
                    .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                    .unwrap_or_default();
                log_event(
                    Level::Warn,
                    "auth",
                    None,
                    "WS connect blocked: legacy ?token= path rejected (set HICHAT_ALLOW_LEGACY_WS_TOKEN=1 during rollout)",
                    &[("remote_addr", &ctx_remote), ("user_agent", &agent)],
                );
                return http_error(
                    StatusCode::UNAUTHORIZED,
                    "legacy token path disabled — use /api/auth/ws-ticket",
                );
            }
            if token.is_empty() {
                return http_error(StatusCode::UNAUTHORIZED, "missing ticket");
            }
            let Some(claims) = app.auth.parse_access_token(&token) else {
                // Go's error is the JWT library's; it is not reproduced.
                log_event(
                    Level::Warn,
                    "auth",
                    None,
                    "WS connect: invalid token",
                    &[("error", "invalid token")],
                );
                return http_error(StatusCode::UNAUTHORIZED, "invalid token");
            };
            if !claims.scope.is_empty() {
                log_event(
                    Level::Warn,
                    "auth",
                    Some(&claims.user_id),
                    "WS connect blocked: scoped token presented",
                    &[("scope", &claims.scope), ("remote_addr", &ctx_remote)],
                );
                return http_error(
                    StatusCode::UNAUTHORIZED,
                    "token scope not valid for websocket",
                );
            }
            (claims.user_id, claims.token_version, claims.session_id)
        };

        // Both reads on one connection: see `db::held_or_acquire`.
        let Ok(mut conn) = app.auth.validate_session_conn(&user_id, &session_id).await else {
            return http_error(StatusCode::UNAUTHORIZED, "session revoked or expired");
        };

        // checkUserInfoGates (the server-ban checker is nil in Go's wiring).
        let user = crate::auth::repo::user_by_id(&mut conn, &user_id).await;
        drop(conn);
        let user = match user {
            Ok(Some(user)) => user,
            other => {
                let err = match other {
                    Err(e) => crate::redact::redact_secrets(&e.to_string()),
                    _ => "user not found".to_string(),
                };
                crate::logx::error(
                    "ws.handler",
                    "user info fetch failed",
                    &[("user_id", &user_id), ("err", &err)],
                );
                log_event(
                    Level::Error,
                    "ws",
                    Some(&user_id),
                    "WS connect: user lookup failed",
                    &[("error", &err)],
                );
                return http_error(StatusCode::UNAUTHORIZED, "user not found");
            }
        };
        if token_version < user.token_version {
            log_event(
                Level::Warn,
                "auth",
                Some(&user_id),
                "WS connect blocked: token revoked",
                &[],
            );
            return http_error(StatusCode::UNAUTHORIZED, "token revoked");
        }
        if user.is_platform_banned {
            log_event(
                Level::Warn,
                "auth",
                Some(&user_id),
                "WS connect blocked: account suspended",
                &[],
            );
            return http_error(StatusCode::FORBIDDEN, "account suspended");
        }
        if user.is_bot {
            log_event(
                Level::Warn,
                "auth",
                Some(&user_id),
                "WS connect blocked: bot on human gateway",
                &[],
            );
            return http_error(StatusCode::FORBIDDEN, "bots must use the bot gateway");
        }

        if let Some((res, err)) = handshake_error(&parts) {
            crate::logx::error(
                "ws.handler",
                "websocket upgrade failed",
                &[("user_id", &user_id), ("err", err)],
            );
            return res;
        }
        let pool = app.auth.pool.clone();
        upgrade(parts, move |socket| async move {
            run_human(app, pool, socket, user, session_id).await;
        })
        .await
    })
}

/// One of the reads behind `ready`, on the connection the read before it
/// left in `held`: a checkout costs a round trip (`db::held_or_acquire`). A
/// read that failed leaves none, so that the next one takes another, as each
/// of Go's does.
async fn on_held<T>(
    pool: &PgPool,
    held: &mut Option<Conn>,
    read: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>,
) -> Result<T, sqlx::Error> {
    let mut conn = crate::db::held_or_acquire(pool, held.take()).await?;
    let done = read(&mut conn).await?;
    *held = Some(conn);
    Ok(done)
}

/// json.Marshal(ReadyServerItem) for each of GetUserServers' rows, or None
/// when the lookup fails (ready then carries `"servers":null`).
async fn ready_servers(
    pool: &PgPool,
    held: &mut Option<Conn>,
    user: &str,
) -> Option<Vec<(String, String)>> {
    let rows: Vec<(String, String, Option<String>)> = on_held(pool, held, async |conn| {
        sqlx::query_as(
            "SELECT s.id, s.name, s.icon_url FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
             WHERE sm.user_id = $1 ORDER BY sm.position ASC, sm.joined_at ASC",
        )
        .bind(user)
        .fetch_all(conn)
        .await
    })
    .await
    .ok()?;
    Some(
        rows.into_iter()
            .map(|(id, name, icon)| {
                let json = Obj::new()
                    .str("id", &id)
                    .str("name", &name)
                    .opt_str("icon_url", icon.as_deref())
                    .finish();
                (id, json)
            })
            .collect(),
    )
}

/// GetMutedServerIDs / GetMutedChannelIDs: `[]` when none or on failure
/// (logged as `failure`).
async fn muted(
    pool: &PgPool,
    held: &mut Option<Conn>,
    sql: &'static str,
    user: &str,
    failure: &str,
) -> String {
    let read = on_held(pool, held, async |conn| {
        sqlx::query_scalar(sql).bind(user).fetch_all(conn).await
    });
    let ids: Vec<String> = match read.await {
        Ok(ids) => ids,
        Err(e) => {
            crate::logx::Rec::error("ws.handler", failure)
                .str("user_id", user)
                .err("err", &crate::logx::db_err_text(&e))
                .log();
            Vec::new()
        }
    };
    format!(
        "[{}]",
        ids.iter()
            .map(|s| json_string(s))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn json_list(ids: &[String]) -> String {
    format!(
        "[{}]",
        ids.iter()
            .map(|s| json_string(s))
            .collect::<Vec<_>>()
            .join(",")
    )
}

async fn run_human(
    app: Arc<App>,
    pool: PgPool,
    socket: WebSocket,
    user: crate::auth::user::User,
    session_id: String,
) {
    let pref_status = if user.pref_status.is_empty() {
        "online".to_string()
    } else {
        user.pref_status.clone()
    };
    let (client, rx) = Client::new(user.id.clone(), session_id.clone(), false);
    let mut held = None;
    let servers = ready_servers(&pool, &mut held, &user.id).await;
    let server_ids: Vec<String> = servers.iter().flatten().map(|(id, _)| id.clone()).collect();
    let muted_servers = muted(
        &pool,
        &mut held,
        "SELECT server_id FROM server_mutes WHERE user_id = $1 AND (muted_until IS NULL OR muted_until > CURRENT_TIMESTAMP)",
        &user.id,
        "mute check failed",
    )
    .await;
    let muted_channels = muted(
        &pool,
        &mut held,
        "SELECT channel_id FROM channel_mutes WHERE user_id = $1 AND (muted_until IS NULL OR muted_until > CURRENT_TIMESTAMP)",
        &user.id,
        "channel mute check failed",
    )
    .await;
    // The rest may wait for a client or another user's work: not with a
    // connection in hand.
    drop(held);
    let profile = UserInfo {
        username: user.username.clone(),
        display_name: user.display_name.clone().unwrap_or_default(),
        avatar_url: user.avatar_url.clone().unwrap_or_default(),
    };
    let sync_servers = server_ids.clone();
    if !add_client(&client, server_ids, &user.pref_status, Some(profile)) {
        return;
    }
    // The authorization/registration race: a revoke that ran before the
    // connection became visible to the hub.
    if app
        .auth
        .validate_session(&user.id, &session_id)
        .await
        .is_err()
    {
        remove_client(&client);
        return;
    }
    let servers_json = match &servers {
        Some(list) => format!(
            "[{}]",
            list.iter()
                .map(|(_, j)| j.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ),
        None => "null".to_string(),
    };
    let ready = Obj::new()
        .bool(
            "durable_channel_sends",
            HUB.durable_channel_sends.load(Ordering::Relaxed),
        )
        .raw(
            "online_user_ids",
            &json_list(&super::publish::visible_online_user_ids()),
        )
        .raw("servers", &servers_json)
        .raw("muted_server_ids", &muted_servers)
        .raw("muted_channel_ids", &muted_channels)
        .str("pref_status", &pref_status)
        .str("voice_epoch", &HUB.voice_epoch)
        .str("game_activity_epoch", &HUB.game_activity_epoch)
        .finish();
    client.send_event(
        Frame {
            op: "ready",
            data: &ready,
            ..Frame::default()
        }
        .to_json(),
    );
    // RequestGameActivitySnapshot, after ready, in the user's callbacks.
    HUB.serial
        .submit(&user.id, crate::game::hub_snapshot(user.id.clone()));
    // sendVoiceStatesSync: the filtered snapshot at its revision.
    let sync = crate::voice::handlers::states_sync(&user.id, &sync_servers).await;
    client.send_event(
        Frame {
            op: "voice_states_sync",
            data: &sync,
            ..Frame::default()
        }
        .to_json(),
    );
    pump(
        socket,
        &client,
        rx,
        Validator::Session {
            app,
            user: user.id.clone(),
            session: session_id,
        },
    )
    .await;
    remove_client(&client);
}

// ---------------------------------------------------------------- bot gateway

/// BotService.ValidateBotToken: the live token's bot, stamping last_used_at.
async fn validate_bot_token(pool: &PgPool, token: &str) -> Result<Option<String>, sqlx::Error> {
    if !token.starts_with(BOT_TOKEN_PREFIX) {
        return Ok(None);
    }
    use sha2::Digest;
    let hash: String = sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let bot: Option<String> = sqlx::query_scalar(
        "SELECT t.bot_user_id FROM bot_tokens t JOIN users b ON b.id=t.bot_user_id \
         WHERE t.token_hash=$1 AND t.revoked_at IS NULL AND b.is_bot=1 AND b.deleted_at IS NULL AND b.is_platform_banned=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=b.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await?;
    if bot.is_some() {
        let _ = sqlx::query(
            "UPDATE bot_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE token_hash = $1",
        )
        .bind(&hash)
        .execute(pool)
        .await;
    }
    Ok(bot)
}

/// WS.HandleBotConnection.
pub fn handle_bot_connection(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (parts, _body) = ctx.request.into_parts();
        let header = parts
            .headers
            .get("authorization")
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .unwrap_or_default();
        let token = header
            .strip_prefix("Bearer ")
            .unwrap_or(&header)
            .to_string();
        if !token.starts_with(BOT_TOKEN_PREFIX) {
            return http_error(StatusCode::UNAUTHORIZED, "bot token required");
        }
        let pool = app.auth.pool.clone();
        let Ok(Some(bot_id)) = validate_bot_token(&pool, &token).await else {
            return http_error(StatusCode::UNAUTHORIZED, "invalid bot token");
        };
        let bot = match pool.acquire().await {
            Ok(mut conn) => crate::auth::repo::user_by_id(&mut conn, &bot_id).await,
            Err(e) => Err(e),
        };
        match bot {
            Ok(Some(u)) if u.is_bot && !u.is_platform_banned => {}
            _ => return http_error(StatusCode::UNAUTHORIZED, "bot unavailable"),
        }
        let server_ids: Vec<String> = ready_servers(&pool, &mut None, &bot_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        upgrade(parts, move |socket| async move {
            let (client, rx) = Client::new(bot_id.clone(), String::new(), true);
            if !add_client(&client, server_ids, "online", None) {
                return;
            }
            let validator = Validator::Bot {
                pool,
                token,
                bot: bot_id,
            };
            let mut socket = socket;
            if let Err(revoked) = validator.check().await {
                if revoked {
                    let _ = close(&mut socket, 4001, "credential_revoked").await;
                }
                remove_client(&client);
                return;
            }
            pump(socket, &client, rx, validator).await;
            remove_client(&client);
        })
        .await
    })
}

// ---------------------------------------------------------------- pumps

/// client.validateSession, run on every keepalive tick.
enum Validator {
    Session {
        app: Arc<App>,
        user: String,
        session: String,
    },
    Bot {
        pool: PgPool,
        token: String,
        bot: String,
    },
}

impl Validator {
    /// Err(true) is pkg.ErrUnauthorized (close 4001); Err(false) any other
    /// failure (the connection just ends).
    async fn check(&self) -> Result<(), bool> {
        let run = async {
            match self {
                Validator::Session { app, user, session } => {
                    match app.auth.validate_session(user, session).await {
                        Ok(()) => Ok(()),
                        Err(crate::auth::AuthError::Go(e))
                            if e.sentinel == Sentinel::Unauthorized =>
                        {
                            Err(true)
                        }
                        Err(_) => Err(false),
                    }
                }
                Validator::Bot { pool, token, bot } => {
                    match validate_bot_token(pool, token).await {
                        Ok(Some(id)) if id == *bot => Ok(()),
                        _ => Err(true),
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap_or(Err(false))
    }
}

async fn close(socket: &mut WebSocket, code: u16, reason: &str) -> bool {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    matches!(
        tokio::time::timeout(WRITE_WAIT, socket.send(frame)).await,
        Ok(Ok(()))
    )
}

/// A Close frame gorilla writes by itself while reading (WriteControl with
/// its own one-second deadline). `None` is the empty frame
/// FormatCloseMessage gives for "no status received".
async fn control_close(socket: &mut WebSocket, frame: Option<(u16, &str)>) {
    let frame = Message::Close(frame.map(|(code, reason)| CloseFrame {
        code,
        reason: reason.into(),
    }));
    let _ = tokio::time::timeout(CONTROL_WAIT, socket.send(frame)).await;
}

/// Runs `step` unless the hub retires the connection first (None).
/// removeClient closes the socket, which ends a write blocked on a slow
/// peer at once; here the step is abandoned and the caller returns, so the
/// socket closes and the connection leaves the hub without waiting for the
/// write deadline.
///
/// Only for the awaits inside `pump`'s arms: `Client::kick` wakes one
/// waiter, so this must never wait at the same time as `Client::kicked`.
async fn unless_dropped<T>(client: &Client, step: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        // The step first: one that ends at once is not lost to the drop.
        biased;
        v = step => Some(v),
        () = client.dropped() => None,
    }
}

/// What gorilla does about a read that tungstenite failed.
#[derive(Debug, PartialEq, Eq)]
enum ReadFailure {
    /// handleProtocolError: Close 1002 with this text, then the read fails.
    Protocol(String),
    /// A close payload of one byte: gorilla takes it as a Close without a
    /// status, and its close handler echoes an empty Close frame.
    EmptyClose,
    /// SetReadLimit: Close 1009 with no text.
    TooBig,
    /// EOF inside the stream: close 1006 "unexpected EOF", only logged.
    Eof,
    /// Nothing is written (a network error; and invalid UTF-8, where
    /// tungstenite cannot tell a text message, which gorilla does not
    /// check, from a close reason; see parity-notes/hub.md).
    Silent,
}

/// Maps the error of `WebSocket::recv` to gorilla's answer, by its text:
/// tungstenite is not a direct dependency, so its error type cannot be
/// named here. The texts are tungstenite 0.29's (error.rs); gorilla's are
/// advanceFrame's (conn.go).
fn read_failure(text: &str) -> ReadFailure {
    if text.contains("Message too long") {
        return ReadFailure::TooBig;
    }
    let Some(protocol) = text.strip_prefix("WebSocket protocol error: ") else {
        return ReadFailure::Silent;
    };
    let opcode = |n: &str| ReadFailure::Protocol(format!("bad opcode {n}"));
    let fixed = |s: &str| ReadFailure::Protocol(s.to_string());
    if protocol == "Connection reset without closing handshake" {
        ReadFailure::Eof
    } else if protocol == "Invalid close sequence" {
        ReadFailure::EmptyClose
    } else if protocol == "Received an unmasked frame from client" {
        fixed("bad MASK")
    } else if let Some(n) = protocol
        // A reserved opcode fails on the frame header, as in gorilla; the
        // two "Unknown" texts are what the later checks would say.
        .strip_prefix("Encountered invalid opcode: ")
        .or_else(|| protocol.strip_prefix("Unknown control frame type: "))
        .or_else(|| protocol.strip_prefix("Unknown data frame type: "))
    {
        opcode(n)
    } else if protocol.starts_with("Control frame too big") {
        fixed("len > 125 for control")
    } else if protocol == "Fragmented control frame" {
        fixed("FIN not set on control")
    } else if protocol == "Continue frame but nothing to continue" {
        fixed("continuation after FIN")
    } else if let Some(kind) = protocol.strip_prefix("While waiting for more fragments received: ")
    {
        // A reserved data opcode in the middle of a fragmented message is
        // still gorilla's "bad opcode".
        match kind.strip_prefix("RESERVED_DATA_") {
            Some(n) => opcode(n),
            None => fixed("data before FIN"),
        }
    } else if protocol == "Reserved bits are non-zero" {
        // tungstenite does not say which bit. RSV1 is the one a client
        // sets in practice (a compressed frame nobody negotiated).
        fixed("RSV1 set")
    } else {
        ReadFailure::Silent
    }
}

async fn write(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(WRITE_WAIT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

/// ReadPump's IsUnexpectedCloseError(err, GoingAway, NormalClosure) →
/// logUnexpectedClose: an event for the warn codes (1006, 1011, 1012), an
/// Info line for the others. (Go also gives those an info row in app_logs,
/// which is not copied here.)
fn unexpected_close(client: &Client, code: u16, text: &str) {
    if matches!(code, 1000 | 1001) {
        return;
    }
    // CloseError.Error.
    let name = match code {
        1002 => " (protocol error)",
        1003 => " (unsupported data)",
        1005 => " (no status)",
        1006 => " (abnormal closure)",
        1007 => " (invalid payload data)",
        1008 => " (policy violation)",
        1009 => " (message too big)",
        1010 => " (mandatory extension missing)",
        1011 => " (internal server error)",
        1015 => " (TLS handshake error)",
        _ => "",
    };
    let mut err = format!("websocket: close {code}{name}");
    if !text.is_empty() {
        err.push_str(": ");
        err.push_str(text);
    }
    let err = crate::redact::redact_secrets(&err);
    if !matches!(code, 1006 | 1011 | 1012) {
        crate::logx::Rec::info("ws.dispatch", "unexpected websocket close")
            .str("user_id", &client.user_id)
            .err("err", &err)
            .log();
        return;
    }
    crate::logx::app_event(
        "ws.hub",
        Level::Warn,
        "ws",
        Some(&client.user_id),
        "WebSocket unexpected close",
        &[("error", &err)],
    );
}

/// ReadPump and WritePump in one task: hub frames out, client events in,
/// a protocol ping (after the session check) every 30 seconds, and a read
/// deadline of 90 seconds that pongs and heartbeats move.
async fn pump(
    mut socket: WebSocket,
    client: &Arc<Client>,
    mut rx: tokio::sync::mpsc::Receiver<Arc<str>>,
    validator: Validator,
) {
    let mut deadline = Instant::now() + PONG_WAIT;
    let mut ping = tokio::time::interval_at(Instant::now() + PING_PERIOD, PING_PERIOD);
    let mut limiter = RateLimiter::default();
    loop {
        tokio::select! {
            kick = client.kicked() => {
                if let Kick::Close(code, reason) = kick {
                    let _ = close(&mut socket, code, reason).await;
                    return;
                }
                // What was queued before the drop, if the socket takes it
                // at once: WritePump flushes on `done` while the hub closes
                // the socket.
                let flush = async {
                    while let Ok(text) = rx.try_recv() {
                        if !write(&mut socket, Message::Text(text.as_ref().into())).await {
                            break;
                        }
                    }
                };
                let _ = tokio::time::timeout(DROP_FLUSH, flush).await;
                return;
            }
            out = rx.recv() => {
                let Some(text) = out else { return };
                let sent = write(&mut socket, Message::Text(text.as_ref().into()));
                if unless_dropped(client, sent).await != Some(true) {
                    return;
                }
            }
            _ = ping.tick() => {
                match unless_dropped(client, validator.check()).await {
                    Some(Ok(())) => {}
                    Some(Err(revoked)) => {
                        if revoked {
                            let closing = close(&mut socket, 4001, "session_revoked");
                            let _ = unless_dropped(client, closing).await;
                        }
                        return;
                    }
                    None => return,
                }
                let sent = write(&mut socket, Message::Ping(Default::default()));
                if unless_dropped(client, sent).await != Some(true) {
                    return;
                }
            }
            _ = tokio::time::sleep_until(deadline) => return,
            msg = socket.recv() => {
                let raw = match msg {
                    Some(Ok(Message::Text(t))) => t.as_bytes().to_vec(),
                    Some(Ok(Message::Binary(b))) => b.to_vec(),
                    Some(Ok(Message::Pong(_))) => {
                        deadline = Instant::now() + PONG_WAIT;
                        continue;
                    }
                    Some(Ok(Message::Ping(_))) => continue,
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame
                            .map(|f| (f.code, f.reason.to_string()))
                            .unwrap_or((1005, String::new()));
                        unexpected_close(client, code, &reason);
                        // gorilla's close handler echoes the Close frame
                        // before the read returns. tungstenite has the
                        // echo queued; the next read writes it and ends
                        // the stream.
                        let echo = tokio::time::timeout(CONTROL_WAIT, socket.recv());
                        let _ = unless_dropped(client, echo).await;
                        return;
                    }
                    None => {
                        unexpected_close(client, 1006, "unexpected EOF");
                        return;
                    }
                    Some(Err(e)) => {
                        // The stream has ended for tungstenite, but it
                        // still writes: gorilla's Close goes out first.
                        let answer = match read_failure(&e.to_string()) {
                            ReadFailure::Protocol(text) => Some(Some((1002, text))),
                            ReadFailure::TooBig => Some(Some((1009, String::new()))),
                            ReadFailure::EmptyClose => {
                                unexpected_close(client, 1005, "");
                                Some(None)
                            }
                            ReadFailure::Eof => {
                                unexpected_close(client, 1006, "unexpected EOF");
                                None
                            }
                            ReadFailure::Silent => None,
                        };
                        if let Some(frame) = answer {
                            let frame = frame.as_ref().map(|(code, text)| (*code, text.as_str()));
                            let _ = unless_dropped(client, control_close(&mut socket, frame)).await;
                        }
                        return;
                    }
                };
                if let After::RefreshDeadline = inbound::handle(client, &mut limiter, &raw) {
                    deadline = Instant::now() + PONG_WAIT;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(headers: &[(&str, &str)]) -> Parts {
        let mut b = axum::http::Request::builder().method("GET").uri("/ws");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(()).unwrap().into_parts().0
    }

    const OK: [(&str, &str); 5] = [
        ("host", "example.test:9"),
        ("connection", "keep-alive, Upgrade"),
        ("upgrade", "WebSocket"),
        ("sec-websocket-version", "13"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ];

    #[test]
    fn gorilla_handshake_order() {
        assert!(handshake_refusal(&parts(&OK)).is_none());
        let status = |h: &[(&str, &str)]| handshake_refusal(&parts(h)).map(|r| r.status());
        assert_eq!(status(&OK[2..]), Some(StatusCode::BAD_REQUEST));
        let mut no_upgrade = OK.to_vec();
        no_upgrade.remove(2);
        assert_eq!(status(&no_upgrade), Some(StatusCode::UPGRADE_REQUIRED));
        let mut bad_key = OK.to_vec();
        bad_key[4].1 = "short";
        assert_eq!(status(&bad_key), Some(StatusCode::BAD_REQUEST));
        let mut foreign = OK.to_vec();
        foreign.push(("origin", "https://evil.test"));
        assert_eq!(status(&foreign), Some(StatusCode::FORBIDDEN));
        let mut same = OK.to_vec();
        same.push(("origin", "http://example.test:9"));
        assert_eq!(status(&same), None);
        let mut electron = OK.to_vec();
        electron.push(("origin", "null"));
        assert_eq!(status(&electron), None);
        let mut listed = OK.to_vec();
        listed.push(("origin", "capacitor://localhost"));
        assert_eq!(status(&listed), None);
    }

    #[test]
    fn read_failures_get_gorillas_answer() {
        let protocol = |tungstenite: &str, gorilla: &str| {
            assert_eq!(
                read_failure(&format!("WebSocket protocol error: {tungstenite}")),
                ReadFailure::Protocol(gorilla.to_string()),
                "{tungstenite}"
            );
        };
        protocol("Received an unmasked frame from client", "bad MASK");
        protocol("Encountered invalid opcode: 11", "bad opcode 11");
        protocol("Encountered invalid opcode: 3", "bad opcode 3");
        protocol("Unknown control frame type: 11", "bad opcode 11");
        protocol("Unknown data frame type: 3", "bad opcode 3");
        protocol(
            "Control frame too big (payload must be 125 bytes or less)",
            "len > 125 for control",
        );
        protocol("Fragmented control frame", "FIN not set on control");
        protocol(
            "Continue frame but nothing to continue",
            "continuation after FIN",
        );
        protocol(
            "While waiting for more fragments received: TEXT",
            "data before FIN",
        );
        protocol(
            "While waiting for more fragments received: BINARY",
            "data before FIN",
        );
        protocol(
            "While waiting for more fragments received: RESERVED_DATA_5",
            "bad opcode 5",
        );
        protocol("Reserved bits are non-zero", "RSV1 set");
        assert_eq!(
            read_failure("WebSocket protocol error: Invalid close sequence"),
            ReadFailure::EmptyClose
        );
        assert_eq!(
            read_failure("WebSocket protocol error: Connection reset without closing handshake"),
            ReadFailure::Eof
        );
        assert_eq!(
            read_failure("Space limit exceeded: Message too long: 40000 > 32768"),
            ReadFailure::TooBig
        );
        for silent in [
            "UTF-8 encoding error: invalid utf-8 sequence of 1 bytes from index 26",
            "IO error: connection reset",
            "WebSocket protocol error: Remote sent after having closed",
        ] {
            assert_eq!(read_failure(silent), ReadFailure::Silent, "{silent}");
        }
    }

    // removeClient closes the socket under a blocked write; a Close kick
    // (DisconnectUser) waits for the writer and is still reported.
    #[tokio::test]
    async fn a_drop_ends_a_stalled_step_and_a_close_kick_waits_for_it() {
        let limit = Duration::from_secs(5);
        let (c, _rx) = Client::new("drop-step".into(), String::new(), false);
        let hub = c.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            hub.kick(Kick::Drop);
        });
        let stalled = std::future::pending::<()>();
        let started = std::time::Instant::now();
        assert_eq!(
            tokio::time::timeout(limit, unless_dropped(&c, stalled)).await,
            Ok(None)
        );
        assert!(started.elapsed() < Duration::from_millis(500));

        let (c, _rx) = Client::new("close-step".into(), String::new(), false);
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let hub = c.clone();
        tokio::spawn(async move {
            // disconnect_user: the close request, then removal's drop.
            hub.kick(Kick::Close(4001, "session_revoked"));
            hub.kick(Kick::Drop);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = finish.send(());
        });
        let step = async {
            let _ = finished.await;
            7
        };
        assert_eq!(
            tokio::time::timeout(limit, unless_dropped(&c, step)).await,
            Ok(Some(7))
        );
        assert_eq!(
            tokio::time::timeout(limit, c.kicked()).await,
            Ok(Kick::Close(4001, "session_revoked"))
        );
    }

    // slow_client_cleanup_test.go: a peer that stopped reading is retired
    // when its send buffer overflows, not when the blocked write reaches
    // its ten-second deadline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_reader_leaves_the_hub_when_its_buffer_overflows() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const USER: &str = "slow-reader-test-user";
        const SERVER: &str = "slow-reader-test-server";

        let (registered, mut clients) = tokio::sync::mpsc::channel::<Arc<Client>>(1);
        let (retired, mut retirements) = tokio::sync::mpsc::channel::<()>(1);
        let route = axum::routing::get(move |ws: WebSocketUpgrade| {
            let (registered, retired) = (registered.clone(), retired.clone());
            async move {
                ws.on_upgrade(move |socket| async move {
                    let (client, rx) = Client::new(USER.into(), String::new(), false);
                    assert!(add_client(&client, vec![SERVER.into()], "online", None));
                    let _ = registered.send(client.clone()).await;
                    // The validator only runs on the 30 s keepalive tick.
                    let options = sqlx::postgres::PgConnectOptions::new()
                        .host("127.0.0.1")
                        .port(9);
                    let validator = Validator::Bot {
                        pool: sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options),
                        token: String::new(),
                        bot: String::new(),
                    };
                    pump(socket, &client, rx, validator).await;
                    remove_client(&client);
                    let _ = retired.send(()).await;
                })
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, axum::Router::new().route("/", route)).await;
        });

        // The peer upgrades and then never reads again.
        let mut peer = tokio::net::TcpStream::connect(addr).await.unwrap();
        peer.write_all(
            b"GET / HTTP/1.1\r\nHost: slow.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
              Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        )
        .await
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(peer.read_u8().await.unwrap());
        }
        assert!(head.starts_with(b"HTTP/1.1 101"));

        let limit = Duration::from_secs(20);
        let client = tokio::time::timeout(limit, clients.recv())
            .await
            .unwrap()
            .unwrap();
        let online =
            |user: &str| super::super::publish::online_user_ids().contains(&user.to_string());
        let in_server = || {
            super::super::publish::online_user_ids_for_server(SERVER).contains(&USER.to_string())
        };
        assert!(online(USER) && in_server());

        // Fill the socket one frame at a time, until a frame stays queued:
        // the pump is then blocked in the write of the frame before it.
        let frame: Arc<str> = "x".repeat(1 << 20).into();
        let flooding = std::time::Instant::now();
        loop {
            assert!(flooding.elapsed() < limit, "the socket never filled");
            super::super::deliver(&client, "message_create", &frame);
            let taken = async {
                while client.tx.capacity() < super::super::SEND_BUFFER {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            };
            if tokio::time::timeout(Duration::from_millis(300), taken)
                .await
                .is_err()
            {
                break;
            }
        }
        assert!(client.kick.lock().unwrap().is_none());
        assert!(online(USER) && in_server());
        // Now the queue overflows under the blocked write.
        for _ in 0..super::super::SEND_BUFFER {
            super::super::deliver(&client, "message_create", &frame);
        }
        let overflowed = std::time::Instant::now();
        assert_eq!(*client.kick.lock().unwrap(), Some(Kick::Drop));

        tokio::time::timeout(Duration::from_secs(5), retirements.recv())
            .await
            .expect("the pump kept its socket after the hub dropped it")
            .unwrap();
        // Go's test allows 500 ms; the write deadline is 10 s.
        assert!(overflowed.elapsed() < Duration::from_millis(500));
        assert!(!online(USER) && !in_server());
        server.abort();
    }

    // Hub.Shutdown: a frame a callback sent right before the close still
    // reaches the peer. One thread, so the pump finds the frame and the
    // drop together.
    #[tokio::test]
    async fn a_frame_queued_before_the_drop_is_still_sent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (registered, mut clients) = tokio::sync::mpsc::channel::<Arc<Client>>(1);
        let route = axum::routing::get(move |ws: WebSocketUpgrade| {
            let registered = registered.clone();
            async move {
                ws.on_upgrade(move |socket| async move {
                    let (client, rx) = Client::new("drop-flush".into(), String::new(), false);
                    let _ = registered.send(client.clone()).await;
                    let options = sqlx::postgres::PgConnectOptions::new()
                        .host("127.0.0.1")
                        .port(9);
                    let validator = Validator::Bot {
                        pool: sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options),
                        token: String::new(),
                        bot: String::new(),
                    };
                    pump(socket, &client, rx, validator).await;
                })
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, axum::Router::new().route("/", route)).await;
        });
        // The pump's select is fair: without the flush half of these fail.
        for round in 0..20 {
            let mut peer = tokio::net::TcpStream::connect(addr).await.unwrap();
            peer.write_all(
                b"GET / HTTP/1.1\r\nHost: h.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                  Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            )
            .await
            .unwrap();
            let client = clients.recv().await.unwrap();
            super::super::deliver(&client, "presence_update", &"first".into());
            super::super::deliver(&client, "presence_update", &"second".into());
            client.kick(Kick::Drop);
            let mut all = Vec::new();
            let read = peer.read_to_end(&mut all);
            let limit = Duration::from_secs(20);
            let _ = tokio::time::timeout(limit, read).await.unwrap();
            assert!(
                all.ends_with(b"\x81\x05first\x81\x06second"),
                "{round} {}",
                all.escape_ascii()
            );
        }
        server.abort();
    }

    #[test]
    fn origin_hosts() {
        assert_eq!(url_host("http://a.b:3/x?y"), Some("a.b:3".into()));
        assert_eq!(url_host("http://u@h"), Some("h".into()));
        assert_eq!(url_host("file://"), Some(String::new()));
        assert_eq!(url_host("nocolon"), None);
    }
}
