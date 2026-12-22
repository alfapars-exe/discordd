//! handlers/auth.go, auth_sessions.go and mfa.go: the auth and account-security endpoints.

use super::{AuthError, Meta, Tokens, validate::NewUser};
use crate::cookies;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Sentinel, error_code, error_message};
use crate::ratelimit::{LoginRateLimiter, format_retry_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use futures_util::StreamExt;
use std::sync::Arc;

const CLIENT_HINT_HEADER: &str = "x-hichat-client";
/// middleware.MaxRequestBodyBytes, applied by BodyLimit to non-multipart bodies.
const MAX_REQUEST_BODY: usize = 8 << 20;
const MAX_REFRESH_BODY: usize = 64 * 1024;
const MAX_LOGOUT_ALL_BODY: usize = 8192;

fn header_first<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a [u8]> {
    headers.get(name).map(|v| v.as_bytes())
}

/// r.Header.Get(name) as Go sees it: the first value, "" when absent.
fn header_text(headers: &HeaderMap, name: &str) -> String {
    header_first(headers, name)
        .map(gojson::go_lossy)
        .unwrap_or_default()
}

/// Reads at most `limit` bytes, as a MaxBytesReader would hand them to the
/// JSON decoder; anything past the limit is cut off (so an unfinished value
/// fails to decode, like Go's read error).
pub(crate) async fn read_body(ctx: &mut Ctx, limit: usize) -> Vec<u8> {
    let body = std::mem::replace(ctx.request.body_mut(), Body::empty());
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = limit.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() >= limit {
            break;
        }
    }
    out
}

pub(crate) fn body_limit(ctx: &Ctx) -> usize {
    let multipart = header_first(ctx.request.headers(), "content-type")
        .is_some_and(|v| v.starts_with(b"multipart/"));
    if multipart {
        usize::MAX
    } else {
        MAX_REQUEST_BODY
    }
}

/// ratelimit.ExtractIP for this request.
pub fn client_ip(app: &App, ctx: &Ctx) -> String {
    let peer = ctx
        .request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let headers = ctx.request.headers();
    let xff = header_first(headers, "x-forwarded-for").map(gojson::go_lossy);
    let xri = header_first(headers, "x-real-ip").map(gojson::go_lossy);
    crate::ratelimit::extract_ip(
        peer,
        xff.as_deref(),
        xri.as_deref(),
        &app.auth.trusted_proxies,
    )
}

pub(crate) fn with_retry_after(mut res: Response<Body>, seconds: u64) -> Response<Body> {
    if let Ok(v) = HeaderValue::from_str(&seconds.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

/// A limiter refusal in the handler's own words.
fn limited(limiter: &LoginRateLimiter, ip: &str, what: &str) -> Option<Response<Body>> {
    if limiter.allow(ip) {
        return None;
    }
    let retry = limiter.retry_after_seconds(ip);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many {what} attempts, please try again in {}",
                format_retry_message(retry)
            ),
        ),
        retry,
    ))
}

/// middleware.RateLimitByIP.
pub fn rate_limit_by_ip(limiter: &LoginRateLimiter, ip: &str) -> Option<Response<Body>> {
    if limiter.allow(ip) {
        return None;
    }
    let retry = limiter.retry_after_seconds(ip);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded, please slow down",
        ),
        retry,
    ))
}

/// writeMFAError, the Login/Refresh special cases, then pkg.Error.
pub(crate) fn auth_error(err: AuthError, ctx: &Ctx) -> Response<Body> {
    match err {
        AuthError::Go(e) => goresp::error(&e, &ctx.request_id),
        AuthError::RefreshSuperseded => error_code(
            StatusCode::CONFLICT,
            "refresh superseded by another request; retry with the current cookie",
            "REFRESH_SUPERSEDED",
        ),
        AuthError::SessionMismatch => error_code(
            StatusCode::CONFLICT,
            "session changed; sign in again",
            "SESSION_MISMATCH",
        ),
        AuthError::AccountMismatch => error_code(
            StatusCode::CONFLICT,
            "account changed; sign in again",
            "ACCOUNT_MISMATCH",
        ),
        AuthError::AccountDisabled => error_code(
            StatusCode::FORBIDDEN,
            "account is disabled; explicitly restore it to sign in",
            "ACCOUNT_DISABLED",
        ),
        AuthError::MfaRequired => error_code(
            StatusCode::UNAUTHORIZED,
            "verification code required",
            "MFA_REQUIRED",
        ),
        AuthError::MfaInvalid => error_code(
            StatusCode::UNAUTHORIZED,
            "invalid or already used verification code",
            "MFA_INVALID",
        ),
        AuthError::MfaRateLimited => with_retry_after(
            error_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too many security attempts; try again later",
                "MFA_RATE_LIMITED",
            ),
            300,
        ),
        AuthError::DeletionOwnsServers => error_code(
            StatusCode::CONFLICT,
            "transfer owned servers first",
            "ACCOUNT_OWNS_SERVERS",
        ),
        AuthError::DeletionOwnsBots => error_code(
            StatusCode::CONFLICT,
            "transfer or remove applications first",
            "ACCOUNT_OWNS_APPLICATIONS",
        ),
        AuthError::DeletionAdmin => error_code(
            StatusCode::CONFLICT,
            "hand off platform administration first",
            "ACCOUNT_IS_PLATFORM_ADMIN",
        ),
        AuthError::NotPorted(what) => error_message(
            StatusCode::NOT_IMPLEMENTED,
            &format!("not implemented in the Rust server yet: {what}"),
        ),
    }
}

