//! One-time unsubscribe links (repository/sqlite_email_unsubscribe.go,
//! handlers/email_unsubscribe.go): issuing a proof bound to the queued
//! job's address, the public confirm page and the form post that turns the
//! category off in `email_preferences`.
use crate::logx::err_text;

use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::sync::Arc;

/// emailUnsubscribeTokenLifetime: 30 days.
const LIFETIME_SECS: i64 = 30 * 24 * 3600;
const MAX_FORM_BYTES: usize = 1024;
/// models.MaxPreferencesStoredBytes.
const MAX_PREFERENCES_STORED: i64 = 256 * 1024;

#[derive(Debug)]
pub enum UnsubError {
    /// ErrEmailUnsubscribeInvalid / ErrEmailUnsubscribeIneligible.
    Invalid,
    Db(String),
}

impl From<sqlx::Error> for UnsubError {
    fn from(e: sqlx::Error) -> Self {
        UnsubError::Db(err_text(&e))
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// parseEmailUnsubscribeToken: the SHA-256 of the 32 decoded bytes.
fn token_hash(raw: &str) -> Option<String> {
    if raw.len() > 64 || raw.trim() != raw {
        return None;
    }
    let cleaned: String = raw.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    let decoded = URL_SAFE_NO_PAD.decode(cleaned.as_bytes()).ok()?;
    if decoded.len() != 32 {
        return None;
    }
    Some(hex_sha(&decoded))
}

fn hex_sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// IssueForAddress: a fresh token for the job's exact address.
pub async fn issue_for_address(
    conn: &mut sqlx::PgConnection,
    user_id: &str,
    category: &str,
    expected_address: &str,
    now_unix: i64,
) -> Result<String, UnsubError> {
    if expected_address.trim().is_empty()
        || user_id.trim().is_empty()
        || !super::valid_category(category)
    {
        return Err(UnsubError::Invalid);
    }
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|e| UnsubError::Db(err_text(&e)))?;
    let raw = URL_SAFE_NO_PAD.encode(secret);
    let hash = hex_sha(&secret);
    let mut tx = sqlx::Connection::begin(conn).await?;
    let row = sqlx::query(
        "SELECT email_generation,email FROM users WHERE id=$1 AND email IS NOT NULL AND email<>'' AND email_verified_at IS NOT NULL AND deleted_at IS NULL AND is_bot=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=users.id AND l.disabled_at IS NOT NULL) FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(UnsubError::Invalid);
    };
    let generation: i64 = row.try_get(0)?;
    let address: String = row.try_get(1)?;
    if address != expected_address {
        return Err(UnsubError::Invalid);
    }
    sqlx::query(
        "INSERT INTO email_unsubscribe_tokens(token_hash,user_id,category,email_generation,issued_at,expires_at) VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(&hash)
    .bind(user_id)
    .bind(category)
    .bind(generation)
    .bind(now_unix)
    .bind(now_unix + LIFETIME_SECS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(raw)
}

/// Inspect: the token's category and whether it was used.
async fn inspect(pool: &PgPool, raw: &str, now: i64) -> Result<(String, bool), UnsubError> {
    let hash = token_hash(raw).ok_or(UnsubError::Invalid)?;
    let row = sqlx::query(
        "SELECT t.category,t.email_generation,t.issued_at,t.expires_at,t.used_at,u.email_generation,u.email_verified_at \
         FROM email_unsubscribe_tokens t JOIN users u ON u.id=t.user_id \
         WHERE t.token_hash=$1 AND u.email IS NOT NULL AND u.email<>'' AND u.deleted_at IS NULL AND u.is_bot=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Err(UnsubError::Invalid);
    };
    let category: String = row.try_get(0)?;
    let generation: i64 = row.try_get(1)?;
    let issued: i64 = row.try_get(2)?;
    let expires: i64 = row.try_get(3)?;
    let used: Option<i64> = row.try_get(4)?;
    let current: Option<i64> = row.try_get(5)?;
    let verified: Option<i64> = row.try_get(6)?;
    if now < issued || now >= expires || current != Some(generation) || verified.is_none() {
        return Err(UnsubError::Invalid);
    }
    if !super::valid_category(&category) {
        return Err(UnsubError::Invalid);
    }
    Ok((category, used.is_some()))
}

/// Consume: the category off in email_preferences, the token marked used,
/// in one transaction under the account row lock.
async fn consume(pool: &PgPool, raw: &str, now: i64) -> Result<(), UnsubError> {
    let hash = token_hash(raw).ok_or(UnsubError::Invalid)?;
    let mut tx = pool.begin().await?;
    let user_id: Option<String> =
        sqlx::query_scalar("SELECT user_id FROM email_unsubscribe_tokens WHERE token_hash=$1")
            .bind(&hash)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(user_id) = user_id else {
        return Err(UnsubError::Invalid);
    };
    let locked = sqlx::query("UPDATE users SET email_generation=email_generation WHERE id=$1")
        .bind(&user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if locked != 1 {
        return Err(UnsubError::Invalid);
    }
    let row = sqlx::query(
        "SELECT t.user_id,t.category,t.email_generation,t.issued_at,t.expires_at,t.used_at,u.email_generation,u.email_verified_at \
         FROM email_unsubscribe_tokens t JOIN users u ON u.id=t.user_id \
         WHERE t.token_hash=$1 AND u.email IS NOT NULL AND u.email<>'' AND u.deleted_at IS NULL AND u.is_bot=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL) FOR UPDATE OF t,u",
    )
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(UnsubError::Invalid);
    };
    let user_id: String = row.try_get(0)?;
    let category: String = row.try_get(1)?;
    let generation: i64 = row.try_get(2)?;
    let issued: i64 = row.try_get(3)?;
    let expires: i64 = row.try_get(4)?;
    let used: Option<i64> = row.try_get(5)?;
    let current: i64 = row.try_get(6)?;
    let verified: Option<i64> = row.try_get(7)?;
    if !super::valid_category(&category)
        || now < issued
        || now >= expires
        || verified.is_none()
        || current != generation
    {
        return Err(UnsubError::Invalid);
    }
    if used.is_some() {
        tx.commit().await?;
        return Ok(());
    }
    sqlx::query("INSERT INTO user_preferences(user_id,data) VALUES($1,'{}') ON CONFLICT(user_id) DO NOTHING")
        .bind(&user_id)
        .execute(&mut *tx)
        .await?;
    const MERGED1: &str = "CASE WHEN jsonb_typeof(COALESCE(data::jsonb,'{}'::jsonb))='object' AND jsonb_typeof(COALESCE(data::jsonb->'email_preferences','{}'::jsonb))='object' THEN jsonb_set(COALESCE(data::jsonb,'{}'::jsonb),'{email_preferences}',COALESCE(data::jsonb->'email_preferences','{}'::jsonb) || jsonb_build_object(CAST($1 AS text),FALSE),TRUE)::text ELSE NULL END";
    const MERGED3: &str = "CASE WHEN jsonb_typeof(COALESCE(data::jsonb,'{}'::jsonb))='object' AND jsonb_typeof(COALESCE(data::jsonb->'email_preferences','{}'::jsonb))='object' THEN jsonb_set(COALESCE(data::jsonb,'{}'::jsonb),'{email_preferences}',COALESCE(data::jsonb->'email_preferences','{}'::jsonb) || jsonb_build_object(CAST($3 AS text),FALSE),TRUE)::text ELSE NULL END";
    let update = format!(
        "UPDATE user_preferences SET data={MERGED1},updated_at=CURRENT_TIMESTAMP WHERE user_id=$2 AND octet_length({MERGED3})<=$4"
    );
    let changed = sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(&category)
        .bind(&user_id)
        .bind(&category)
        .bind(MAX_PREFERENCES_STORED)
        .execute(&mut *tx)
        .await
        .map_err(|e| UnsubError::Db(format!("update email preferences: {e}", e = err_text(&e))))?
        .rows_affected();
    if changed != 1 {
        return Err(UnsubError::Db(
            "email preference update exceeded storage limit".into(),
        ));
    }
    let changed = sqlx::query(
        "UPDATE email_unsubscribe_tokens SET used_at=$1 WHERE token_hash=$2 AND used_at IS NULL AND expires_at>$3 AND email_generation=$4",
    )
    .bind(now)
    .bind(&hash)
    .bind(now)
    .bind(generation)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        let consumed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM email_unsubscribe_tokens WHERE token_hash=$1 AND used_at IS NOT NULL AND expires_at>$2 AND email_generation=$3)",
        )
        .bind(&hash)
        .bind(now)
        .bind(generation)
        .fetch_one(&mut *tx)
        .await?;
        if !consumed {
            return Err(UnsubError::Invalid);
        }
    }
    tx.commit().await?;
    Ok(())
}

