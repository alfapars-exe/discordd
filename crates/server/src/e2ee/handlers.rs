//! handlers/e2ee.go.

use super::KeyBackupRequest;
use crate::auth::handlers::{body_limit, query_get, read_body};
use crate::devices::handlers::success_nil;
use crate::gojson::{self, Kind};
use crate::goresp::{self, error_message};
use crate::hub::{Frame, publish};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// maxKeyBackupBody.
const MAX_KEY_BACKUP_BODY: usize = 4 << 20;
/// maxGroupSessionBody.
const MAX_GROUP_SESSION_BODY: usize = 1 << 20;

fn user_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "unauthorized"))
}

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// PUT /api/e2ee/key-backup.
pub fn upsert_key_backup(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        // MaxBytesReader(4 MiB) under the global body limit: a value cut at
        // the cap fails to decode.
        let limit = body_limit(&ctx).min(MAX_KEY_BACKUP_BODY);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("version", Kind::Int),
            ("algorithm", Kind::Str),
            ("encrypted_data", Kind::Str),
            ("nonce", Kind::Str),
            ("salt", Kind::Str),
        ];
        let (f, res) = gojson::decode(&body, &spec);
        if res.is_err() {
            return invalid_body();
        }
        let req = KeyBackupRequest {
            version: f[0].int().unwrap_or(0),
            algorithm: f[1].string(),
            encrypted_data: f[2].string(),
            nonce: f[3].string(),
            salt: f[4].string(),
        };
        match app.e2ee.upsert_backup(&user, req).await {
            Ok(()) => success_nil(StatusCode::OK),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/e2ee/key-backup: `data` is null without a backup.
pub fn get_key_backup(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.e2ee.get_backup(&user).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/e2ee/key-backup.
pub fn delete_key_backup(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.e2ee.delete_backup(&user).await {
            Ok(()) => success_nil(StatusCode::OK),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// readGroupSessionRequest: user, server, channel and the caller's device.
fn group_request(ctx: &Ctx) -> Result<(String, String, String, String), Response<Body>> {
    let user = user_of(ctx)?;
    let channel = ctx.path_value("channelId");
    if channel.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "channel_id is required",
        ));
    }
    if ctx.server_id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "server context missing",
        ));
    }
    let device = query_get(ctx.request.uri().query(), "device_id");
    if device.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "device_id query param is required",
        ));
    }
    Ok((user, ctx.server_id.clone(), channel, device))
}

/// POST /api/servers/{serverId}/channels/{channelId}/group-sessions.
pub fn create_group_session(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, server, channel, device) = match group_request(&ctx) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let limiter = &app.e2ee.group_session_limiter;
        if !limiter.allow(&user) {
            let retry = limiter.cooldown_seconds(&user);
            let res = crate::auth::handlers::with_retry_after(
                error_message(
                    StatusCode::TOO_MANY_REQUESTS,
                    &format!(
                        "too many group session uploads, please wait {}",
                        crate::ratelimit::format_retry_message(retry)
                    ),
                ),
                retry,
            );
            return crate::web::finish_unread(&mut ctx.request, res).await;
        }
        // io.ReadAll over MaxBytesReader(1 MiB): a longer body is an error.
        let limit = body_limit(&ctx).min(MAX_GROUP_SESSION_BODY);
        let body = read_body(&mut ctx, limit.saturating_add(1)).await;
        if body.len() > limit || crate::linger::body_failed(&ctx.request) {
            return invalid_body();
        }
        // The legacy sniff: a whole-document object (or null) with an exact
        // "session_data" key is refused before the typed decode.
        let Some(spans) = gojson::object_spans(&body).or_else(|| {
            matches!(gojson::parse_document(&body), Some(gojson::Value::Null)).then(Vec::new)
        }) else {
            return invalid_body();
        };
        if spans.iter().any(|(k, _)| k == "session_data") {
            return error_message(
                StatusCode::BAD_REQUEST,
                "session_data is no longer accepted; upload per-recipient envelopes (version 2)",
            );
        }
        let Some(req) = gojson::parse_document(&body).and_then(super::decode_distribution) else {
            return invalid_body();
        };
        match app
            .e2ee
            .upsert_group_session(&server, &channel, &user, &device, &req)
            .await
        {
            Ok(recipients) => {
                let data = goresp::Obj::new()
                    .str("channel_id", &channel)
                    .str("sender_user_id", &user)
                    .str("sender_device_id", &device)
                    .str("session_id", &req.session_id)
                    .finish();
                publish::to_users(
                    &recipients,
                    Frame {
                        op: "group_session_new",
                        data: &data,
                        ..Default::default()
                    },
                );
                success_nil(StatusCode::CREATED)
            }
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/channels/{channelId}/group-sessions.
pub fn get_group_sessions(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, server, channel, device) = match group_request(&ctx) {
            Ok(v) => v,
            Err(r) => return r,
        };
        match app
            .e2ee
            .group_sessions(&server, &channel, &user, &device)
            .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/channels/{channelId}/sender-key-recipients.
pub fn get_sender_key_recipients(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (user, server, channel, device) = match group_request(&ctx) {
            Ok(v) => v,
            Err(r) => return r,
        };
        match app
            .e2ee
            .sender_key_recipients(&server, &channel, &user, &device)
            .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