fn meta(ctx: &Ctx) -> Meta {
    let headers = ctx.request.headers();
    Meta::new(
        &header_text(headers, CLIENT_HINT_HEADER),
        header_first(headers, "user-agent").unwrap_or(b""),
    )
}

/// setRefreshCookie, issueMediaCookie and pkg.JSON(status, tokens).
fn token_response(app: &App, ctx: &Ctx, status: StatusCode, tokens: &Tokens) -> Response<Body> {
    let hint = header_first(ctx.request.headers(), CLIENT_HINT_HEADER).map(gojson::go_lossy);
    let mut res = goresp::success(status, &tokens.to_json());
    let h = res.headers_mut();
    let refresh = cookies::set_refresh(&tokens.refresh_token, hint.as_deref());
    let media = cookies::set_media(&app.auth.media_token(&tokens.user.id, &tokens.session_id));
    for line in [refresh, media] {
        if let Ok(v) = HeaderValue::from_str(&line) {
            h.append(header::SET_COOKIE, v);
        }
    }
    res
}

fn append_cookies(res: &mut Response<Body>, lines: impl IntoIterator<Item = String>) {
    for line in lines {
        if let Ok(v) = HeaderValue::from_str(&line) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
}

/// r.Cookie(name).Value: the first well-formed cookie of that name.
fn request_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for line in headers.get_all(header::COOKIE) {
        let Ok(line) = line.to_str() else { continue };
        for part in line.split(';') {
            let part = part.trim_matches([' ', '\t', '\n', '\r']);
            if part.is_empty() {
                continue;
            }
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            if key != name {
                continue;
            }
            let value = if value.len() > 1 && value.starts_with('"') && value.ends_with('"') {
                &value[1..value.len() - 1]
            } else {
                value
            };
            if value
                .bytes()
                .all(|b| (0x20..0x7f).contains(&b) && !matches!(b, b'"' | b';' | b'\\'))
            {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// extractRefreshToken: the cookie only for clients that name themselves.
fn extract_refresh_token(headers: &HeaderMap, body_token: String) -> String {
    if !header_text(headers, CLIENT_HINT_HEADER).is_empty()
        && let Some(v) = request_cookie(headers, cookies::REFRESH_COOKIE).filter(|v| !v.is_empty())
    {
        return v;
    }
    body_token
}

pub fn register(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if let Some(res) = limited(&app.auth.register_limiter, &ip, "registration") {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("username", Kind::Str),
                ("password", Kind::Str),
                ("display_name", Kind::Str),
                ("email", Kind::Str),
                ("invite_code", Kind::Str),
            ],
        );
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let req = NewUser {
            username: f[0].string(),
            password: f[1].string(),
            display_name: f[2].string(),
            email: f[3].string(),
        };
        match app.auth.register(&meta(&ctx), req).await {
            Ok(tokens) => token_response(&app, &ctx, StatusCode::CREATED, &tokens),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn login(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if let Some(res) = limited(&app.auth.login_limiter, &ip, "login") {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("username", Kind::Str),
                ("password", Kind::Str),
                ("mfa_code", Kind::Str),
                ("reactivate", Kind::Bool),
            ],
        );
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let result = app
            .auth
            .login(
                &meta(&ctx),
                &f[0].string(),
                &f[1].string(),
                &f[2].string(),
                f[3].boolean(),
            )
            .await;
        match result {
            Ok(tokens) => {
                app.auth.login_limiter.reset(&ip);
                token_response(&app, &ctx, StatusCode::OK, &tokens)
            }
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn refresh(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx).min(MAX_REFRESH_BODY);
        let body = read_body(&mut ctx, limit).await;
        let (f, _) = gojson::decode(
            &body,
            &[
                ("refresh_token", Kind::Str),
                ("expected_user_id", Kind::Str),
                ("expected_session_id", Kind::Str),
            ],
        );
        let token = extract_refresh_token(ctx.request.headers(), f[0].string());
        if token.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "refresh_token is required");
        }
        let result = app
            .auth
            .refresh(&meta(&ctx), &token, &f[1].string(), &f[2].string())
            .await;
        match result {
            Ok(tokens) => token_response(&app, &ctx, StatusCode::OK, &tokens),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn logout(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, _) = gojson::decode(
            &body,
            &[
                ("refresh_token", Kind::Str),
                ("expected_user_id", Kind::Str),
            ],
        );
        let expected = f[1].string();
        if let Some(user) = &ctx.user
            && !ctx.session_id.is_empty()
        {
            if !expected.is_empty() && expected != user.id {
                return auth_error(AuthError::AccountMismatch, &ctx);
            }
            if let Err(e) = app.auth.end_session(&user.id, &ctx.session_id).await {
                return auth_error(e, &ctx);
            }
            return goresp::success(StatusCode::OK, "{\"session_ended\":true}");
        }
        let token = extract_refresh_token(ctx.request.headers(), f[0].string());
        if !token.is_empty()
            && let Err(e) = app.auth.logout_refresh(&token, &expected).await
        {
            if matches!(e, AuthError::AccountMismatch) {
                return error_code(
                    StatusCode::CONFLICT,
                    "account changed; local session signed out",
                    "ACCOUNT_MISMATCH",
                );
            }
            let mut res = auth_error(e, &ctx);
            append_cookies(&mut res, cleared_cookies());
            return res;
        }
        let mut res = goresp::success(StatusCode::OK, "{\"message\":\"logged out\"}");
        append_cookies(&mut res, cleared_cookies());
        res
    })
}

/// clearRefreshCookie then clearMediaCookie.
fn cleared_cookies() -> Vec<String> {
    let mut lines: Vec<String> = cookies::clear_refresh().into();
    lines.push(cookies::clear_media());
    lines
}

/// AuthService.LogoutAllDevices: revokeAllSessions (best effort: a failure
/// is logged and the status update still runs), then UpdateStatus(offline),
/// which stamps last_seen_at and reports a missing row as not found.
async fn logout_all_devices(app: &App, user_id: &str) -> Result<(), AuthError> {
    match super::repo::revoke_all(&app.auth.pool, user_id, super::now_unix()).await {
        Ok(()) => {
            // afterBoundSessionRevocation: user cache, gateway sockets and
            // (inside disconnect_user) the voice sessions.
            crate::permcache::invalidate_user(user_id);
            crate::hub::publish::disconnect_user(user_id);
        }
        Err(e) => {
            eprintln!("WARN failed to revoke logical sessions: {e}");
            crate::logx::Rec::warn("auth", "failed to revoke logical sessions")
                .str("user_id", user_id)
                .forward();
        }
    }
    let done =
        sqlx::query("UPDATE users SET status = $1, last_seen_at = CURRENT_TIMESTAMP WHERE id = $2")
            .bind("offline")
            .bind(user_id)
            .execute(&app.auth.pool)
            .await
            .map_err(|e| {
                AuthError::Go(GoError::chain(
                    Sentinel::Internal,
                    format!(
                        "failed to update status: failed to update user status: {}",
                        crate::logx::err_text(&e)
                    ),
                ))
            })?;
    if done.rows_affected() == 0 {
        return Err(AuthError::Go(GoError::chain(
            Sentinel::NotFound,
            "failed to update status: not found",
        )));
    }
    Ok(())
}

pub fn logout_all(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        if ctx.session_id.is_empty() {
            // No bound session: a bot token (the bot branch of the auth gate
            // sets the user only). Go skips the verified branch, never reads
            // the body and runs LogoutAllDevices.
            return match logout_all_devices(&app, &user_id).await {
                Ok(()) => {
                    let mut res = goresp::success(
                        StatusCode::OK,
                        "{\"message\":\"logged out from all devices\"}",
                    );
                    append_cookies(&mut res, cleared_cookies());
                    res
                }
                Err(e) => auth_error(e, &ctx),
            };
        }
        let limit = body_limit(&ctx).min(MAX_LOGOUT_ALL_BODY);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("expected_user_id", Kind::Str),
                ("password", Kind::Str),
                ("code", Kind::Str),
            ],
        );
        if err.is_err() {
            return error_code(
                StatusCode::BAD_REQUEST,
                "password verification required",
                "VALIDATION_FAILED",
            );
        }
        if f[0].string() != user_id {
            return auth_error(AuthError::AccountMismatch, &ctx);
        }
        let result = app
            .auth
            .revoke_all_verified(&user_id, &ctx.session_id, &f[1].string(), &f[2].string())
            .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"all_sessions_ended\":true}"),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn me(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        match &ctx.user {
            Some(user) => goresp::success(StatusCode::OK, &user.to_json()),
            None => error_message(StatusCode::UNAUTHORIZED, "user not found in context"),
        }
    })
}

