//! handlers/client_log.go: POST /api/client-log.

use super::applog::Level;
use crate::auth::handlers::{read_body, with_retry_after};
use crate::gojson::{self, Value};
use crate::goresp::error_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_BODY: usize = 16 * 1024;
const BURST: f64 = 10.0;
const REFILL_SECS: f64 = 2.0;
const MAX_MESSAGE: usize = 200;
const MAX_VALUE: usize = 4096;

struct Bucket {
    tokens: f64,
    error_tokens: f64,
    seen: Instant,
    last: Instant,
}

/// The per-user token buckets: 10 tokens refilled one per two seconds, and
/// a reserve of 5 for errors refilled one per five seconds.
pub struct Buckets {
    inner: Mutex<(HashMap<String, Bucket>, Option<Instant>)>,
}

impl Buckets {
    pub fn new() -> Buckets {
        Buckets {
            inner: Mutex::new((HashMap::new(), None)),
        }
    }

    /// allowLevel.
    fn allow(&self, user_id: &str, is_error: bool) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (buckets, last_purge) = &mut *guard;
        let now = Instant::now();
        // lastPurge starts at Go's zero time, so the first call purges.
        if last_purge.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60)) {
            buckets.retain(|_, b| now.duration_since(b.seen) <= Duration::from_secs(600));
            *last_purge = Some(now);
        }
        if !buckets.contains_key(user_id) {
            if buckets.len() >= 10_000 {
                return false;
            }
            buckets.insert(
                user_id.to_string(),
                Bucket {
                    tokens: BURST,
                    error_tokens: 5.0,
                    seen: now,
                    last: now,
                },
            );
        }
        let Some(b) = buckets.get_mut(user_id) else {
            return false;
        };
        let elapsed = now.duration_since(b.last).as_secs_f64();
        b.seen = now;
        if elapsed > 0.0 {
            b.tokens = BURST.min(b.tokens + elapsed / REFILL_SECS);
            b.error_tokens = 5f64.min(b.error_tokens + elapsed / 5.0);
            b.last = now;
        }
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            return true;
        }
        if is_error && b.error_tokens >= 1.0 {
            b.error_tokens -= 1.0;
            return true;
        }
        false
    }
}

impl Default for Buckets {
    fn default() -> Self {
        Self::new()
    }
}

struct Request {
    level: String,
    message: String,
    metadata: BTreeMap<String, String>,
}

/// json.Decoder.Decode into clientLogRequest; any syntax or type error is a
/// failure (the handler answers both the same way). A second "metadata"
/// object merges into the first, `null` resets it, as Go's map decoding does.
fn decode(body: &[u8]) -> Option<Request> {
    let value = gojson::first_value(body).ok()?;
    let mut req = Request {
        level: String::new(),
        message: String::new(),
        metadata: BTreeMap::new(),
    };
    let members = match value {
        Value::Null => return Some(req),
        Value::Object(m) => m,
        _ => return None,
    };
    let mut ok = true;
    for (key, v) in members {
        match gojson::field_index(&["level", "message", "metadata"], &key) {
            Some(i @ (0 | 1)) => match v {
                Value::Str(s) if i == 0 => req.level = s,
                Value::Str(s) => req.message = s,
                Value::Null => {}
                _ => ok = false,
            },
            Some(_) => match v {
                Value::Null => req.metadata.clear(),
                Value::Object(m) => {
                    for (k, mv) in m {
                        match mv {
                            Value::Str(s) => {
                                req.metadata.insert(k, s);
                            }
                            Value::Null => {
                                req.metadata.insert(k, String::new());
                            }
                            _ => ok = false,
                        }
                    }
                }
                _ => ok = false,
            },
            None => {}
        }
    }
    ok.then_some(req)
}

/// v[:n] as Go slices a string, then strings.ToValidUTF8 (in SafeLogString)
/// turning a cut character into one U+FFFD.
fn cut(s: String, n: usize) -> String {
    if s.len() <= n {
        return s;
    }
    String::from_utf8_lossy(&s.as_bytes()[..n]).into_owned()
}

/// categoryForMessage.
fn category(message: &str) -> &'static str {
    let p = |prefix: &str| message.starts_with(prefix);
    if p("screen_share_") {
        "screen_share"
    } else if p("voice_") || p("p2p_") {
        "voice"
    } else if p("livekit_") {
        "livekit"
    } else if p("auth_") {
        "auth"
    } else if p("video_") {
        "video"
    } else if p("ws_") {
        "ws"
    } else if p("network_") || p("client_") || p("electron_") {
        "general"
    } else {
        "client"
    }
}

fn no_content() -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}

/// POST /api/client-log.
pub fn log(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let body = read_body(&mut ctx, MAX_BODY).await;
        let Some(req) = decode(&body) else {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        };
        let level = match req.level.to_lowercase().as_str() {
            "error" => Level::Error,
            "warn" => Level::Warn,
            "info" => Level::Info,
            _ => return error_message(StatusCode::BAD_REQUEST, "invalid level"),
        };
        if !app
            .admin
            .client_log_buckets
            .allow(&user_id, level == Level::Error)
        {
            return with_retry_after(
                error_message(StatusCode::TOO_MANY_REQUESTS, "rate limited"),
                2,
            );
        }
        let message = req.message.trim();
        if message.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "message is required");
        }
        let message = cut(crate::redact::redact_secrets(message), MAX_MESSAGE);
        let mut metadata = BTreeMap::new();
        for (k, v) in req.metadata {
            let v = if super::applog::is_secret_key(&k) {
                "***".to_string()
            } else {
                crate::redact::redact_secrets(&v)
            };
            metadata.insert(k, cut(v, MAX_VALUE));
        }
        app.admin.app_log.log(
            level,
            category(&message),
            Some(&user_id),
            None,
            &message,
            &metadata,
            &ctx.request_id,
        );
        no_content()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_go() {
        assert!(decode(b"").is_none());
        assert!(decode(b"[]").is_none());
        assert!(decode(b"{\"level\":1}").is_none());
        assert!(decode(b"{\"metadata\":{\"a\":1}}").is_none());
        let r = decode(b"null").expect("null");
        assert!(r.level.is_empty());
        let r = decode(
            b"{\"LEVEL\":\"warn\",\"metadata\":{\"a\":\"1\"},\"metadata\":{\"b\":null}} trailing",
        )
        .expect("ok");
        assert_eq!(r.level, "warn");
        assert_eq!(r.metadata.len(), 2);
        assert_eq!(r.metadata["b"], "");
    }

    #[test]
    fn cuts_bytes_then_repairs() {
        assert_eq!(cut("aé".into(), 2), "a\u{FFFD}");
        assert_eq!(cut("abc".into(), 5), "abc");
    }

    #[test]
    fn categories() {
        assert_eq!(category("voice_x"), "voice");
        assert_eq!(category("p2p_x"), "voice");
        assert_eq!(category("electron_crash"), "general");
        assert_eq!(category("other"), "client");
    }

    #[test]
    fn buckets_reserve_errors() {
        let b = Buckets::new();
        for _ in 0..10 {
            assert!(b.allow("u", false));
        }
        assert!(!b.allow("u", false));
        for _ in 0..5 {
            assert!(b.allow("u", true));
        }
        assert!(!b.allow("u", true));
    }
}
