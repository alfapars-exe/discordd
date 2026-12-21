//! handlers/notification.go.

use crate::auth::handlers::{go_atoi, query_get};
use crate::goresp::{self, error_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

fn user(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

/// GET /api/users/me/notifications?before=&unread_only=&limit=.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let raw = ctx.request.uri().query();
        let mut limit = super::PAGE_DEFAULT;
        let l = query_get(raw, "limit");
        if !l.is_empty()
            && let Some(n) = go_atoi(&l)
        {
            limit = n;
        }
        limit = limit.clamp(1, super::PAGE_MAX);
        let unread = query_get(raw, "unread_only");
        let unread_only = unread == "1" || unread == "true";
        let before = query_get(raw, "before");
        match app
            .notifications
            .list(&user, &before, unread_only, limit)
            .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/users/me/notifications/count.
pub fn count(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.notifications.counts(&user).await {
            Ok((unread, badge)) => goresp::success(
                StatusCode::OK,
                &format!("{{\"unread_count\":{unread},\"badge_unread_count\":{badge}}}"),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/users/me/notifications/read-all.
pub fn mark_all_read(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.notifications.mark_all_read(&user).await {
            Ok(n) => goresp::success(StatusCode::OK, &format!("{{\"marked\":{n}}}")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/users/me/notifications/{id}/read.
pub fn mark_read(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.notifications.mark_read(&user, &id).await {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"marked as read\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