// ------------------------------------------------------------------ handlers

const PAGE_HEAD: &str = "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Email preferences</title></head>\n<body>\n<main>\n  <h1>Email preferences</h1>\n  ";
const PAGE_TAIL: &str = "\n</main>\n</body>\n</html>";

/// html/template's escaper for text and quoted attribute values.
fn template_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' => out.push_str("&#34;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '+' => out.push_str("&#43;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn set_headers(res: &mut Response<Body>) {
    let h = res.headers_mut();
    let pairs = [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
    ];
    for (k, v) in pairs {
        h.insert(
            axum::http::HeaderName::from_static(k),
            HeaderValue::from_static(v),
        );
    }
}

fn text(status: StatusCode, body: &str) -> Response<Body> {
    let mut res = Response::new(Body::from(body.to_string()));
    *res.status_mut() = status;
    set_headers(&mut res);
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

/// emailUnsubscribeError.
fn page_error(status: StatusCode) -> Response<Body> {
    let message = if status == StatusCode::SERVICE_UNAVAILABLE {
        "Email preferences are temporarily unavailable. Please try again later."
    } else {
        "The unsubscribe link is invalid or expired."
    };
    text(status, &format!("{message}\n"))
}

fn render(branch: String) -> Response<Body> {
    let mut res = Response::new(Body::from(format!("{PAGE_HEAD}{branch}{PAGE_TAIL}")));
    set_headers(&mut res);
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    res
}

/// http.Error after setEmailUnsubscribeHeaders: a HEAD request reaches the
/// GET handler, which only accepts GET.
fn method_not_allowed(allow: &'static str) -> Response<Body> {
    let mut res = crate::goresp::http_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    let h = res.headers_mut();
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
        ("x-frame-options", "DENY"),
    ] {
        h.insert(
            axum::http::HeaderName::from_static(k),
            HeaderValue::from_static(v),
        );
    }
    h.insert(header::ALLOW, HeaderValue::from_static(allow));
    res
}

