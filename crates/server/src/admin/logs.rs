//! handlers/admin.go ListAppLogs, AppLogHealth and ClearAppLogs.

use super::applog;
use super::atoi_lossy;
use crate::auth::handlers::query_get;
use crate::goresp::{self, GoError, Sentinel, error_message};
use crate::gotime;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;

fn internal(ctx: &Ctx, e: &str) -> axum::response::Response {
    eprintln!("ERROR {e} request_id={}", ctx.request_id);
    goresp::error(&GoError::chain(Sentinel::Internal, e), &ctx.request_id)
}

/// GET /api/admin/logs.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let raw = ctx.request.uri().query();
        let mut limit = atoi_lossy(&query_get(raw, "limit"));
        if limit <= 0 || limit > 100 {
            limit = 50;
        }
        let offset = atoi_lossy(&query_get(raw, "offset")).max(0);
        let filter = applog::Filter {
            level: query_get(raw, "level"),
            category: query_get(raw, "category"),
            search: query_get(raw, "search"),
            request_id: query_get(raw, "request_id"),
            event_code: query_get(raw, "event_code"),
            component: query_get(raw, "component"),
            from: query_get(raw, "from"),
            to: query_get(raw, "to"),
            limit,
            offset,
        };
        for v in [&filter.from, &filter.to] {
            if !v.is_empty() && gotime::parse_rfc3339(v).is_none() {
                return error_message(StatusCode::BAD_REQUEST, "invalid log date; use RFC3339");
            }
        }
        match applog::list(&app.admin.pool, filter).await {
            // map[string]interface{}: sorted keys.
            Ok((logs, total)) => goresp::success(
                StatusCode::OK,
                &format!("{{\"logs\":{logs},\"total\":{total}}}"),
            ),
            Err(e) => internal(&ctx, &e),
        }
    })
}

/// GET /api/admin/logs/health.
pub fn health(app: Arc<App>, _ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { goresp::success(StatusCode::OK, &app.admin.app_log.health_json()) })
}

/// DELETE /api/admin/logs.
pub fn clear(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        match applog::clear(&app.admin.pool).await {
            Ok(()) => goresp::success(StatusCode::OK, "{\"status\":\"ok\"}"),
            Err(e) => internal(&ctx, &e),
        }
    })
}
