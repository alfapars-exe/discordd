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

fn member_actor(ctx: &Ctx, text: &str) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, text))
}

fn message(text: &str) -> String {
    goresp::Obj::new().str("message", text).finish()
}

/// DELETE /api/servers/{serverId}/members/{id}.
pub fn kick_member(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let target = ctx.path_value("id");
        let result = app
            .servers
            .kick(&ctx.server_id, &actor, &target)
            .await
            .map(|()| message("member kicked"));
        respond(&ctx.request_id, result)
    })
}

/// POST /api/servers/{serverId}/members/{id}/ban.
pub fn ban_member(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let target = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [("reason", Kind::Str), ("duration_seconds", Kind::OptInt)];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let reason = f[0].string();
        let duration = f[1].int();
        // BanRequest.Validate: 512 runes, a positive duration up to a year.
        if reason.chars().count() > 512
            || duration.is_some_and(|d| d <= 0 || d > 365 * 24 * 60 * 60)
        {
            return goresp::error_code(
                StatusCode::BAD_REQUEST,
                "invalid ban request: check reason length and duration",
                "VALIDATION_FAILED",
            );
        }
        let expires = duration.map(|d| super::moderation::now_unix().0 + d);
        let result = app
            .servers
            .ban(&ctx.server_id, &actor, &target, &reason, expires)
            .await
            .map(|()| message("member banned"));
        respond(&ctx.request_id, result)
    })
}

/// PUT /api/servers/{serverId}/members/{id}/timeout.
pub fn timeout_member(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let target = ctx.path_value("id");
        if target.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "missing target user id");
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [("duration_seconds", Kind::Int), ("reason", Kind::Str)];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let duration = f[0].int().unwrap_or(0);
        let reason = f[1].string();
        // TimeoutRequest.Validate: up to 28 days, 512 runes of reason.
        if duration <= 0 || duration > 28 * 24 * 60 * 60 || reason.chars().count() > 512 {
            return goresp::error_code(
                StatusCode::BAD_REQUEST,
                "invalid timeout request: check duration and reason",
                "VALIDATION_FAILED",
            );
        }
        let expires = super::moderation::now_unix().0 + duration;
        let result = app
            .servers
            .timeout(&ctx.server_id, &actor, &target, expires, &reason)
            .await
            .map(|()| message("member timed out"));
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/members/{id}/timeout.
pub fn remove_timeout(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let target = ctx.path_value("id");
        if target.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "missing target user id");
        }
        let result = app
            .servers
            .remove_timeout(&ctx.server_id, &actor, &target)
            .await
            .map(|()| message("timeout removed"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/bans.
pub fn list_bans(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let result = app.servers.bans(&ctx.server_id).await;
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/bans/{id}.
pub fn unban_member(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "unauthorized") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let target = ctx.path_value("id");
        let result = app
            .servers
            .unban(&ctx.server_id, &actor, &target)
            .await
            .map(|()| message("member unbanned"));
        respond(&ctx.request_id, result)
    })
}

/// PATCH /api/servers/{serverId}/members/{id}/roles.
pub fn modify_member_roles(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(actor) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let target = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(role_ids) = super::positions::decode_role_ids(&body) else {
            return invalid_body();
        };
        // RoleModifyRequest.Validate.
        if role_ids.is_empty() {
            return goresp::error_code(
                StatusCode::BAD_REQUEST,
                "at least one role is required",
                "VALIDATION_FAILED",
            );
        }
        let result = app
            .servers
            .modify_roles(&ctx.server_id, &actor, &target, &role_ids)
            .await;
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/channels/{id}/permissions.
pub fn list_overrides(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("id");
        let result = app.servers.overrides(&ctx.server_id, &channel).await;
        respond(&ctx.request_id, result)
    })
}