fn rate_limited(app: &App, ctx: &Ctx) -> Option<Response<Body>> {
    let ip = crate::auth::handlers::client_ip(app, ctx);
    if app.email.unsubscribe_limiter.allow(&ip) {
        return None;
    }
    let mut res = text(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many unsubscribe attempts. Please try again later.\n",
    );
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("300"));
    Some(res)
}

/// validEmailUnsubscribeFormToken: exactly the canonical 43-character form.
fn valid_form_token(t: &str) -> bool {
    if t.len() != 43 || t.trim() != t {
        return false;
    }
    match URL_SAFE_NO_PAD.decode(t.as_bytes()) {
        Ok(d) => d.len() == 32 && URL_SAFE_NO_PAD.encode(&d) == t,
        Err(_) => false,
    }
}

/// url.ParseQuery's values for `key`, in order (pairs with ';' or a bad
/// escape skipped).
fn query_values(raw: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() || pair.contains(';') {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (Some(k), Some(v)) = (form_unescape(k), form_unescape(v)) else {
            continue;
        };
        if k == key.as_bytes() {
            out.push(crate::gojson::go_lossy(&v));
        }
    }
    out
}

fn form_unescape(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = (*b.get(i + 1)? as char).to_digit(16)?;
                let l = (*b.get(i + 2)? as char).to_digit(16)?;
                out.push((h * 16 + l) as u8);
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

/// GET /api/email/unsubscribe?token=.
pub fn confirm(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.request.method() != axum::http::Method::GET {
            return method_not_allowed("GET");
        }
        if let Some(res) = rate_limited(&app, &ctx) {
            return res;
        }
        let tokens = query_values(ctx.request.uri().query().unwrap_or(""), "token");
        if tokens.len() != 1 || !valid_form_token(&tokens[0]) {
            return page_error(StatusCode::BAD_REQUEST);
        }
        let token = &tokens[0];
        match inspect(&app.email.pool, token, now_unix()).await {
            Err(UnsubError::Invalid) => page_error(StatusCode::BAD_REQUEST),
            Err(UnsubError::Db(e)) => {
                eprintln!("WARN email unsubscribe unavailable err={e}");
                page_error(StatusCode::SERVICE_UNAVAILABLE)
            }
            Ok((_, true)) => {
                render("\n  <p>This unsubscribe link has already been used.</p>\n  ".into())
            }
            Ok((category, false)) => render(format!(
                "\n  <p>Confirm that you want to unsubscribe from {} emails.</p>\n  <form method=\"post\" action=\"{}\">\n    <input type=\"hidden\" name=\"token\" value=\"{}\">\n    <button type=\"submit\">Confirm unsubscribe</button>\n  </form>\n  ",
                template_escape(&category),
                template_escape(ctx.request.uri().path()),
                template_escape(token)
            )),
        }
    })
}

