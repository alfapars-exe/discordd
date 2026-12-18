//! handlers/user_note.go, preferences.go and download_prompt.go.

use super::{UsersResult, prefs};
use crate::auth::handlers::{body_limit, query_get, read_body};
use crate::gojson::{self, Kind, Scan};
use crate::goresp::{self, error_code, error_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(res) => return res,
        }
    };
}

/// The user the auth gate set, else ErrorWithMessage(401).
fn actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn respond(request_id: &str, result: UsersResult<String>) -> Response<Body> {
    match result {
        Ok(json) => goresp::success(StatusCode::OK, &json),
        Err(e) => goresp::error(&e, request_id),
    }
}

fn path_param(ctx: &Ctx) -> String {
    ctx.params.first().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------- download prompt

fn dismiss(app: Arc<App>, ctx: Ctx, welcome: bool) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let result = app
            .users
            .dismiss(&user, welcome)
            .await
            .map(|()| goresp::Obj::new().str("message", "dismissed").finish());
        respond(&ctx.request_id, result)
    })
}

pub fn dismiss_download_prompt(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    dismiss(app, ctx, false)
}

pub fn dismiss_welcome(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    dismiss(app, ctx, true)
}

// ---------------------------------------------------------------- notes

pub fn get_note(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let target = path_param(&ctx);
        let user = tri!(actor(&ctx));
        let result = app.users.get_note(&user, &target).await;
        respond(&ctx.request_id, result)
    })
}

pub fn set_note(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let target = path_param(&ctx);
        let user = tri!(actor(&ctx));
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("note", Kind::Str)]);
        if decoded.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let result = app.users.set_note(&user, &target, &f[0].string()).await;
        respond(&ctx.request_id, result)
    })
}

// ---------------------------------------------------------------- preferences

/// preferencesAccountMatches: an empty expected id passes.
fn preferences_account(user: &str, expected: &str) -> Result<(), Response<Body>> {
    if !expected.is_empty() && expected != user {
        return Err(error_code(
            StatusCode::CONFLICT,
            "preferences account changed",
            "PREFERENCES_ACCOUNT_MISMATCH",
        ));
    }
    Ok(())
}

pub fn get_preferences(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let expected = query_get(ctx.request.uri().query(), "expected_user_id");
        tri!(preferences_account(&user, &expected));
        let result = app.users.get_preferences(&user).await;
        respond(&ctx.request_id, result)
    })
}

/// The MaxBytesReader bound: the patch limit plus the envelope.
const PREFERENCES_BODY_LIMIT: usize = prefs::MAX_PATCH_BYTES + 1024;

/// The two json.Decoder reads of Update over a MaxBytesReader: the request
/// value's end, or the response for a body Go refuses. A read past the limit
/// fails with *http.MaxBytesError (413) only when the decoder still needs
/// input there; a syntax error before it is a plain 400.
fn preferences_envelope(raw: &[u8]) -> Result<usize, Response<Body>> {
    let over = raw.len() > PREFERENCES_BODY_LIMIT;
    let cut = &raw[..raw.len().min(PREFERENCES_BODY_LIMIT)];
    let too_large = || {
        error_code(
            StatusCode::PAYLOAD_TOO_LARGE,
            "preferences request too large",
            "PAYLOAD_TOO_LARGE",
        )
    };
    let invalid = || error_message(StatusCode::BAD_REQUEST, "invalid request body");
    // A number that touches the limit is unfinished: the decoder reads on.
    let open_number = |end: usize| over && end == cut.len() && cut[end - 1].is_ascii_digit();
    let end = match gojson::scan_first(cut) {
        Scan::Complete(e) if open_number(e) => return Err(too_large()),
        Scan::Complete(e) => e,
        Scan::Syntax => return Err(invalid()),
        Scan::Empty | Scan::Incomplete => return Err(if over { too_large() } else { invalid() }),
    };
    let (_, decoded) = gojson::decode(&cut[..end], &[("expected_user_id", Kind::Str)]);
    if decoded.is_err() {
        return Err(invalid());
    }
    // The second Decode must be io.EOF.
    match gojson::scan_first(&cut[end..]) {
        Scan::Empty if !over => Ok(end),
        Scan::Complete(e) if open_number(end + e) => Err(too_large()),
        Scan::Empty | Scan::Incomplete if over => Err(too_large()),
        _ => Err(invalid()),
    }
}

pub fn update_preferences(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = tri!(actor(&ctx));
        let limit = body_limit(&ctx).min(PREFERENCES_BODY_LIMIT + 1);
        let raw = read_body(&mut ctx, limit).await;
        let end = tri!(preferences_envelope(&raw));
        let value = &raw[..end];
        let (f, _) = gojson::decode(value, &[("expected_user_id", Kind::Str)]);
        tri!(preferences_account(&user, &f[0].string()));
        // Data is a json.RawMessage: the last member whose key matches.
        let data = gojson::object_spans(value)
            .and_then(|members| {
                members
                    .into_iter()
                    .rfind(|(k, _)| gojson::fold(k) == "data")
            })
            .map(|(_, r)| value[r].to_vec())
            .unwrap_or_default();
        if !prefs::validate(&data) {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid preferences data",
                "VALIDATION_FAILED",
            );
        }
        let result = app.users.update_preferences(&user, &data).await;
        respond(&ctx.request_id, result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(body: &[u8]) -> u16 {
        match preferences_envelope(body) {
            Ok(_) => 200,
            Err(res) => res.status().as_u16(),
        }
    }

    #[test]
    fn envelope_like_go() {
        let pad = |n: usize| " ".repeat(n);
        assert_eq!(status(b"{\"data\":{}}"), 200);
        assert_eq!(status(b"{\"data\":{}} \n"), 200);
        assert_eq!(status(b""), 400);
        assert_eq!(status(b"{"), 400);
        assert_eq!(status(b"{\"data\":{}}x"), 400);
        assert_eq!(status(b"{\"data\":{}}{}"), 400);
        assert_eq!(status(b"[]"), 400);
        assert_eq!(status(b"{\"expected_user_id\":5}"), 400);
        // Past the limit.
        let big = format!("{{\"data\":{{}}}}{}", pad(PREFERENCES_BODY_LIMIT));
        assert_eq!(status(big.as_bytes()), 413);
        let big = format!("{}{{\"data\":{{}}}}", pad(PREFERENCES_BODY_LIMIT));
        assert_eq!(status(big.as_bytes()), 413);
        let big = format!("{{\"data\":{{}}}}x{}", pad(PREFERENCES_BODY_LIMIT));
        assert_eq!(status(big.as_bytes()), 400);
        let big = format!("{{x{}", pad(PREFERENCES_BODY_LIMIT));
        assert_eq!(status(big.as_bytes()), 400);
        let exact = format!("{{\"data\":{{}}}}{}", pad(PREFERENCES_BODY_LIMIT - 11));
        assert_eq!(exact.len(), PREFERENCES_BODY_LIMIT);
        assert_eq!(status(exact.as_bytes()), 200);
    }
}
