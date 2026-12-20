//! handlers/message.go.

use super::service::{CreateRequest, Cursor, UpdateRequest};
use crate::auth::handlers::{body_limit, go_atoi, query_get, read_body, with_retry_after};
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, GoError, Sentinel, error_message};
use crate::ratelimit::format_retry_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// The server and user every message handler checks first.
fn actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    if ctx.server_id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "server context missing",
        ));
    }
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn opt(f: &Field) -> Option<String> {
    match f {
        Field::Str(s) => Some(s.clone()),
        _ => None,
    }
}

/// isMultipart: a case-sensitive "multipart/form-data" prefix.
fn is_multipart(ctx: &Ctx) -> bool {
    ctx.request
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"))
}

/// GET /api/servers/{serverId}/channels/{id}/messages.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let raw = ctx.request.uri().query();
        let before = query_get(raw, "before");
        let around = query_get(raw, "around");
        let after = query_get(raw, "after");
        if [&before, &around, &after]
            .iter()
            .filter(|v| !v.is_empty())
            .count()
            > 1
        {
            return error_message(
                StatusCode::BAD_REQUEST,
                "before, around and after are mutually exclusive",
            );
        }
        let mut limit = 50;
        let l = query_get(raw, "limit");
        if !l.is_empty()
            && let Some(n) = go_atoi(&l)
            && n > 0
            && n <= 100
        {
            limit = n;
        }
        let cursor = if !around.is_empty() {
            Cursor::Around(around)
        } else if !after.is_empty() {
            Cursor::After(after)
        } else {
            Cursor::Before(before)
        };
        match app
            .messages
            .list(&ctx.server_id, &channel, &user, cursor, limit)
            .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/channels/{id}/message-events.
pub fn events(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return goresp::error(&GoError::bare(Sentinel::Unauthorized), &ctx.request_id);
        };
        let raw = query_get(ctx.request.uri().query(), "after_sequence");
        let after = match go_atoi(&raw) {
            Some(n) if n >= 0 => n,
            _ => return goresp::error(&GoError::bare(Sentinel::BadRequest), &ctx.request_id),
        };
        let channel = ctx.path_value("id");
        match app
            .messages
            .events(&ctx.server_id, &channel, &user, after)
            .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/admin/channel-delivery/health.
pub fn delivery_health(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        match app.messages.delivery_health().await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

fn too_many(what: &str, seconds: u64) -> Response<Body> {
    with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many {what}, please wait {}",
                format_retry_message(seconds)
            ),
        ),
        seconds,
    )
}

/// POST /api/servers/{serverId}/channels/{id}/messages.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let m = &app.messages;
        if !m.limiter.allow(&user) {
            return too_many("messages", m.limiter.cooldown_seconds(&user));
        }
        if is_multipart(&ctx) {
            if !m.upload_limiter.allow(&user) {
                return too_many("uploads", m.upload_limiter.cooldown_seconds(&user));
            }
            // Attachments are stored by the uploads domain, not ported yet.
            return error_message(
                StatusCode::NOT_IMPLEMENTED,
                "not implemented in the Rust server yet: multipart message sends",
            );
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("client_message_id", Kind::Str),
                ("content", Kind::Str),
                ("reply_to_id", Kind::OptStr),
                ("encryption_version", Kind::Int),
                ("ciphertext", Kind::OptStr),
                ("sender_device_id", Kind::OptStr),
                ("e2ee_metadata", Kind::OptStr),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let mut req = CreateRequest {
            client_message_id: f[0].string(),
            content: f[1].string(),
            reply_to_id: opt(&f[2]),
            encryption_version: f[3].int().unwrap_or(0),
            ciphertext: opt(&f[4]),
            sender_device_id: opt(&f[5]),
            e2ee_metadata: opt(&f[6]),
            ..Default::default()
        };
        req.request_hash = req.hash();
        let (mut message, replayed) = match m.create(&ctx.server_id, &channel, &user, req).await {
            Ok(r) => r,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        if replayed {
            return goresp::success(StatusCode::OK, &message.to_json());
        }
        message.server_id = ctx.server_id.clone();
        m.complete_send(&mut message).await;
        goresp::success(StatusCode::CREATED, &message.to_json())
    })
}

/// PATCH /api/servers/{serverId}/messages/{id}.
pub fn update(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("content", Kind::Str),
                ("encryption_version", Kind::Int),
                ("ciphertext", Kind::OptStr),
                ("sender_device_id", Kind::OptStr),
                ("e2ee_metadata", Kind::OptStr),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let req = UpdateRequest {
            content: f[0].string(),
            encryption_version: f[1].int().unwrap_or(0),
            ciphertext: opt(&f[2]),
            sender_device_id: opt(&f[3]),
            e2ee_metadata: opt(&f[4]),
        };
        match app.messages.update(&ctx.server_id, &id, &user, req).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/servers/{serverId}/messages/{id}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match actor(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.messages.delete(&ctx.server_id, &id, &user).await {
            Ok(()) => goresp::success(
                StatusCode::OK,
                &goresp::Obj::new()
                    .str("message", "message deleted")
                    .finish(),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
