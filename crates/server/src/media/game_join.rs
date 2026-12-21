//! handlers/game_join.go: identity, limiter and request checks.
//!
//! GameJoinService keeps the offers (published over the WebSocket game
//! activity channel) and the tickets in memory. Until the hub is ported no
//! client can publish an offer, so both maps are always empty here and every
//! route answers what Go answers with no offer and no ticket: targets are
//! not joinable, a mint finds no offer, a consume finds no ticket. The spots
//! that read that state are marked `// HUB:`.

use crate::auth::handlers::read_body;
use crate::gojson::{self, Value};
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use std::sync::Arc;

fn bare(ctx: &Ctx, s: Sentinel) -> Response<Body> {
    goresp::error(&GoError::bare(s), &ctx.request_id)
}

/// GameJoinHandler.identity: the bearer token again, a full session, the
/// user as stored and the account's lifecycle.
async fn identity(app: &App, authorization: &[u8]) -> Result<String, GoError> {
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
        Some(None) => Ok(user.id),
        Some(Some(_)) => Err(unauthorized()),
        None => Err(GoError::bare(Sentinel::NotFound)),
    }
}

/// identity for a handler: the user, or the pkg.Error response.
async fn actor(app: &App, ctx: &mut Ctx) -> Result<String, Response<Body>> {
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
async fn decode(ctx: &mut Ctx) -> Option<Vec<(String, Value)>> {
    let body = read_body(ctx, 16_385).await;
    if body.len() > 16_384 {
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
        Value::Null => Some(Vec::new()),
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

/// services.GameJoinContext.
#[derive(Default)]
struct JoinContext {
    target_user_id: String,
    context: String,
    server_id: String,
    channel_id: String,
}

const CONTEXT_FIELDS: [&str; 4] = ["target_user_id", "context", "server_id", "channel_id"];

impl JoinContext {
    fn set(&mut self, index: usize, v: Value) -> Option<()> {
        let dst = match index {
            0 => &mut self.target_user_id,
            1 => &mut self.context,
            2 => &mut self.server_id,
            _ => &mut self.channel_id,
        };
        set_str(dst, v)
    }

    /// GameJoinContext.Valid.
    fn valid(&self) -> bool {
        !self.target_user_id.is_empty()
            && self.target_user_id.len() <= 256
            && ((self.context == "friend"
                && self.server_id.is_empty()
                && self.channel_id.is_empty())
                || (self.context == "voice"
                    && !self.server_id.is_empty()
                    && !self.channel_id.is_empty()
                    && self.server_id.len() <= 256
                    && self.channel_id.len() <= 256))
    }
}

/// json.Unmarshal of a uint64.
fn is_uint64(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Num(n) => n.parse::<u64>().is_ok(),
        _ => false,
    }
}

/// POST /api/game-join/targets.
pub fn targets(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match actor(&app, &mut ctx).await {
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
                                            c.set(gojson::field_index(&CONTEXT_FIELDS, &k)?, v)?;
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
        if list.is_empty() || list.len() > 32 || list.iter().any(|c| !c.valid()) {
            return bare(&ctx, Sentinel::BadRequest);
        }
        // HUB: GameJoinService.Target reads the in-memory game offers; with
        // none, every target comes back as it was sent, not joinable.
        let items: Vec<String> = list
            .iter()
            .map(|c| {
                let mut o = goresp::Obj::new()
                    .str("target_user_id", &c.target_user_id)
                    .str("context", &c.context);
                if !c.server_id.is_empty() {
                    o = o.str("server_id", &c.server_id);
                }
                if !c.channel_id.is_empty() {
                    o = o.str("channel_id", &c.channel_id);
                }
                o.bool("joinable", false).finish()
            })
            .collect();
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
        let user = match actor(&app, &mut ctx).await {
            Ok(u) => u,
            Err(res) => return res,
        };
        if let Some(res) = limited(&app, &user) {
            return res;
        }
        let parsed = decode(&mut ctx).await.and_then(|members| {
            let mut c = JoinContext::default();
            let mut expected = String::new();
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
                    i @ 0..=3 => c.set(i, value)?,
                    4 => set_str(&mut expected, value)?,
                    _ => {
                        if !is_uint64(&value) {
                            return None;
                        }
                    }
                }
            }
            Some((c, expected))
        });
        let Some((c, expected)) = parsed else {
            return bare(&ctx, Sentinel::BadRequest);
        };
        if expected != user {
            return bare(&ctx, Sentinel::Conflict);
        }
        if user == c.target_user_id || !c.valid() {
            return bare(&ctx, Sentinel::Forbidden);
        }
        // HUB: currentOfferLocked reads the target's in-memory offer; there
        // is none (pkg.ErrNotFound).
        bare(&ctx, Sentinel::NotFound)
    })
}

/// POST /api/game-join/tickets/consume.
pub fn consume(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match actor(&app, &mut ctx).await {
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
        // HUB: the tickets live in GameJoinService's memory, which holds
        // none: a malformed and an unknown ticket are both pkg.ErrNotFound.
        let _ = ticket;
        bare(&ctx, Sentinel::NotFound)
    })
}
