//! handlers/game_join.go: identity, limiter and request checks over
//! GameJoinService (`crate::game::join`), which keeps the offers hosts make
//! over the WebSocket (`game_join_offer`) and the one-use tickets.

use crate::auth::handlers::read_body;
use crate::game::join::{self, JoinContext, JoinError};
use crate::gojson::{self, Members, Value};
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use std::sync::Arc;

fn bare(ctx: &Ctx, s: Sentinel) -> Response<Body> {
    goresp::error(&GoError::bare(s), &ctx.request_id)
}

/// GameJoinHandler.identity: the bearer token again, a full session, the
/// user as stored and the account's lifecycle. The user and the session.
async fn identity(app: &App, authorization: &[u8]) -> Result<(String, String), GoError> {
    let unauthorized = || GoError::bare(Sentinel::Unauthorized);
    let internal = |_| GoError::bare(Sentinel::Internal);
    let Some(token) = authorization.strip_prefix(b"Bearer ") else {
        return Err(unauthorized());
    };
    let token = String::from_utf8_lossy(token).into_owned();
    let Some(claims) = app.auth.parse_access_token(&token) else {
        return Err(GoError::new(Sentinel::Unauthorized, "invalid token"));
    };
    if !claims.scope.is_empty() || claims.session_id.is_empty() {
        return Err(unauthorized());
    }
    if let Err(e) = app
        .auth
        .validate_session(&claims.user_id, &claims.session_id)
        .await
    {
        return Err(match e {
            crate::auth::AuthError::Go(e) => e,
            _ => GoError::bare(Sentinel::Internal),
        });
    }
    let mut conn = app.media.pool.acquire().await.map_err(internal)?;
    let Some(user) = crate::auth::repo::user_by_id(&mut conn, &claims.user_id)
        .await
        .map_err(internal)?
    else {
        return Err(GoError::bare(Sentinel::NotFound));
    };
    if user.is_bot || user.is_platform_banned || user.token_version != claims.token_version {
        return Err(unauthorized());
    }
    let row: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT a.disabled_at FROM users u LEFT JOIN account_lifecycle a ON a.user_id=u.id WHERE u.id=$1",
    )
    .bind(&user.id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal)?;
    match row {
        Some(None) => Ok((user.id, claims.session_id)),
        Some(Some(_)) => Err(unauthorized()),
        None => Err(GoError::bare(Sentinel::NotFound)),
    }
}

/// identity for a handler: the user and session, or the pkg.Error response.
async fn actor(app: &App, ctx: &mut Ctx) -> Result<(String, String), Response<Body>> {
    let authorization = ctx
        .request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|v| v.as_bytes().to_vec())
        .unwrap_or_default();
    let request_id = ctx.request_id.clone();
    identity(app, &authorization)
        .await
        .map_err(|e| goresp::error(&e, &request_id))
}

/// GameJoinHandler.allow: 60 a minute per user, a fixed Retry-After.
fn limited(app: &App, user: &str) -> Option<Response<Body>> {
    if app.media.game_join_limiter.allow(user) {
        return None;
    }
    let mut res =
        goresp::error_message(StatusCode::TOO_MANY_REQUESTS, "too many game join requests");
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    Some(res)
}

