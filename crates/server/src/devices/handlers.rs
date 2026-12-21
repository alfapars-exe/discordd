//! handlers/device.go.

use crate::auth::handlers::{body_limit, read_body};
use crate::goresp::{self, error_message, json_response};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// pkg.JSON(w, status, nil): `data` is omitted (omitempty).
pub(crate) fn success_nil(status: StatusCode) -> Response<Body> {
    json_response(status, "{\"success\":true}\n".to_string())
}

fn user_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "unauthorized"))
}

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// The `{deviceId}` every per-device handler requires.
fn device_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    let id = ctx.path_value("deviceId");
    if id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "device_id is required",
        ));
    }
    Ok(id)
}

/// POST /api/devices.
pub fn register(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(req) = super::decode_register(&body) else {
            return invalid_body();
        };
        match app.devices.register(&user, req).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/devices.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.devices.list(&user).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/devices/{deviceId}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let device = match device_of(&ctx) {
            Ok(d) => d,
            Err(r) => return r,
        };
        match app.devices.delete(&user, &device).await {
            Ok(()) => success_nil(StatusCode::OK),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/devices/{deviceId}/prekeys.
pub fn upload_prekeys(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let device = match device_of(&ctx) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(keys) = super::decode_upload(&body) else {
            return invalid_body();
        };
        match app.devices.upload_prekeys(&user, &device, keys).await {
            Ok(()) => success_nil(StatusCode::OK),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PUT /api/devices/{deviceId}/signed-prekey.
pub fn update_signed_prekey(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let device = match device_of(&ctx) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(req) = super::decode_signed_prekey(&body) else {
            return invalid_body();
        };
        match app.devices.update_signed_prekey(&user, &device, req).await {
            Ok(()) => success_nil(StatusCode::OK),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/devices/{deviceId}/prekey-count.
pub fn prekey_count(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let device = match device_of(&ctx) {
            Ok(d) => d,
            Err(r) => return r,
        };
        match app.devices.prekey_count(&user, &device).await {
            Ok(n) => goresp::success(StatusCode::OK, &format!("{{\"count\":{n}}}")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// The `{userId}` of the public reads.
fn target_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    let id = ctx.path_value("userId");
    if id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "user_id is required",
        ));
    }
    Ok(id)
}

/// GET /api/users/{userId}/devices.
pub fn list_public(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(r) = user_of(&ctx) {
            return r;
        }
        let target = match target_of(&ctx) {
            Ok(t) => t,
            Err(r) => return r,
        };
        match app.devices.list_public(&target).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/users/{userId}/prekey-bundles.
pub fn prekey_bundles(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(r) = user_of(&ctx) {
            return r;
        }
        let target = match target_of(&ctx) {
            Ok(t) => t,
            Err(r) => return r,
        };
        match app.devices.prekey_bundles(&target).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
