//! handlers/gif.go (GifHandler): GIF search through Klipy.
//!
//! Without KLIPY_API_KEY both routes answer 503 like Go. With a key, Go
//! calls https://api.klipy.com, a fixed host; the Rust server has no HTTP
//! client for it yet, so it answers the requests that never leave the
//! server (a missing search query) and 501 for the rest.

use crate::goresp;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;

fn not_configured() -> axum::response::Response<axum::body::Body> {
    goresp::error_message(
        StatusCode::SERVICE_UNAVAILABLE,
        "GIF service not configured",
    )
}

fn not_ported() -> axum::response::Response<axum::body::Body> {
    goresp::error_message(
        StatusCode::NOT_IMPLEMENTED,
        "not implemented in the Rust server yet: GIF search through Klipy",
    )
}

/// GifHandler.Trending.
pub fn trending(app: Arc<App>, _ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if app.uploads.klipy_api_key.is_empty() {
            return not_configured();
        }
        not_ported()
    })
}

/// GifHandler.Search.
pub fn search(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if app.uploads.klipy_api_key.is_empty() {
            return not_configured();
        }
        if crate::auth::handlers::query_get(ctx.request.uri().query(), "q").is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "search query (q) is required");
        }
        not_ported()
    })
}
