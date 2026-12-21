//! Media extras: soundboard sounds, entrance sounds, profile cosmetics,
//! private media labels, clip-recording consent, game-join tickets and the
//! voice-usage delivery worker (services/soundboard_service.go,
//! entrance_service.go, cosmetic_service.go, media_label_service.go,
//! clip_recording_service.go, game_join_service.go, voice_usage_delivery.go
//! and their handlers and repositories).
//!
//! What needs the in-memory voice state (soundboard play, clip recording,
//! game-join offers) runs Go's checks up to that point and then answers as
//! Go does when that state is empty (`// VOICE:`); the broadcasts Go makes
//! are marked `// HUB:` where they happen. The entrance play hook fires on
//! a voice join and is not ported.

pub mod clips;
pub mod cosmetics;
pub mod entrance;
pub mod game_join;
pub mod media_label;
pub mod multipart;
pub mod sniff;
pub mod soundboard;
pub mod voice_usage;
pub mod wav;

use crate::goresp::{GoError, Sentinel};
use crate::ratelimit::{LoginRateLimiter, MessageRateLimiter};
use crate::web::Ctx;
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::PgPool;
use std::time::Duration;

pub type MediaResult<T> = Result<T, GoError>;

pub struct Media {
    pool: PgPool,
    /// cfg.Upload.Dir.
    upload_dir: String,
    /// cfg.Upload.MaxSize (UPLOAD_MAX_SIZE, default 25 MiB).
    max_upload: i64,
    /// limiters.CosmeticEquip: 10 a minute, then a 30-second cooldown.
    pub cosmetic_limiter: MessageRateLimiter,
    /// limiters.GameJoin: 60 a minute per user.
    pub game_join_limiter: LoginRateLimiter,
}

impl Media {
    /// The services' constructors: NewSoundboardService creates
    /// `<upload>/soundboard` and NewEntranceService `<upload>/entrance` (only
    /// with an upload directory), each logging a failure.
    pub fn new(pool: PgPool, upload_dir: String, max_upload: i64) -> Media {
        for (sub, always) in [("soundboard", true), ("entrance", false)] {
            if !always && upload_dir.is_empty() {
                continue;
            }
            let dir = std::path::Path::new(&upload_dir).join(sub);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!(
                    "WARN service.{sub} failed to create {sub} dir dir={} err={e}",
                    dir.display()
                );
            }
        }
        Media {
            pool,
            upload_dir,
            max_upload,
            cosmetic_limiter: MessageRateLimiter::new(
                10,
                Duration::from_secs(60),
                Duration::from_secs(30),
            ),
            game_join_limiter: LoginRateLimiter::new(60, Duration::from_secs(60)),
        }
    }

    pub fn sweep(&self) {
        self.cosmetic_limiter.cleanup();
        self.game_join_limiter.cleanup();
    }
}

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.media {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

/// r.URL.Query().Get(key) with Go's raw bytes: an invalid UTF-8 byte
/// becomes a NUL, as path ids do (`mux::path_unescape`).
fn query_raw(ctx: &Ctx, key: &str) -> String {
    crate::auth::handlers::query_all(ctx.request.uri().query(), key)
        .into_iter()
        .next()
        .map(|v| crate::mux::bytes_with_nul(&v))
        .unwrap_or_default()
}

/// The upload directory joined like Go's filepath.Join(uploadDir, rel).
fn join_upload(upload_dir: &str, rel: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(upload_dir);
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

/// A JSON body read as `json.NewDecoder(http.MaxBytesReader(w, r.Body,
/// limit)).Decode(&v)` sees it: the first value, if it ends within `limit`
/// bytes. A number that runs up to the limit with more bytes behind it is
/// unfinished (the decoder would have to read on), so it fails.
fn first_value_within(body: &[u8], limit: usize) -> Option<&[u8]> {
    let over = body.len() > limit;
    let cut = &body[..body.len().min(limit)];
    match crate::gojson::scan_first(cut) {
        crate::gojson::Scan::Complete(end) => {
            if over && end == limit && cut[end - 1].is_ascii_digit() {
                None
            } else {
                Some(cut)
            }
        }
        _ => None,
    }
}

/// strconv.ParseInt(getEnv("UPLOAD_MAX_SIZE", "26214400"), 10, 64): Go
/// refuses to start on a bad value.
pub fn max_upload_from_env() -> Option<i64> {
    match std::env::var("UPLOAD_MAX_SIZE") {
        Ok(v) => parse_int64(&v),
        Err(std::env::VarError::NotPresent) => Some(26_214_400),
        Err(_) => None,
    }
}

/// strconv.ParseInt(s, 10, 64).
fn parse_int64(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// url.ParseQuery's verdict on the raw query: a pair with ';' or a bad
/// escape is an error (ParseForm, which ParseMultipartForm runs first).
fn query_ok(raw: Option<&str>) -> bool {
    raw.unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty())
        .all(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            !pair.contains(';')
                && crate::auth::handlers::query_unescape(k).is_some()
                && crate::auth::handlers::query_unescape(v).is_some()
        })
}

/// pkg.LimitedParseMultipartForm(w, r, max) as the media uploads see it:
/// the form, or Err for every failure (not multipart/form-data, no
/// boundary, a malformed body, more than max + 1 MiB, a bad URL query).
async fn parse_multipart(ctx: &mut Ctx, max: i64) -> Result<multipart::Form, ()> {
    let cap = (max + (1 << 20)).max(0) as usize;
    let content_type = ctx
        .request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .map(|v| v.as_bytes().to_vec())
        .unwrap_or_default();
    let query_good = query_ok(ctx.request.uri().query());
    let boundary = multipart::form_boundary(&content_type).ok_or(())?;
    let body = crate::auth::handlers::read_body(ctx, cap.saturating_add(1)).await;
    if body.len() > cap {
        return Err(());
    }
    let form = multipart::read_form(&body, &boundary)?;
    if !query_good {
        return Err(());
    }
    Ok(form)
}

/// r.FormValue(key) after ParseMultipartForm: the URL query's value first,
/// then the form's.
fn form_value(ctx: &Ctx, form: &multipart::Form, key: &str) -> String {
    let from_query = crate::auth::handlers::query_all(ctx.request.uri().query(), key);
    match from_query.first() {
        Some(v) => crate::mux::bytes_with_nul(v),
        None => form.value(key).unwrap_or("").to_string(),
    }
}

/// writeUploadFile: create, write, close; the file is removed on failure.
fn write_upload_file(path: &std::path::Path, data: &[u8]) -> MediaResult<()> {
    if let Err(e) = std::fs::write(path, data) {
        let _ = std::fs::remove_file(path);
        return Err(internal("save file", e));
    }
    Ok(())
}

/// hex.EncodeToString of n random bytes.
fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// strings.TrimSpace.
fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

/// w.WriteHeader(http.StatusNoContent): no body, no Content-Type.
fn no_content() -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}
