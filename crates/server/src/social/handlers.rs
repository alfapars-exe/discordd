//! handlers/friendship.go and handlers/block.go.

use super::SocialResult;
use crate::auth::handlers::{body_limit, query_get, read_body, with_retry_after};
use crate::gojson::{self, Kind};
use crate::goresp::{self, error_code, error_message};
use crate::ratelimit::format_retry_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// The user the auth gate set, else ErrorWithMessage(401).
fn actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

/// friendshipAccountMatches / blockAccountMatches: an empty expected id passes.
fn account_matches(ctx: &Ctx, user: &str, message: &str, code: &str) -> Result<(), Response<Body>> {
    let expected = query_get(ctx.request.uri().query(), "expected_user_id");
    if !expected.is_empty() && expected != user {
        return Err(error_code(StatusCode::CONFLICT, message, code));
    }
    Ok(())
}

fn friendship_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    let user = actor(ctx)?;
    account_matches(
        ctx,
        &user,
        "friendship account changed",
        "FRIENDSHIP_ACCOUNT_MISMATCH",
    )?;
    Ok(user)
}

fn block_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    let user = actor(ctx)?;
    account_matches(
        ctx,
        &user,
        "block account changed",
        "BLOCK_ACCOUNT_MISMATCH",
    )?;
    Ok(user)
}

/// The shared SocialAction limiter.
fn social_limited(app: &App, user: &str, what: &str) -> Option<Response<Body>> {
    if app.social.limiter.allow(user) {
        return None;
    }
    let retry = app.social.limiter.cooldown_seconds(user);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many {what} requests, please wait {}",
                format_retry_message(retry)
            ),
        ),
        retry,
    ))
}

fn respond(request_id: &str, status: StatusCode, result: SocialResult<String>) -> Response<Body> {
    match result {
        Ok(json) => goresp::success(status, &json),
        Err(e) => goresp::error(&e, request_id),
    }
}

fn message(request_id: &str, result: SocialResult<()>, text: &str) -> Response<Body> {
    respond(
        request_id,
        StatusCode::OK,
        result.map(|()| goresp::Obj::new().str("message", text).finish()),
    )
}

/// w.WriteHeader(http.StatusNoContent), or the error.
fn no_content(request_id: &str, result: SocialResult<()>) -> Response<Body> {
    match result {
        Ok(()) => {
            let mut res = Response::new(Body::empty());
            *res.status_mut() = StatusCode::NO_CONTENT;
            res
        }
        Err(e) => goresp::error(&e, request_id),
    }
}

/// The path value, else ErrorWithMessage(400, required).
fn path_value(ctx: &Ctx, required: &str) -> Result<String, Response<Body>> {
    match ctx.params.first() {
        Some(v) if !v.is_empty() => Ok(v.clone()),
        _ => Err(error_message(StatusCode::BAD_REQUEST, required)),
    }
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(res) => return res,
        }
    };
}

pub fn list_friends(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(friendship_actor(&ctx));
        respond(
            &ctx.request_id,
            StatusCode::OK,
            app.social.list_friends(&user).await,
        )
    })
}

pub fn list_requests(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(friendship_actor(&ctx));
        respond(
            &ctx.request_id,
            StatusCode::OK,
            app.social.list_requests(&user).await,
        )
    })
}

pub fn send_request(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(friendship_actor(&ctx));
        if let Some(res) = social_limited(&app, &user, "friend") {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("username", Kind::Str)]);
        if decoded.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let result = app.social.send_request(&user, &f[0].string()).await;
        respond(&ctx.request_id, StatusCode::CREATED, result)
    })
}

pub fn accept_request(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let id = tri!(path_value(&ctx, "request id is required"));
        tri!(account_matches(
            &ctx,
            &user,
            "friendship account changed",
            "FRIENDSHIP_ACCOUNT_MISMATCH"
        ));
        respond(
            &ctx.request_id,
            StatusCode::OK,
            app.social.accept_request(&user, &id).await,
        )
    })
}

pub fn decline_request(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let id = tri!(path_value(&ctx, "request id is required"));
        tri!(account_matches(
            &ctx,
            &user,
            "friendship account changed",
            "FRIENDSHIP_ACCOUNT_MISMATCH"
        ));
        message(
            &ctx.request_id,
            app.social.decline_request(&user, &id).await,
            "request declined",
        )
    })
}

pub fn remove_friend(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let target = tri!(path_value(&ctx, "user id is required"));
        tri!(account_matches(
            &ctx,
            &user,
            "friendship account changed",
            "FRIENDSHIP_ACCOUNT_MISMATCH"
        ));
        message(
            &ctx.request_id,
            app.social.remove_friend(&user, &target).await,
            "friend removed",
        )
    })
}

pub fn list_blocked(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(block_actor(&ctx));
        respond(
            &ctx.request_id,
            StatusCode::OK,
            app.social.list_blocked(&user).await,
        )
    })
}

pub fn block_user(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(block_actor(&ctx));
        if let Some(res) = social_limited(&app, &user, "block") {
            return res;
        }
        let target = tri!(path_value(&ctx, "userId is required"));
        no_content(&ctx.request_id, app.social.block(&user, &target).await)
    })
}

pub fn unblock_user(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(block_actor(&ctx));
        let target = tri!(path_value(&ctx, "userId is required"));
        no_content(&ctx.request_id, app.social.unblock(&user, &target).await)
    })
}
