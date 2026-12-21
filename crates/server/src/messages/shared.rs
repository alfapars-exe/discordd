//! Helpers the reaction, pin, read-state and thread handlers share.

use super::internal;
use crate::auth::handlers::{body_limit, read_body};
use crate::gojson::{self, Field, Kind};
use crate::goresp::{GoError, Obj, Sentinel, error_message};
use crate::servers::overrides::resolve_channel;
use crate::web::Ctx;
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::PgConnection;

pub fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

pub fn user_id(ctx: &Ctx) -> Option<String> {
    ctx.user.as_ref().map(|u| u.id.clone())
}

pub fn no_user() -> Response<Body> {
    error_message(StatusCode::UNAUTHORIZED, "user not found in context")
}

/// `{"message": text}` as pkg.JSON writes map[string]string.
pub fn message_json(text: &str) -> String {
    Obj::new().str("message", text).finish()
}

/// json.NewDecoder(r.Body).Decode(&req): None is any decode error.
pub async fn decode_body(ctx: &mut Ctx, spec: &[(&str, Kind)]) -> Option<Vec<Field>> {
    let limit = body_limit(ctx);
    let body = read_body(ctx, limit).await;
    let (f, decoded) = gojson::decode(&body, spec);
    decoded.ok().map(|()| f)
}

/// strings.TrimSpace.
pub fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

/// An error of channelPermService.ResolveChannelPermissions as Go wraps it
/// ("failed to get channel for permission resolution: %w"), behind the
/// caller's own prefix: a missing channel or thread parent keeps
/// pkg.ErrNotFound in the chain (404), anything else is a 500.
pub fn resolve_error(prefix: &str, e: &str) -> GoError {
    if e == "not found" || e == "failed to get parent channel: not found" {
        GoError::chain(
            Sentinel::NotFound,
            format!("{prefix}failed to get channel for permission resolution: {e}"),
        )
    } else {
        internal(prefix.trim_end_matches(": "), e)
    }
}

/// ResolveChannelPermissions with resolve_error's mapping.
pub async fn channel_perms(
    conn: &mut PgConnection,
    prefix: &str,
    user: &str,
    channel: &str,
) -> Result<i64, GoError> {
    resolve_channel(conn, user, channel)
        .await
        .map_err(|e| resolve_error(prefix, &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_channels_keep_not_found() {
        let e = resolve_error("", "not found");
        assert_eq!(e.sentinel, Sentinel::NotFound);
        assert_eq!(
            e.message(),
            "failed to get channel for permission resolution: not found"
        );
        let e = resolve_error(
            "failed to resolve channel permissions: ",
            "failed to get parent channel: not found",
        );
        assert_eq!(
            e.message(),
            "failed to resolve channel permissions: failed to get channel for permission resolution: failed to get parent channel: not found"
        );
        assert_eq!(resolve_error("", "boom").sentinel, Sentinel::Internal);
    }
}