// ---------------------------------------------------------------- account security
// handlers/auth_sessions.go, handlers/mfa.go and the password/e-mail handlers
// of handlers/auth.go.

const MAX_SECURITY_BODY: usize = 8192;

/// A limiter refusal with a handler-specific message prefix.
fn limited_with(limiter: &LoginRateLimiter, ip: &str, prefix: &str) -> Option<Response<Body>> {
    if limiter.allow(ip) {
        return None;
    }
    let retry = limiter.retry_after_seconds(ip);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("{prefix}{}", format_retry_message(retry)),
        ),
        retry,
    ))
}

/// url.QueryUnescape: None for a malformed escape.
pub(crate) fn query_unescape(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = |c: u8| (c as char).to_digit(16);
                let hi = b.get(i + 1).copied().and_then(hex)?;
                let lo = b.get(i + 2).copied().and_then(hex)?;
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// r.URL.Query()[key]: every value of `key`, as raw bytes, in order.
pub(crate) fn query_all(raw: Option<&str>, key: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for pair in raw.unwrap_or("").split('&') {
        if pair.contains(';') || pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (query_unescape(k), query_unescape(v)) else {
            continue;
        };
        if k == key.as_bytes() {
            out.push(v);
        }
    }
    out
}

/// r.URL.Query().Get(key) where the value is only ever ranged over or
/// written as JSON, both of which read a byte that is not UTF-8 as U+FFFD.
pub(crate) fn query_get(raw: Option<&str>, key: &str) -> String {
    gojson::go_lossy(&query_get_bytes(raw, key))
}

/// r.URL.Query().Get(key): url.ParseQuery skips pairs with ';' or a bad
/// escape and keeps the rest; the first value wins. The value is the Go
/// string's bytes: an escape such as %ff leaves a byte that is not UTF-8,
/// which %q and a comparison see as it is.
pub(crate) fn query_get_bytes(raw: Option<&str>, key: &str) -> Vec<u8> {
    for pair in raw.unwrap_or("").split('&') {
        if pair.contains(';') || pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (query_unescape(k), query_unescape(v)) else {
            continue;
        };
        if k == key.as_bytes() {
            return v;
        }
    }
    Vec::new()
}

pub(crate) fn no_store(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub(crate) fn go_error(ctx: &Ctx, sentinel: goresp::Sentinel) -> Response<Body> {
    goresp::error(&goresp::GoError::bare(sentinel), &ctx.request_id)
}

/// sessionActor: the user, or the refusal.
pub(crate) fn session_actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    let Some(user) = &ctx.user else {
        return Err(go_error(ctx, goresp::Sentinel::Unauthorized));
    };
    if user.is_bot {
        return Err(go_error(ctx, goresp::Sentinel::Forbidden));
    }
    if ctx.session_id.is_empty() {
        return Err(error_code(
            StatusCode::UNAUTHORIZED,
            "session upgrade required; refresh your sign-in",
            "SESSION_UPGRADE_REQUIRED",
        ));
    }
    Ok(user.id.clone())
}

fn expected_user_query(ctx: &Ctx) -> String {
    query_get(ctx.request.uri().query(), "expected_user_id")
}

pub fn list_sessions(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        if expected_user_query(&ctx) != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let sid = ctx.session_id.clone();
        no_store(match app.auth.list_sessions(&user_id, &sid).await {
            Ok(list) => {
                goresp::success(StatusCode::OK, &super::account::sessions_json(&list, &sid))
            }
            Err(e) => auth_error(e, &ctx),
        })
    })
}

