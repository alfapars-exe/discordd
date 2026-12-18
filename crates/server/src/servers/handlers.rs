//! handlers/server.go, role.go, category.go and channel.go: the read
//! endpoints and the category writes so far.

use super::{ServersResult, positions};
use crate::auth::handlers::{body_limit, read_body};
use crate::gojson::{self, Kind};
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

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// POST /api/servers/{serverId}/categories.
pub fn create_category(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("name", Kind::Str)]);
        if decoded.is_err() {
            return invalid_body();
        }
        match app
            .servers
            .create_category(&ctx.server_id, &f[0].string())
            .await
        {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/servers/{serverId}/categories/{id}.
pub fn update_category(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("name", Kind::OptStr)]);
        if decoded.is_err() {
            return invalid_body();
        }
        let name = match &f[0] {
            gojson::Field::Str(s) => Some(s.as_str()),
            _ => None,
        };
        let result = app.servers.update_category(&ctx.server_id, &id, name).await;
        respond(&ctx.request_id, result)
    })
}

/// PATCH /api/servers/{serverId}/categories/reorder.
pub fn reorder_categories(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(items) = positions::decode(&body) else {
            return invalid_body();
        };
        let result = app.servers.reorder_categories(&ctx.server_id, &items).await;
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/categories/{id}.
pub fn delete_category(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let result = app.servers.delete_category(&ctx.server_id, &id).await;
        let result = result.map(|()| {
            goresp::Obj::new()
                .str("message", "category deleted")
                .finish()
        });
        respond(&ctx.request_id, result)
    })
}