/// PUT /api/servers/{serverId}/channels/{channelId}/permissions/{roleId}.
pub fn set_override(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let role = ctx.path_value("roleId");
        let actor = match member_actor(&ctx, "unauthorized") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [("allow", Kind::Int), ("deny", Kind::Int)];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let (allow, deny) = (f[0].int().unwrap_or(0), f[1].int().unwrap_or(0));
        let result = app
            .servers
            .set_override(&ctx.server_id, &channel, &role, &actor, allow, deny)
            .await
            .map(|()| message("override updated"));
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/channels/{channelId}/permissions/{roleId}.
pub fn delete_override(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let role = ctx.path_value("roleId");
        let actor = match member_actor(&ctx, "unauthorized") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let result = app
            .servers
            .delete_override(&ctx.server_id, &channel, &role, &actor)
            .await
            .map(|()| message("override deleted"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/invites.
pub fn list_invites(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { respond(&ctx.request_id, app.servers.invites(&ctx.server_id).await) })
}

/// POST /api/servers/{serverId}/invites: 201 with the invite.
pub fn create_invite(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("max_uses", Kind::Int),
            ("expires_in", Kind::Int),
            ("channel_id", Kind::Str),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let req = super::invites::CreateInvite {
            max_uses: f[0].int().unwrap_or(0),
            expires_in: f[1].int().unwrap_or(0),
            channel_id: f[2].string().trim_matches(char::is_whitespace).to_string(),
        };
        match app.servers.create_invite(&ctx.server_id, &actor, req).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/servers/{serverId}/invites/{code}.
pub fn delete_invite(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let code = ctx.path_value("code");
        if code.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "invite code is required");
        }
        let result = app
            .servers
            .delete_invite(&code)
            .await
            .map(|()| message("invite deleted"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/invites/{code}/preview: public, cached for a minute.
pub fn invite_preview(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let code = ctx.path_value("code");
        if code.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "invite code is required");
        }
        match app.servers.invite_preview(&code).await {
            Ok(json) => {
                let mut res = goresp::success(StatusCode::OK, &json);
                res.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("public, max-age=60"),
                );
                res
            }
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// The `{"duration": ...}` body of both mute endpoints; None answers
/// "invalid request body".
async fn mute_duration(ctx: &mut Ctx) -> Option<String> {
    let limit = body_limit(ctx);
    let body = read_body(ctx, limit).await;
    let (f, decoded) = gojson::decode(&body, &[("duration", Kind::Str)]);
    decoded.ok().map(|_| f[0].string())
}

/// POST /api/servers/{serverId}/mute.
pub fn mute_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let Some(duration) = mute_duration(&mut ctx).await else {
            return invalid_body();
        };
        let result = app
            .servers
            .mute_server(&user, &ctx.server_id, &duration)
            .await
            .map(|()| message("server muted"));
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/mute.
pub fn unmute_server(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let result = app
            .servers
            .unmute_server(&user, &ctx.server_id)
            .await
            .map(|()| message("server unmuted"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/mutes.
pub fn muted_servers(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        respond(&ctx.request_id, app.servers.muted_servers(&user).await)
    })
}

/// POST /api/servers/{serverId}/channels/{id}/mute.
pub fn mute_channel(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let channel = ctx.path_value("id");
        if channel.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "channel id required");
        }
        let Some(duration) = mute_duration(&mut ctx).await else {
            return invalid_body();
        };
        let result = app
            .servers
            .mute_channel(&user, &channel, &ctx.server_id, &duration)
            .await
            .map(|()| message("channel muted"));
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}/channels/{id}/mute.
pub fn unmute_channel(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let channel = ctx.path_value("id");
        if channel.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "channel id required");
        }
        let result = app
            .servers
            .unmute_channel(&user, &channel)
            .await
            .map(|()| message("channel unmuted"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/channels/mutes.
pub fn muted_channels(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        respond(&ctx.request_id, app.servers.muted_channels(&user).await)
    })
}

/// PATCH /api/servers/reorder.
pub fn reorder_servers(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let Some(items) = positions::decode(&body) else {
            return invalid_body();
        };
        respond(
            &ctx.request_id,
            app.servers.reorder_servers(&user, &items).await,
        )
    })
}

/// POST /api/servers/{serverId}/leave.
pub fn leave_server(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let result = app
            .servers
            .leave_server(&ctx.server_id, &user)
            .await
            .map(|()| message("left server"));
        respond(&ctx.request_id, result)
    })
}

/// DELETE /api/servers/{serverId}.
pub fn delete_server(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let result = app
            .servers
            .delete_server(&ctx.server_id, &user)
            .await
            .map(|()| message("server deleted"));
        respond(&ctx.request_id, result)
    })
}

/// GET /api/servers/{serverId}/livekit.
pub fn livekit_settings(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        respond(
            &ctx.request_id,
            app.servers.livekit_settings(&ctx.server_id).await,
        )
    })
}

/// PATCH /api/servers/{serverId}.
pub fn update_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("is_community", Kind::OptBool),
            ("name", Kind::OptStr),
            ("invite_required", Kind::OptBool),
            ("e2ee_enabled", Kind::OptBool),
            ("afk_timeout_minutes", Kind::OptInt),
            ("livekit_url", Kind::OptStr),
            ("livekit_key", Kind::OptStr),
            ("livekit_secret", Kind::OptStr),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let opt_bool = |i: usize| match f[i] {
            gojson::Field::Bool(b) => Some(b),
            _ => None,
        };
        let opt_str = |i: usize| match &f[i] {
            gojson::Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let req = super::lifecycle::UpdateServer {
            is_community: opt_bool(0),
            name: opt_str(1),
            invite_required: opt_bool(2),
            e2ee_enabled: opt_bool(3),
            afk_timeout_minutes: f[4].int(),
            livekit_url: opt_str(5),
            livekit_key: opt_str(6),
            livekit_secret: opt_str(7),
        };
        respond(
            &ctx.request_id,
            app.servers.update_server(&ctx.server_id, req).await,
        )
    })
}

/// POST /api/servers.
pub fn create_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let spec = [
            ("name", Kind::Str),
            ("host_type", Kind::Str),
            ("livekit_url", Kind::Str),
            ("livekit_key", Kind::Str),
            ("livekit_secret", Kind::Str),
        ];
        let (f, decoded) = gojson::decode(&body, &spec);
        if decoded.is_err() {
            return invalid_body();
        }
        let req = super::lifecycle::CreateServer {
            name: f[0].string(),
            host_type: f[1].string(),
            livekit_url: f[2].string(),
            livekit_key: f[3].string(),
            livekit_secret: f[4].string(),
        };
        match app.servers.create_server(&user, req).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/join.
pub fn join_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match member_actor(&ctx, "user not found in context") {
            Ok(a) => a,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("invite_code", Kind::Str)]);
        if decoded.is_err() {
            return invalid_body();
        }
        respond(
            &ctx.request_id,
            app.servers.join_server(&user, &f[0].string()).await,
        )
    })
}
