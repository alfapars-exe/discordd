//! handlers/spam_inbox.go.

use crate::auth::handlers::{query_get, read_body};
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// The write handlers' MaxBytesReader.
const MAX_BODY: usize = 8192;

/// spamUser: a signed-in person (bots have no spam inbox).
fn spam_user(ctx: &Ctx) -> Result<String, Response<Body>> {
    match ctx.user.as_ref() {
        Some(u) if !u.is_bot => Ok(u.id.clone()),
        _ => Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        )),
    }
}

/// strconv.Atoi with the error ignored: an out-of-range value clamps, which
/// the page treats like any other value outside 1..=100.
fn atoi(s: &str) -> i64 {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    s.parse::<i64>().unwrap_or(if s.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    })
}

fn page(app: Arc<App>, ctx: Ctx, decisions: bool) -> HandlerFuture {
    Box::pin(async move {
        let user = match spam_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let query = ctx.request.uri().query();
        let limit = atoi(&query_get(query, "limit"));
        let cursor = query_get(query, "cursor");
        match app.spam.page(&user, &cursor, limit, decisions).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/users/me/spam.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    page(app, ctx, false)
}

/// GET /api/users/me/spam/decisions.
pub fn decisions(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    page(app, ctx, true)
}

fn write(app: Arc<App>, mut ctx: Ctx, status: &'static str) -> HandlerFuture {
    Box::pin(async move {
        let user = match spam_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let body = read_body(&mut ctx, MAX_BODY + 1).await;
        // The second Decode fails on a body whose read failed.
        let entry = (body.len() <= MAX_BODY && !crate::linger::body_failed(&ctx.request))
            .then(|| crate::gojson::parse_document(&body))
            .flatten()
            .and_then(super::decode_entry);
        let Some(entry) = entry else {
            return goresp::error(&GoError::bare(Sentinel::BadRequest), &ctx.request_id);
        };
        let result = if status.is_empty() {
            app.spam.record(&user, entry).await
        } else {
            app.spam.decide(&user, entry, status).await
        };
        match result {
            Ok(()) => goresp::success(StatusCode::OK, r#"{"success":true}"#),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/users/me/spam.
pub fn record(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    write(app, ctx, "")
}

/// POST /api/users/me/spam/restore.
pub fn restore(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    write(app, ctx, "restored")
}

/// POST /api/users/me/spam/dismiss.
pub fn dismiss(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    write(app, ctx, "dismissed")
}
