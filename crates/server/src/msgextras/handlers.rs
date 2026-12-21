//! handlers/saved.go, reminder.go, search.go and link_preview.go.

use super::preview::PreviewErr;
use super::{reminders, saved};
use crate::auth::handlers::{body_limit, go_atoi, query_get, query_unescape, read_body};
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, Obj, error_code, error_message, write_error};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

fn user(ctx: &Ctx) -> Result<String, Response<Body>> {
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

fn query(ctx: &Ctx, key: &str) -> String {
    query_get(ctx.request.uri().query(), key)
}

/// r.URL.Query().Get(key) as raw bytes (a Go string keeps invalid UTF-8).
fn query_bytes(ctx: &Ctx, key: &str) -> Vec<u8> {
    for pair in ctx.request.uri().query().unwrap_or("").split('&') {
        if pair.contains(';') || pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (query_unescape(k), query_unescape(v)) else {
            continue;
        };
        if k == key.as_bytes() {
            return v;
        }
    }
    Vec::new()
}

fn ok(json: &str) -> Response<Body> {
    goresp::success(StatusCode::OK, json)
}

/// GET /api/users/me/saved.
pub fn saved_list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let mut limit = saved::PAGE_DEFAULT;
        let raw = query(&ctx, "limit");
        if !raw.is_empty()
            && let Some(n) = go_atoi(&raw)
        {
            limit = n;
        }
        limit = limit.clamp(1, saved::PAGE_MAX);
        match app
            .msgextras
            .saved_list(&user, &query(&ctx, "before"), limit)
            .await
        {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/users/me/saved/ids.
pub fn saved_ids(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.msgextras.saved_ids(&user).await {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/users/me/saved.
pub fn saved_create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("message_id", Kind::Str),
                ("dm_message_id", Kind::Str),
                ("note", Kind::OptStr),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let req = saved::CreateRequest {
            message_id: f[0].string(),
            dm_message_id: f[1].string(),
            note: opt(&f[2]),
        };
        match app.msgextras.saved_create(&user, req).await {
            Ok((json, created)) => goresp::success(
                if created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                &json,
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/users/me/saved/{id}.
pub fn saved_update_note(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("note", Kind::OptStr)]);
        if decoded.is_err() {
            return invalid_body();
        }
        match app
            .msgextras
            .saved_update_note(&user, &id, opt(&f[0]).as_deref())
            .await
        {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/users/me/saved/{id}.
pub fn saved_delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.msgextras.saved_delete(&user, &id).await {
            Ok(()) => ok(&Obj::new().str("message", "saved message removed").finish()),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// reminderUser: the user, and the expected_user_id guard.
fn reminder_user(ctx: &Ctx) -> Result<String, Response<Body>> {
    let u = user(ctx)?;
    let expected = query(ctx, "expected_user_id");
    if !expected.is_empty() && expected != u {
        return Err(error_code(
            StatusCode::CONFLICT,
            "reminder account changed",
            "REMINDER_ACCOUNT_MISMATCH",
        ));
    }
    Ok(u)
}

/// GET /api/users/me/reminders.
pub fn reminder_list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match reminder_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        match app.msgextras.reminder_list(&user).await {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/users/me/reminders.
pub fn reminder_create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match reminder_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("request_id", Kind::Str),
                ("source_kind", Kind::Str),
                ("server_id", Kind::OptStr),
                ("channel_id", Kind::Str),
                ("message_id", Kind::Str),
                ("due_at", Kind::Str),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let req = reminders::CreateRequest {
            request_id: f[0].string(),
            source_kind: f[1].string(),
            server_id: opt(&f[2]),
            channel_id: f[3].string(),
            message_id: f[4].string(),
            due_at: f[5].string(),
        };
        match app.msgextras.reminder_create(&user, req).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/users/me/reminders/{id}.
pub fn reminder_update(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match reminder_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("due_at", Kind::Str)]);
        if decoded.is_err() {
            return invalid_body();
        }
        let id = ctx.path_value("id");
        match app
            .msgextras
            .reminder_update(&user, &id, &f[0].string())
            .await
        {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/users/me/reminders/{id}.
pub fn reminder_cancel(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match reminder_user(&ctx) {
            Ok(u) => u,
            Err(r) => return r,
        };
        let id = ctx.path_value("id");
        match app.msgextras.reminder_cancel(&user, &id).await {
            Ok(()) => ok(&Obj::new().str("message", "reminder cancelled").finish()),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/search.
pub fn search(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "server context required");
        }
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let q = query(&ctx, "q");
        if q.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "query parameter 'q' is required");
        }
        let channel = query(&ctx, "channel_id");
        // pkg.ClampPagination(r, 25, 100).
        let mut limit = 25;
        let raw = query(&ctx, "limit");
        if !raw.is_empty()
            && let Some(v) = go_atoi(&raw)
            && v > 0
        {
            limit = v.min(100);
        }
        let raw = query(&ctx, "offset");
        let offset = if raw.is_empty() {
            0
        } else {
            go_atoi(&raw).map_or(0, |v| v.max(0))
        };
        match app
            .msgextras
            .search(
                &ctx.server_id,
                &user,
                &q,
                (!channel.is_empty()).then_some(channel.as_str()),
                limit,
                offset,
            )
            .await
        {
            Ok(json) => ok(&json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/link-preview.
pub fn link_preview(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(r) = user(&ctx) {
            return r;
        }
        let raw = query_bytes(&ctx, "url");
        if raw.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "url parameter is required");
        }
        const MSG: &str = "failed to fetch link preview";
        let start = std::time::Instant::now();
        match app.msgextras.previews.get(&raw).await {
            Ok(p) => ok(&p.to_json()),
            Err(PreviewErr::Canceled) => {
                crate::logx::claim_request_error();
                error_code(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "preview service stopping",
                    "PREVIEW_STOPPING",
                )
            }
            Err(PreviewErr::Failure { status, code, kind }) => {
                let status =
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                if kind == "cached" {
                    crate::logx::claim_request_error();
                    error_code(status, MSG, code)
                } else {
                    // ErrorCtxCode with the handler's extras. The upstream
                    // cause's text is not kept (only the timeout's is fixed).
                    if status.is_server_error()
                        && let Some(rec) = crate::logx::diagnostic_rec(
                            status.as_u16(),
                            code,
                            kind,
                            &if kind == "timeout" {
                                format!("{code}: preview upstream timed out")
                            } else {
                                format!("{code}: ")
                            },
                        )
                    {
                        let host = super::gourl::parse(&raw)
                            .map(|u| String::from_utf8_lossy(&u.hostname()).into_owned())
                            .unwrap_or_default();
                        rec.str("component", "link_preview")
                            .str("host", &host)
                            .raw("duration_ms", start.elapsed().as_millis())
                            .log();
                    }
                    write_error(status, MSG, code, &ctx.request_id)
                }
            }
        }
    })
}