pub fn revoke_session(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        let limit = body_limit(&ctx).min(MAX_SECURITY_BODY);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("expected_user_id", Kind::Str),
                ("password", Kind::Str),
                ("code", Kind::Str),
            ],
        );
        if err.is_err() {
            return no_store(error_code(
                StatusCode::BAD_REQUEST,
                "invalid request body",
                "VALIDATION_FAILED",
            ));
        }
        if f[0].string() != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let target = ctx.params.first().cloned().unwrap_or_default();
        let (password, code) = (f[1].string(), f[2].string());
        let result = if target == "others" {
            app.auth
                .revoke_other_sessions(&user_id, &ctx.session_id, &password, &code)
                .await
        } else {
            app.auth
                .revoke_session(&user_id, &ctx.session_id, &target, &password, &code)
                .await
                .map(|()| 1)
        };
        no_store(match result {
            Ok(count) => goresp::success(
                StatusCode::OK,
                &goresp::Obj::new()
                    .bool("current_revoked", target == ctx.session_id)
                    .raw("revoked_count", &count.to_string())
                    .finish(),
            ),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

const CREDENTIAL_MISMATCH: &str = "account changed; sign in again before changing credentials";

pub fn change_password(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("expected_user_id", Kind::Str),
                ("current_password", Kind::Str),
                ("new_password", Kind::Str),
            ],
        );
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let expected = f[0].string();
        if !expected.is_empty() && expected != user_id {
            return error_code(
                StatusCode::CONFLICT,
                CREDENTIAL_MISMATCH,
                "ACCOUNT_MISMATCH",
            );
        }
        let (current, new) = (f[1].string(), f[2].string());
        if new.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "new_password is required");
        }
        if current.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "current_password is required");
        }
        match app.auth.change_password(&user_id, &current, &new).await {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"password changed\"}"),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn change_email(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("expected_user_id", Kind::Str),
                ("password", Kind::Str),
                ("new_email", Kind::Str),
            ],
        );
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let expected = f[0].string();
        if !expected.is_empty() && expected != user_id {
            return error_code(
                StatusCode::CONFLICT,
                CREDENTIAL_MISMATCH,
                "ACCOUNT_MISMATCH",
            );
        }
        // ChangeEmailRequest.Validate trims new_email in place.
        let password = f[1].string();
        let new_email = f[2].string().trim().to_string();
        if password.is_empty()
            || (!new_email.is_empty() && !super::validate::email_matches(&new_email))
        {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid password or email",
                "VALIDATION_FAILED",
            );
        }
        match app.auth.change_email(&user_id, &password, &new_email).await {
            Ok(()) => goresp::success(
                StatusCode::OK,
                &goresp::Obj::new()
                    .opt_str("email", Some(new_email.as_str()).filter(|e| !e.is_empty()))
                    .str("message", "email updated")
                    .finish(),
            ),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn forgot_password(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if let Some(res) = limited_with(
            &app.auth.forgot_password_limiter,
            &ip,
            "too many requests, please try again in ",
        ) {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(&body, &[("identifier", Kind::Str)]);
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        if f[0].string().trim().is_empty() {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid username or email",
                "VALIDATION_FAILED",
            );
        }
        match app.auth.forgot_password() {
            Ok(()) => goresp::success(
                StatusCode::OK,
                "{\"message\":\"if the account exists, a reset link has been sent\"}",
            ),
            // The provider is configured: the rest of ForgotPassword
            // (src/email/recovery.rs); its failures still answer 200.
            Err(AuthError::NotPorted(_)) => {
                if app.email.forgot_password(&f[0].string()).await.is_err() {
                    eprintln!(
                        "ERROR auth AUTH_RECOVERY_FAILED password recovery attempt could not complete"
                    );
                    crate::logx::diagnostic_error(
                        200,
                        "AUTH_RECOVERY_FAILED",
                        "internal",
                        "password recovery attempt could not complete",
                    );
                }
                goresp::success(
                    StatusCode::OK,
                    "{\"message\":\"if the account exists, a reset link has been sent\"}",
                )
            }
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn reset_password(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if let Some(res) = limited_with(
            &app.auth.reset_password_limiter,
            &ip,
            "too many attempts, please try again in ",
        ) {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(&body, &[("token", Kind::Str), ("new_password", Kind::Str)]);
        if err.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let (token, new_password) = (f[0].string(), f[1].string());
        if token.is_empty()
            || new_password.is_empty()
            || super::validate::validate_new_password(&new_password).is_err()
        {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid reset token or password",
                "VALIDATION_FAILED",
            );
        }
        match app.auth.reset_password(&token, &new_password).await {
            Ok(()) => goresp::success(
                StatusCode::OK,
                "{\"message\":\"password has been reset successfully\"}",
            ),
            Err(e) => auth_error(e, &ctx),
        }
    })
}

pub fn mfa_status(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_store(go_error(&ctx, goresp::Sentinel::Unauthorized));
        };
        if expected_user_query(&ctx) != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        no_store(match app.auth.mfa_status(&user_id).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

pub fn mfa_action(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref() else {
            return no_store(go_error(&ctx, goresp::Sentinel::Unauthorized));
        };
        if user.is_bot {
            return no_store(go_error(&ctx, goresp::Sentinel::Forbidden));
        }
        let user_id = user.id.clone();
        let limit = body_limit(&ctx).min(MAX_SECURITY_BODY);
        let body = read_body(&mut ctx, limit).await;
        let (f, err) = gojson::decode(
            &body,
            &[
                ("expected_user_id", Kind::Str),
                ("password", Kind::Str),
                ("code", Kind::Str),
                ("setup_id", Kind::Str),
            ],
        );
        if err.is_err() {
            return no_store(error_code(
                StatusCode::BAD_REQUEST,
                "invalid request body",
                "VALIDATION_FAILED",
            ));
        }
        if f[0].string() != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let (password, code, setup_id) = (f[1].string(), f[2].string(), f[3].string());
        let auth = &app.auth;
        let action = ctx.params.first().cloned().unwrap_or_default();
        let result = match action.as_str() {
            "cancel" => auth
                .mfa_cancel(&user_id, &setup_id)
                .await
                .map(|()| "{\"cancelled\":true}".to_string()),
            "setup" => auth
                .mfa_begin(&user_id, &password)
                .await
                .map(|s| s.to_json()),
            "confirm" => auth
                .mfa_confirm(&user_id, &setup_id, &code)
                .await
                .map(|c| super::account::recovery_codes_json(&c)),
            "recovery" => auth
                .mfa_regenerate(&user_id, &password, &code)
                .await
                .map(|c| super::account::recovery_codes_json(&c)),
            "disable" => auth
                .mfa_disable(&user_id, &password, &code)
                .await
                .map(|()| "{\"enabled\":false}".to_string()),
            _ => return no_store(go_error(&ctx, goresp::Sentinel::NotFound)),
        };
        no_store(match result {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

// ---------------------------------------------------------------- account lifecycle
// handlers/account_status.go, account_deletion_status.go, account_lifecycle.go
// and account_anonymization.go.

/// strconv.Atoi: an optional sign, then decimal digits.
pub(crate) fn go_atoi(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// The shared `offset` query rule: 0..=100000, else pkg.ErrBadRequest.
fn status_offset(ctx: &Ctx) -> Result<i64, Response<Body>> {
    let raw = query_get(ctx.request.uri().query(), "offset");
    if raw.is_empty() {
        return Ok(0);
    }
    match go_atoi(&raw) {
        Some(n) if (0..=100_000).contains(&n) => Ok(n),
        _ => Err(go_error(ctx, goresp::Sentinel::BadRequest)),
    }
}

pub fn account_status(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref() else {
            return no_store(go_error(&ctx, goresp::Sentinel::Unauthorized));
        };
        if user.is_bot {
            return no_store(go_error(&ctx, goresp::Sentinel::Forbidden));
        }
        let user_id = user.id.clone();
        if expected_user_query(&ctx) != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let offset = match status_offset(&ctx) {
            Ok(n) => n,
            Err(res) => return no_store(res),
        };
        no_store(match app.auth.account_status(&user_id, offset).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

pub fn deletion_status(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        if expected_user_query(&ctx) != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let offset = match status_offset(&ctx) {
            Ok(n) => n,
            Err(res) => return no_store(res),
        };
        no_store(match app.auth.deletion_status(&user_id, offset).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

/// The confirmation body of disable and delete: MaxBytesReader(8192), one
/// Decode, then a second Decode that must be io.EOF.
pub(crate) async fn read_confirmation(
    ctx: &mut Ctx,
    spec: &[(&str, Kind)],
    strict: bool,
) -> Option<Vec<gojson::Field>> {
    let limit = body_limit(ctx).min(MAX_SECURITY_BODY);
    let body = read_body(ctx, limit.saturating_add(1)).await;
    if body.len() > limit {
        return None;
    }
    // The second Decode reads on to io.EOF: a body whose read failed
    // (the read deadline, a broken chunk) fails it.
    if crate::linger::body_failed(&ctx.request) {
        return None;
    }
    let (fields, ok) = gojson::decode_single(&body, spec, strict);
    ok.then_some(fields)
}

pub fn disable_account(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        let spec = [
            ("expected_user_id", Kind::Str),
            ("password", Kind::Str),
            ("code", Kind::Str),
            ("confirm", Kind::Bool),
        ];
        let Some(f) = read_confirmation(&mut ctx, &spec, false).await else {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        };
        if f[0].string() != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let password = f[1].string();
        if !f[3].boolean() || password.is_empty() {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        }
        let sid = ctx.session_id.clone();
        no_store(
            match app
                .auth
                .disable_account(&user_id, &sid, &password, &f[2].string())
                .await
            {
                Ok(()) => goresp::success(StatusCode::OK, "{\"disabled\":true}"),
                Err(e) => auth_error(e, &ctx),
            },
        )
    })
}

pub fn delete_account(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        let spec = [
            ("expected_user_id", Kind::Str),
            ("password", Kind::Str),
            ("code", Kind::Str),
            ("confirm", Kind::Bool),
            ("confirm_text", Kind::Str),
        ];
        let Some(f) = read_confirmation(&mut ctx, &spec, true).await else {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        };
        if f[0].string() != user_id {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let password = f[1].string();
        if !f[3].boolean() || f[4].string() != "DELETE" || password.is_empty() {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        }
        let sid = ctx.session_id.clone();
        no_store(
            match app
                .auth
                .delete_account(&user_id, &sid, &password, &f[2].string())
                .await
            {
                Ok(()) => goresp::success(
                    StatusCode::OK,
                    "{\"deleted\":true,\"personal_asset_cleanup\":\"queued\",\"shared_history\":\"retained\"}",
                ),
                Err(e) => auth_error(e, &ctx),
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_lookup_like_net_http() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; hichat_refresh=\"tok\"; hichat_refresh=two"),
        );
        assert_eq!(request_cookie(&h, "hichat_refresh").as_deref(), Some("tok"));
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static("hichat_refresh=a\\b"),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_static("hichat_refresh=ok"),
        );
        assert_eq!(request_cookie(&h, "hichat_refresh").as_deref(), Some("ok"));
        h.insert(CLIENT_HINT_HEADER, HeaderValue::from_static("web"));
        assert_eq!(extract_refresh_token(&h, "body".into()), "ok");
        h.remove(CLIENT_HINT_HEADER);
        assert_eq!(extract_refresh_token(&h, "body".into()), "body");
    }
}

// ---------------------------------------------------------------- e-mail verification

/// decodeVerificationBody's MaxBytesReader.
const MAX_VERIFICATION_BODY: usize = 4096;

/// decodeVerificationBody: one value under 4 KiB and nothing but whitespace
/// after it, else pkg.ErrBadRequest.
async fn verification_body(ctx: &mut Ctx, spec: &[(&str, Kind)]) -> Option<Vec<gojson::Field>> {
    let body = read_body(ctx, MAX_VERIFICATION_BODY + 1).await;
    // The second Decode reads on to io.EOF: a body whose read failed
    // (the read deadline, a broken chunk) fails it.
    if crate::linger::body_failed(&ctx.request) && body.len() <= MAX_VERIFICATION_BODY {
        return None;
    }
    decode_verification(&body, spec)
}

fn decode_verification(body: &[u8], spec: &[(&str, Kind)]) -> Option<Vec<gojson::Field>> {
    if body.len() > MAX_VERIFICATION_BODY {
        return None;
    }
    let (fields, ok) = gojson::decode_single(body, spec, false);
    ok.then_some(fields)
}

/// emailVerificationOwner: the caller, never a bot.
fn verification_owner(ctx: &Ctx) -> Result<String, Response<Body>> {
    let Some(user) = &ctx.user else {
        return Err(go_error(ctx, goresp::Sentinel::Unauthorized));
    };
    if user.is_bot {
        return Err(go_error(ctx, goresp::Sentinel::Forbidden));
    }
    Ok(user.id.clone())
}

fn account_changed() -> Response<Body> {
    error_code(StatusCode::CONFLICT, "account changed", "ACCOUNT_MISMATCH")
}

pub fn email_verification_status(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let owner = match verification_owner(&ctx) {
            Ok(o) => o,
            Err(res) => return no_store(res),
        };
        if query_get(ctx.request.uri().query(), "expected_user_id") != owner {
            return no_store(account_changed());
        }
        no_store(match app.auth.verification_status(&owner).await {
            Ok(status) => {
                goresp::success(StatusCode::OK, &status.to_json(app.auth.email_configured()))
            }
            Err(e) => auth_error(e, &ctx),
        })
    })
}

pub fn email_verification_request(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        use super::verification::RequestRefusal;
        let owner = match verification_owner(&ctx) {
            Ok(o) => o,
            Err(res) => return no_store(res),
        };
        let spec = [
            ("expected_user_id", Kind::Str),
            ("generation", Kind::OptInt),
        ];
        let Some(f) = verification_body(&mut ctx, &spec).await else {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        };
        if f[0].string() != owner {
            return no_store(account_changed());
        }
        let Some(generation) = f[1].int().filter(|g| *g >= 0) else {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        };
        no_store(
            match app.auth.request_verification(&owner, generation).await {
                Ok(Ok(())) => {
                    // The reservation and the link (src/email/recovery.rs).
                    let address = match app.auth.verification_status(&owner).await {
                        Ok(s) => s.email.unwrap_or_default(),
                        Err(e) => return no_store(auth_error(e, &ctx)),
                    };
                    use crate::email::recovery::VerificationSend;
                    match app
                        .email
                        .send_verification(&owner, generation, &address)
                        .await
                    {
                        Ok(()) => goresp::success(StatusCode::OK, "{\"accepted\":true}"),
                        Err(VerificationSend::Changed) => error_code(
                            StatusCode::CONFLICT,
                            "email state changed; refresh status",
                            "EMAIL_STATE_CHANGED",
                        ),
                        Err(VerificationSend::Delivery) => error_code(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "email delivery was not confirmed; refresh status before retrying",
                            "EMAIL_DELIVERY_FAILED",
                        ),
                        Err(VerificationSend::Internal(e)) => {
                            eprintln!("ERROR email verification reserve failed: {e}");
                            go_error(&ctx, goresp::Sentinel::Internal)
                        }
                    }
                }
                Ok(Err(RequestRefusal::Unavailable)) => error_code(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "email delivery is not configured",
                    "EMAIL_DELIVERY_UNAVAILABLE",
                ),
                Ok(Err(RequestRefusal::Cooldown)) => with_retry_after(
                    error_code(
                        StatusCode::TOO_MANY_REQUESTS,
                        "wait before requesting another link",
                        "EMAIL_VERIFICATION_COOLDOWN",
                    ),
                    60,
                ),
                Ok(Err(RequestRefusal::Changed)) => error_code(
                    StatusCode::CONFLICT,
                    "email state changed; refresh status",
                    "EMAIL_STATE_CHANGED",
                ),
                Ok(Err(RequestRefusal::NothingToVerify)) => {
                    go_error(&ctx, goresp::Sentinel::BadRequest)
                }
                Err(e) => auth_error(e, &ctx),
            },
        )
    })
}

pub fn verify_email(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if !app.auth.verify_email_limiter.allow(&ip) {
            return no_store(with_retry_after(
                error_code(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many verification attempts",
                    "EMAIL_VERIFICATION_RATE_LIMITED",
                ),
                300,
            ));
        }
        let Some(f) = verification_body(&mut ctx, &[("token", Kind::Str)]).await else {
            return no_store(go_error(&ctx, goresp::Sentinel::BadRequest));
        };
        no_store(match app.auth.verify_email(&f[0].string()).await {
            Ok(true) => goresp::success(StatusCode::OK, "{\"verified\":true}"),
            Ok(false) => error_code(
                StatusCode::BAD_REQUEST,
                "invalid or expired verification link",
                "EMAIL_VERIFICATION_INVALID",
            ),
            Err(e) => auth_error(e, &ctx),
        })
    })
}

// ---------------------------------------------------------------- WebSocket tickets

/// AuthHandler.WSTicket.
pub fn ws_ticket(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let ip = client_ip(&app, &ctx);
        if let Some(res) = limited_with(
            &app.auth.ws_ticket_limiter,
            &ip,
            "too many ws-ticket requests, please try again in ",
        ) {
            return res;
        }
        let Some(user) = &ctx.user else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        if user.is_bot {
            return error_message(
                StatusCode::FORBIDDEN,
                "bots must connect via the bot gateway",
            );
        }
        match app
            .auth
            .ws_tickets
            .issue(&user.id, user.token_version, &ctx.session_id)
        {
            Some(ticket) => goresp::success(
                StatusCode::OK,
                &goresp::Obj::new().str("ticket", &ticket).finish(),
            ),
            // pkg.ErrorCtx with a 5xx: the caller's message, code INTERNAL.
            None => goresp::write_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to issue ws ticket",
                "INTERNAL",
                &ctx.request_id,
            ),
        }
    })
}

#[cfg(test)]
mod verification_tests {
    use super::*;

    /// tools/verification-vectors.go: decodeVerificationBody on both structs.
    #[test]
    fn verification_bodies_decode_like_go() {
        let vectors = include_str!("../../tests/verification_go_vectors.txt");
        let request = [
            ("expected_user_id", Kind::Str),
            ("generation", Kind::OptInt),
        ];
        let verify = [("token", Kind::Str)];
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = hex::decode(f[1]).unwrap();
            let spec: &[(&str, Kind)] = if f[0] == "request" { &request } else { &verify };
            let got = decode_verification(&body, spec);
            assert_eq!(got.is_some(), f[2] == "true", "{line}");
            if let Some(fields) = got {
                assert_eq!(hex::encode(fields[0].string()), f[3], "{line}");
                if f[0] == "request" {
                    let generation = fields[1].int().map_or("nil".to_string(), |g| g.to_string());
                    assert_eq!(generation, f[4], "{line}");
                }
            }
            n += 1;
        }
        assert_eq!(n, 82);
    }
}
