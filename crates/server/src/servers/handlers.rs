//! handlers/server.go, role.go, category.go and channel.go: the read
//! endpoints so far.

use super::ServersResult;
use crate::goresp::{self, error_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

fn respond(request_id: &str, result: ServersResult<String>) -> Response<Body> {
    match result {
        Ok(json) => goresp::success(StatusCode::OK, &json),
        Err(e) => goresp::error(&e, request_id),
    }
}

/// GET /api/servers.
pub fn list_my_servers(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = &ctx.user else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        respond(&ctx.request_id, app.servers.user_servers(&user.id).await)
    })
}

/// GET /api/servers/{serverId}.
pub fn get_server(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { respond(&ctx.request_id, app.servers.server(&ctx.server_id).await) })
}

/// GET /api/servers/{serverId}/roles.
pub fn list_roles(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { respond(&ctx.request_id, app.servers.roles(&ctx.server_id).await) })
}

/// GET /api/servers/{serverId}/categories.
pub fn list_categories(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        respond(
            &ctx.request_id,
            app.servers.categories(&ctx.server_id).await,
        )
    })
}

/// GET /api/servers/{serverId}/channels.
pub fn list_channels(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = &ctx.user else {
            return error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let result = app.servers.channels_grouped(&ctx.server_id, &user.id).await;
        respond(&ctx.request_id, result)
    })
}