/// mime.ParseMediaType's media type, lower-cased; None when it fails.
fn media_type(v: &str) -> Option<String> {
    let base = v
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&c))
    };
    let (a, b) = base.split_once('/')?;
    if !token(a) || !token(b) {
        return None;
    }
    // Parameters must parse as attribute=value pairs.
    for p in v.split(';').skip(1) {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        let (k, _) = p.split_once('=')?;
        if !token(k.trim()) {
            return None;
        }
    }
    Some(base)
}

/// POST /api/email/unsubscribe (form: token=).
pub fn unsubscribe(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Some(res) = rate_limited(&app, &ctx) {
            return res;
        }
        let ct = ctx
            .request
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .unwrap_or_default();
        if media_type(&ct).as_deref() != Some("application/x-www-form-urlencoded") {
            return page_error(StatusCode::BAD_REQUEST);
        }
        let body = crate::auth::handlers::read_body(&mut ctx, MAX_FORM_BYTES + 1).await;
        if body.len() > MAX_FORM_BYTES {
            return page_error(StatusCode::PAYLOAD_TOO_LARGE);
        }
        // ParseForm reads the body with io.ReadAll: a failed read is a 400.
        if crate::linger::body_failed(&ctx.request) {
            return page_error(StatusCode::BAD_REQUEST);
        }
        let text_body = String::from_utf8_lossy(&body).into_owned();
        // ParseForm reports the first bad escape or ';' in the body or in
        // the URL query.
        let query = ctx.request.uri().query().unwrap_or("").to_string();
        for part in [text_body.as_str(), query.as_str()] {
            for pair in part.split('&') {
                if pair.is_empty() {
                    continue;
                }
                if pair.contains(';') {
                    return page_error(StatusCode::BAD_REQUEST);
                }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                if form_unescape(k).is_none() || form_unescape(v).is_none() {
                    return page_error(StatusCode::BAD_REQUEST);
                }
            }
        }
        let values = query_values(&text_body, "token");
        if values.len() != 1 || !valid_form_token(&values[0]) {
            return page_error(StatusCode::BAD_REQUEST);
        }
        match consume(&app.email.pool, &values[0], now_unix()).await {
            Err(UnsubError::Invalid) => page_error(StatusCode::BAD_REQUEST),
            Err(UnsubError::Db(e)) => {
                eprintln!("WARN email unsubscribe unavailable err={e}");
                page_error(StatusCode::SERVICE_UNAVAILABLE)
            }
            Ok(()) => render("\n  <p>Your email preference has been updated.</p>\n  ".into()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_like_go() {
        let t = URL_SAFE_NO_PAD.encode([7u8; 32]);
        assert!(valid_form_token(&t));
        assert!(!valid_form_token(&format!("{t}=")));
        assert!(token_hash(&t).is_some());
        assert_eq!(
            media_type("application/x-www-form-urlencoded; charset=UTF-8").as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(media_type("text"), None);
        assert_eq!(query_values("token=a&token=b&x=1", "token"), vec!["a", "b"]);
    }
}