/// decodeGameJoin: at most 16 KiB, one strictly decoded value, then io.EOF.
/// The members of the top-level object (none for null).
async fn decode(ctx: &mut Ctx) -> Option<Members> {
    let body = read_body(ctx, 16_385).await;
    if body.len() > 16_384 || crate::linger::body_failed(&ctx.request) {
        return None;
    }
    let gojson::Scan::Complete(end) = gojson::scan_first(&body) else {
        return None;
    };
    if !body[end..]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        return None;
    }
    match gojson::first_value(&body).ok()? {
        Value::Null => Some(Members::default()),
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// A string field: null leaves it, anything but a string fails.
fn set_str(dst: &mut String, v: Value) -> Option<()> {
    match v {
        Value::Null => Some(()),
        Value::Str(s) => {
            *dst = s;
            Some(())
        }
        _ => None,
    }
}

const CONTEXT_FIELDS: [&str; 4] = ["target_user_id", "context", "server_id", "channel_id"];

/// Sets one GameJoinContext field from its JSON value.
fn set_context(c: &mut JoinContext, index: usize, v: Value) -> Option<()> {
    let dst = match index {
        0 => &mut c.target_user_id,
        1 => &mut c.context,
        2 => &mut c.server_id,
        _ => &mut c.channel_id,
    };
    set_str(dst, v)
}

/// gameJoinError: ErrGameJoinExpired is 410 GAME_JOIN_EXPIRED, the rest
/// pkg.Error.
fn join_error(ctx: &Ctx, e: JoinError) -> Response<Body> {
    match e {
        JoinError::Expired => {
            goresp::error_code(StatusCode::GONE, "game join expired", "GAME_JOIN_EXPIRED")
        }
        JoinError::Go(e) => goresp::error(&e, &ctx.request_id),
    }
}

/// pkg.JSON with Cache-Control: no-store.
fn no_store(status: StatusCode, data: &str) -> Response<Body> {
    let mut res = goresp::success(status, data);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// json.Unmarshal of a uint64 (null leaves it).
fn set_uint64(dst: &mut u64, v: &Value) -> Option<()> {
    match v {
        Value::Null => Some(()),
        Value::Num(n) => {
            *dst = n.parse::<u64>().ok()?;
            Some(())
        }
        _ => None,
    }
}

/// POST /api/game-join/targets.
pub fn targets(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, _) = match actor(&app, &mut ctx).await {
            Ok(u) => u,
            Err(res) => return res,
        };
        if let Some(res) = limited(&app, &user) {
            return res;
        }
        let parsed = decode(&mut ctx).await.and_then(|members| {
            let mut expected = String::new();
            let mut list: Vec<JoinContext> = Vec::new();
            for (key, value) in members {
                match gojson::field_index(&["expected_user_id", "targets"], &key)? {
                    0 => set_str(&mut expected, value)?,
                    _ => match value {
                        Value::Null => list.clear(),
                        Value::Array(items) => {
                            list = Vec::new();
                            for item in items {
                                let mut c = JoinContext::default();
                                match item {
                                    Value::Null => {}
                                    Value::Object(fields) => {
                                        for (k, v) in fields {
                                            set_context(
                                                &mut c,
                                                gojson::field_index(&CONTEXT_FIELDS, &k)?,
                                                v,
                                            )?;
                                        }
                                    }
                                    _ => return None,
                                }
                                list.push(c);
                            }
                        }
                        _ => return None,
                    },
                }
            }
            Some((expected, list))
        });
        let Some((expected, list)) = parsed else {
            return bare(&ctx, Sentinel::BadRequest);
        };
        if expected != user {
            return bare(&ctx, Sentinel::Conflict);
        }
        if list.is_empty() || list.len() > 32 {
            return bare(&ctx, Sentinel::BadRequest);
        }
        let mut items = Vec::with_capacity(list.len());
        for c in &list {
            if !c.valid() {
                return bare(&ctx, Sentinel::BadRequest);
            }
            items.push(join::target(&user, c).await);
        }
        if let Err(res) = actor(&app, &mut ctx).await {
            return res;
        }
        goresp::success(
            StatusCode::OK,
            &format!("{{\"targets\":[{}]}}", items.join(",")),
        )
    })
}

/// POST /api/game-join/tickets.
pub fn mint(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, session) = match actor(&app, &mut ctx).await {
            Ok(u) => u,
            Err(res) => return res,
        };
        if let Some(res) = limited(&app, &user) {
            return res;
        }
        let parsed = decode(&mut ctx).await.and_then(|members| {
            let mut c = JoinContext::default();
            let mut expected = String::new();
            let mut revision = 0u64;
            let names = [
                "target_user_id",
                "context",
                "server_id",
                "channel_id",
                "expected_user_id",
                "expected_offer_revision",
            ];
            for (key, value) in members {
                match gojson::field_index(&names, &key)? {
                    i @ 0..=3 => set_context(&mut c, i, value)?,
                    4 => set_str(&mut expected, value)?,
                    _ => set_uint64(&mut revision, &value)?,
                }
            }
            Some((c, expected, revision))
        });
        let Some((c, expected, revision)) = parsed else {
            return bare(&ctx, Sentinel::BadRequest);
        };
        if expected != user {
            return bare(&ctx, Sentinel::Conflict);
        }
        let ticket = match join::mint(&user, &session, &c, revision).await {
            Ok(t) => t,
            Err(e) => return join_error(&ctx, e),
        };
        if let Err(res) = actor(&app, &mut ctx).await {
            return res;
        }
        no_store(StatusCode::CREATED, &ticket)
    })
}

/// POST /api/game-join/tickets/consume.
pub fn consume(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, session) = match actor(&app, &mut ctx).await {
            Ok(u) => u,
            Err(res) => return res,
        };
        if let Some(res) = limited(&app, &user) {
            return res;
        }
        let parsed = decode(&mut ctx).await.and_then(|members| {
            let (mut expected, mut ticket) = (String::new(), String::new());
            for (key, value) in members {
                match gojson::field_index(&["expected_user_id", "ticket"], &key)? {
                    0 => set_str(&mut expected, value)?,
                    _ => set_str(&mut ticket, value)?,
                }
            }
            Some((expected, ticket))
        });
        let Some((expected, ticket)) = parsed else {
            return bare(&ctx, Sentinel::BadRequest);
        };
        if expected != user {
            return bare(&ctx, Sentinel::Conflict);
        }
        let consumed = match join::consume(&user, &session, &ticket).await {
            Ok(r) => r,
            Err(e) => return join_error(&ctx, e),
        };
        if let Err(res) = actor(&app, &mut ctx).await {
            return res;
        }
        no_store(StatusCode::OK, &consumed)
    })
}
