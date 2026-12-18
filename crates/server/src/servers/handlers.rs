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

/// The user the auth gate set (the channel handlers check it first).
fn channel_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "unauthorized"))
}

/// POST /api/servers/{serverId}/channels.
pub fn create_channel(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match channel_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("name", Kind::Str),
            ("type", Kind::Str),
            ("category_id", Kind::Str),
            ("topic", Kind::Str),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let req = super::channels::CreateChannel {
            name: f[0].string(),
            kind: f[1].string(),
            category_id: f[2].string(),
            topic: f[3].string(),
        };
        match app
            .servers
            .create_channel(&ctx.server_id, &actor, req)
            .await
        {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/servers/{serverId}/channels/{id}.
pub fn update_channel(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match channel_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("name", Kind::OptStr),
            ("topic", Kind::OptStr),
            ("category_id", Kind::OptStr),
            ("bitrate", Kind::OptInt),
            ("user_limit", Kind::OptInt),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let opt = |field: &gojson::Field| match field {
            gojson::Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let req = super::channels::UpdateChannel {
            name: opt(&f[0]),
            topic: opt(&f[1]),
            category_id: opt(&f[2]),
            bitrate: f[3].int(),
            user_limit: f[4].int(),
        };
        let result = app
            .servers
            .update_channel(&ctx.server_id, &actor, &id, req)
            .await;
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/channels/{id}.
pub fn delete_channel(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match channel_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let id = ctx.path_value("id");
        let result = app
            .servers
            .delete_channel(&ctx.server_id, &actor, &id)
            .await;
        let result = result.map(|()| {
            goresp::Obj::new()
                .str("message", "channel deleted")
                .finish()
        });
        respond(&ctx.request_id, result)
    })
}

/// PATCH /api/servers/{serverId}/channels/reorder.
pub fn reorder_channels(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match channel_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(items) = positions::decode(&body) else {
            return invalid_body();
        };
        let result = app
            .servers
            .reorder_channels(&ctx.server_id, &items, &actor)
            .await;
        respond(&ctx.request_id, result)
    })
}

/// RoleHandler's actor check.
fn role_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

/// POST /api/servers/{serverId}/roles.
pub fn create_role(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match role_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("name", Kind::Str),
            ("color", Kind::Str),
            ("permissions", Kind::Int),
            ("mentionable", Kind::OptBool),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let req = super::roles::CreateRole {
            name: f[0].string(),
            color: f[1].string(),
            permissions: f[2].int().unwrap_or(0),
            mentionable: match f[3] {
                gojson::Field::Bool(b) => Some(b),
                _ => None,
            },
        };
        match app.servers.create_role(&ctx.server_id, &actor, req).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/servers/{serverId}/roles/{id}.
pub fn update_role(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match role_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("name", Kind::OptStr),
            ("color", Kind::OptStr),
            ("permissions", Kind::OptInt),
            ("mentionable", Kind::OptBool),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let opt = |field: &gojson::Field| match field {
            gojson::Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let patch = super::repo::RolePatch {
            name: opt(&f[0]),
            color: opt(&f[1]),
            permissions: f[2].int(),
            mentionable: match f[3] {
                gojson::Field::Bool(b) => Some(b),
                _ => None,
            },
        };
        let result = app
            .servers
            .update_role(&ctx.server_id, &actor, &id, patch)
            .await;
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/roles/{id}.
pub fn delete_role(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match role_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let id = ctx.path_value("id");
        let result = app
            .servers
            .delete_role(&ctx.server_id, &actor, &id)
            .await
            .map(|()| r#"{"message":"role deleted"}"#.to_string());
        respond(&ctx.request_id, result)
    })
}

/// PATCH /api/servers/{serverId}/roles/reorder.
pub fn reorder_roles(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match role_actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(items) = positions::decode(&body) else {
            return invalid_body();
        };
        let result = app
            .servers
            .reorder_roles(&ctx.server_id, &actor, &items)
            .await;
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/members.
pub fn list_members(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let result = app.servers.members(&ctx.server_id, ctx.user.as_ref()).await;
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/members/{id}.
pub fn get_member(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let result = app
            .servers
            .member(&ctx.server_id, &id, ctx.user.as_ref())
            .await;
        respond(&ctx.request_id, result)
    })
}

/// PATCH /api/servers/{serverId}/members/{id}/nickname.
pub fn set_nickname(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(actor) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let target = ctx.path_value("id");
        if target.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "missing target user id");
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("nickname", Kind::OptStr)]);
        if decoded.is_err() {
            return invalid_body();
        }
        let requested = match &f[0] {
            gojson::Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let Ok(nickname) = super::members::validate_nickname(requested) else {
            return goresp::error_code(
                StatusCode::BAD_REQUEST,
                "invalid nickname",
                "VALIDATION_FAILED",
            );
        };
        let result = app
            .servers
            .set_nickname(&ctx.server_id, &actor, &target, &nickname)
            .await;
        respond(&ctx.request_id, result)
    })
}
