//! handlers/stats.go: GET /api/stats, public.

use crate::goresp;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;

pub fn public_stats(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        // userRepo.Count, scanned into a Go int.
        match sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
            .fetch_one(&app.admin.pool)
            .await
        {
            Ok(n) => goresp::success(StatusCode::OK, &format!("{{\"total_users\":{n}}}")),
            Err(e) => crate::web::error_ctx_500(&ctx.request_id, "failed to get stats", &e),
        }
    })
}
