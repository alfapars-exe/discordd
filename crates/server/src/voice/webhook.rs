//! handlers/livekit_webhook.go: POST /api/livekit/webhook. The request is
//! signed by one of the configured LiveKit instances (livekit/protocol's
//! webhook.ReceiveWebhookEvent: an HS256 JWT in Authorization whose sha256
//! claim is the body's digest); events about a room must come from the
//! instance that room's server uses.

use super::Voice;
use crate::admin::applog::Level;
use crate::auth::handlers::read_body;
use crate::gojson::{self, Value};
use crate::goresp::error_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BODY: usize = 64 * 1024;
const LEEWAY: f64 = 60.0;

const DISCONNECT_REASONS: [&str; 17] = [
    "UNKNOWN_REASON",
    "CLIENT_INITIATED",
    "DUPLICATE_IDENTITY",
    "SERVER_SHUTDOWN",
    "PARTICIPANT_REMOVED",
    "ROOM_DELETED",
    "STATE_MISMATCH",
    "JOIN_FAILURE",
    "MIGRATION",
    "SIGNAL_CLOSE",
    "ROOM_CLOSED",
    "USER_UNAVAILABLE",
    "USER_REJECTED",
    "SIP_TRUNK_FAILURE",
    "CONNECTION_TIMEOUT",
    "MEDIA_FAILURE",
    "AGENT_ERROR",
];

/// webhookInstanceKeyProvider.
struct Provider {
    credentials: HashMap<String, (String, String)>,
    ambiguous: HashSet<String>,
}

impl Provider {
    fn secret(&self, key: &str) -> String {
        if self.ambiguous.contains(key) {
            return String::new();
        }
        self.credentials
            .get(key)
            .map(|c| c.1.clone())
            .unwrap_or_default()
    }

    fn instance_for(&self, key: &str) -> Option<String> {
        if self.ambiguous.contains(key) {
            return None;
        }
        let (id, secret) = self.credentials.get(key)?;
        (!id.is_empty() && !secret.is_empty()).then(|| id.clone())
    }
}

async fn key_provider(v: &Voice) -> Result<Provider, String> {
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, api_key, api_secret FROM livekit_instances")
            .fetch_all(&v.pool)
            .await
            .map_err(|e| format!("list instances: list all livekit instances: {e}"))?;
    let mut p = Provider {
        credentials: HashMap::new(),
        ambiguous: HashSet::new(),
    };
    let mut seen = HashSet::new();
    for (id, key, secret) in rows {
        let key = match crate::gocrypto::decrypt(&key, &v.key) {
            Ok(k) => k,
            Err(e) => {
                eprintln!(
                    "ERROR handler.livekit_webhook failed to decrypt key for instance instance_id={id}"
                );
                crate::logx::Rec::error(
                    "handler.livekit_webhook",
                    "failed to decrypt key for instance",
                )
                .str("instance_id", &id)
                .err("err", e.0)
                .forward();
                continue;
            }
        };
        let key = String::from_utf8_lossy(&key).into_owned();
        if !seen.insert(key.clone()) {
            p.credentials.remove(&key);
            p.ambiguous.insert(key);
            continue;
        }
        let secret = match crate::gocrypto::decrypt(&secret, &v.key) {
            Ok(s) => s,
            Err(e) => {
                eprintln!(
                    "ERROR handler.livekit_webhook failed to decrypt secret for instance instance_id={id}"
                );
                crate::logx::Rec::error(
                    "handler.livekit_webhook",
                    "failed to decrypt secret for instance",
                )
                .str("instance_id", &id)
                .err("err", e.0)
                .forward();
                continue;
            }
        };
        p.credentials
            .insert(key, (id, String::from_utf8_lossy(&secret).into_owned()));
    }
    if p.credentials.is_empty() && p.ambiguous.is_empty() {
        return Err("no LiveKit instances with valid credentials found".into());
    }
    Ok(p)
}

/// The parts of a JWT: (signing input, header, claims, signature).
struct Token {
    signing: String,
    alg: String,
    claims: serde_json::Map<String, serde_json::Value>,
    signature: Vec<u8>,
}

/// jwt.Parser.ParseUnverified into RegisteredClaims.
fn parse_unverified(raw: &str) -> Option<Token> {
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).ok()?).ok()?;
    let alg = header.get("alg")?.as_str()?.to_string();
    if !matches!(
        alg.as_str(),
        "HS256"
            | "HS384"
            | "HS512"
            | "RS256"
            | "RS384"
            | "RS512"
            | "ES256"
            | "ES384"
            | "ES512"
            | "PS256"
            | "PS384"
            | "PS512"
            | "EdDSA"
            | "none"
    ) {
        return None;
    }
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).ok()?).ok()?;
    let claims = claims.as_object()?.clone();
    for k in ["iss", "sub", "jti"] {
        if let Some(v) = claims.get(k)
            && !(v.is_string() || v.is_null())
        {
            return None;
        }
    }
    for k in ["exp", "nbf", "iat"] {
        if let Some(v) = claims.get(k)
            && !(v.is_number() || v.is_null())
        {
            return None;
        }
    }
    let signature = URL_SAFE_NO_PAD.decode(parts[2]).ok()?;
    Some(Token {
        signing: format!("{}.{}", parts[0], parts[1]),
        alg,
        claims,
        signature,
    })
}

fn claim_str(t: &Token, k: &str) -> String {
    t.claims
        .get(k)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// APIKeyTokenVerifier.Verify: HS256, the issuer, a required exp, with a
/// minute's leeway; the sha256 grant.
fn verify(t: &Token, secret: &str) -> Option<String> {
    if t.alg != "HS256" {
        return None;
    }
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(t.signing.as_bytes());
    mac.verify_slice(&t.signature).ok()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let exp = t.claims.get("exp").and_then(|v| v.as_f64())?;
    if now > exp + LEEWAY {
        return None;
    }
    if let Some(nbf) = t.claims.get("nbf").and_then(|v| v.as_f64())
        && now + LEEWAY < nbf
    {
        return None;
    }
    match t.claims.get("sha256") {
        None | Some(serde_json::Value::Null) => Some(String::new()),
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

/// The WebhookEvent fields this handler reads.
#[derive(Default)]
struct Event {
    event: String,
    room: Option<String>,
    participant: Option<(String, i64)>,
    track: Option<(String, i64, i64)>,
    created_at: i64,
}

fn obj_fields(v: Value) -> Option<Option<Vec<(String, Value)>>> {
    match v {
        Value::Null => Some(None),
        Value::Object(m) => Some(Some(m)),
        _ => None,
    }
}

fn pj_string(v: Value) -> Option<String> {
    match v {
        Value::Null => Some(String::new()),
        Value::Str(s) => Some(s),
        _ => None,
    }
}

fn pj_int(v: Value) -> Option<i64> {
    match v {
        Value::Null => Some(0),
        Value::Num(n) => n.parse::<i64>().ok().or_else(|| {
            n.parse::<f64>()
                .ok()
                .filter(|f| f.fract() == 0.0)
                .map(|f| f as i64)
        }),
        Value::Str(s) => s.parse::<i64>().ok(),
        _ => None,
    }
}

/// An enum: a name from `names` (an unknown name is discarded) or a number.
fn pj_enum(v: Value, names: &[&str]) -> Option<i64> {
    match v {
        Value::Null => Some(0),
        Value::Str(s) => Some(names.iter().position(|n| *n == s).map_or(0, |i| i as i64)),
        Value::Num(n) => n.parse::<i32>().ok().map(i64::from),
        _ => None,
    }
}

const TRACK_TYPES: [&str; 3] = ["AUDIO", "VIDEO", "DATA"];
const TRACK_SOURCES: [&str; 5] = [
    "UNKNOWN",
    "CAMERA",
    "MICROPHONE",
    "SCREEN_SHARE",
    "SCREEN_SHARE_AUDIO",
];

/// protojson.Unmarshal (DiscardUnknown) of the fields read here.
fn parse_event(body: &[u8]) -> Option<Event> {
    let Value::Object(top) = gojson::parse_document(body)? else {
        return None;
    };
    let mut e = Event::default();
    for (k, v) in top {
        match k.as_str() {
            "event" => e.event = pj_string(v)?,
            "createdAt" | "created_at" => e.created_at = pj_int(v)?,
            "room" => {
                e.room = match obj_fields(v)? {
                    None => None,
                    Some(m) => {
                        let mut name = String::new();
                        for (k, v) in m {
                            if k == "name" {
                                name = pj_string(v)?;
                            }
                        }
                        Some(name)
                    }
                }
            }
            "participant" => {
                e.participant = match obj_fields(v)? {
                    None => None,
                    Some(m) => {
                        let (mut identity, mut reason) = (String::new(), 0);
                        for (k, v) in m {
                            match k.as_str() {
                                "identity" => identity = pj_string(v)?,
                                "disconnectReason" | "disconnect_reason" => {
                                    reason = pj_enum(v, &DISCONNECT_REASONS)?
                                }
                                _ => {}
                            }
                        }
                        Some((identity, reason))
                    }
                }
            }
            "track" => {
                e.track = match obj_fields(v)? {
                    None => None,
                    Some(m) => {
                        let (mut sid, mut kind, mut source) = (String::new(), 0, 0);
                        for (k, v) in m {
                            match k.as_str() {
                                "sid" => sid = pj_string(v)?,
                                "type" => kind = pj_enum(v, &TRACK_TYPES)?,
                                "source" => source = pj_enum(v, &TRACK_SOURCES)?,
                                _ => {}
                            }
                        }
                        Some((sid, kind, source))
                    }
                }
            }
            _ => {}
        }
    }
    Some(e)
}

fn unauthorized() -> Response<Body> {
    error_message(StatusCode::UNAUTHORIZED, "unauthorized")
}

/// strings.Cut(room, ":") with both halves set and no second colon.
fn split_room(room: &str) -> Option<(&str, &str)> {
    let (server, channel) = room.split_once(':')?;
    (!server.is_empty() && !channel.is_empty() && !channel.contains(':'))
        .then_some((server, channel))
}

/// LiveKitWebhookHandler.HandleWebhook.
pub fn handle(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(v) = super::get() else {
            return error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        };
        let provider = match key_provider(&v).await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("ERROR handler.livekit_webhook failed to load keys err={e:?}");
                crate::logx::Rec::error("handler.livekit_webhook", "failed to load keys")
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                return error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
            }
        };
        let auth = ctx
            .request
            .headers()
            .get("authorization")
            .map(|h| String::from_utf8_lossy(h.as_bytes()).into_owned())
            .unwrap_or_default();
        let invalid_issuer = || {
            eprintln!("WARN handler.livekit_webhook verification failed: invalid issuer token");
            crate::logx::Rec::warn(
                "handler.livekit_webhook",
                "verification failed: invalid issuer token",
            )
            .forward();
            unauthorized()
        };
        let Some(token) = parse_unverified(&auth) else {
            return invalid_issuer();
        };
        let api_key = claim_str(&token, "iss");
        if api_key.is_empty() {
            return invalid_issuer();
        }
        let Some(issuer) = provider.instance_for(&api_key) else {
            eprintln!(
                "WARN handler.livekit_webhook verification failed: unknown or ambiguous issuer"
            );
            crate::logx::Rec::warn(
                "handler.livekit_webhook",
                "verification failed: unknown or ambiguous issuer",
            )
            .forward();
            return unauthorized();
        };
        // webhook.Receive: the body under http.MaxBytesReader(64 KiB).
        let body = read_body(&mut ctx, MAX_BODY + 1).await;
        if body.len() > MAX_BODY {
            eprintln!(
                "ERROR handler.livekit_webhook verification failed err=\"http: request body too large\""
            );
            crate::logx::Rec::error("handler.livekit_webhook", "verification failed")
                .err("err", "http: request body too large")
                .forward();
            return unauthorized();
        }
        let secret = provider.secret(&api_key);
        let checksum = (!secret.is_empty())
            .then(|| verify(&token, &secret))
            .flatten();
        let digest = STANDARD.encode(Sha256::digest(&body));
        let Some(event) = checksum
            .filter(|c| c.as_bytes() == digest.as_bytes())
            .and_then(|_| parse_event(&body))
        else {
            eprintln!("ERROR handler.livekit_webhook verification failed");
            // webhook.ReceiveWebhookEvent's error: Rust only tells the
            // missing secret from the rest.
            let err = if secret.is_empty() {
                "API secret could not be found"
            } else {
                "could not verify authenticity of message"
            };
            crate::logx::Rec::error("handler.livekit_webhook", "verification failed")
                .err("err", err)
                .forward();
            return unauthorized();
        };
        if matches!(
            event.event.as_str(),
            "participant_joined" | "participant_left" | "track_published" | "track_unpublished"
        ) {
            let bound = match event.room.as_deref().and_then(split_room) {
                None => Err(false),
                Some((server, _)) => match super::repo::instance_by_server(&v.pool, server).await {
                    Err(_) => Err(true),
                    Ok(Some(i)) if i.id == issuer => Ok(()),
                    Ok(_) => Err(false),
                },
            };
            match bound {
                Ok(()) => {}
                Err(true) => {
                    eprintln!(
                        "WARN handler.livekit_webhook rejected webhook room-instance binding err=\"webhook room binding lookup failed\""
                    );
                    crate::logx::Rec::warn(
                        "handler.livekit_webhook",
                        "rejected webhook room-instance binding",
                    )
                    .err("err", "webhook room binding lookup failed")
                    .forward();
                    return error_message(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "temporarily unavailable",
                    );
                }
                Err(false) => {
                    eprintln!(
                        "WARN handler.livekit_webhook rejected webhook room-instance binding"
                    );
                    let err = if event.room.as_deref().and_then(split_room).is_none() {
                        "webhook room name malformed"
                    } else {
                        "webhook room instance mismatch"
                    };
                    crate::logx::Rec::warn(
                        "handler.livekit_webhook",
                        "rejected webhook room-instance binding",
                    )
                    .err("err", err)
                    .forward();
                    return unauthorized();
                }
            }
        }
        if event.event == "track_published" {
            let publication = super::stream::Publication {
                room: event.room.as_deref(),
                identity: event.participant.as_ref().map(|p| p.0.as_str()),
                track: event.track.as_ref().map(|t| (t.0.as_str(), t.1, t.2)),
                created_at: event.created_at,
            };
            if let Err(e) =
                super::stream::notify_screen_share_start(&v, &publication, &issuer).await
            {
                eprintln!(
                    "ERROR handler.livekit_webhook failed to process stream start notification err={e:?}"
                );
                crate::logx::Rec::error(
                    "handler.livekit_webhook",
                    "failed to process stream start notification",
                )
                .err("err", &crate::logx::err_text(&e))
                .forward();
                return error_message(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable");
            }
        }
        log_event(&v, &ctx.request_id, &event).await;
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::OK;
        res
    })
}

/// logEvent: participant joins and leaves go to app_logs; a join is
/// checked against the room's moderation.
async fn log_event(v: &Arc<Voice>, request_id: &str, e: &Event) {
    if !matches!(e.event.as_str(), "participant_joined" | "participant_left") {
        return;
    }
    let Some((identity, reason)) = &e.participant else {
        return;
    };
    let room = e.room.clone().unwrap_or_default();
    let mut meta = BTreeMap::new();
    meta.insert("livekit_event".to_string(), e.event.clone());
    meta.insert("room".to_string(), room.clone());
    meta.insert("identity".to_string(), identity.clone());
    let secs = e.created_at.rem_euclid(86_400);
    meta.insert(
        "timestamp".to_string(),
        format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
    );
    let mut level = Level::Info;
    let message = if e.event == "participant_joined" {
        match room.split_once(':') {
            Some((server, channel)) if !server.is_empty() && !channel.is_empty() => {
                let user = identity.strip_suffix("_ss").unwrap_or(identity);
                super::lifecycle::enforce_on_join(v, server, channel, user).await;
            }
            _ => {
                eprintln!(
                    "ERROR handler.livekit_webhook enforceModerationOnJoin: unparseable room name room={room:?}"
                );
                crate::logx::Rec::error(
                    "handler.livekit_webhook",
                    "enforceModerationOnJoin: unparseable room name",
                )
                .str("room", &room)
                .forward();
            }
        }
        format!("participant joined room {room}")
    } else {
        let name = usize::try_from(*reason)
            .ok()
            .and_then(|i| DISCONNECT_REASONS.get(i))
            .map_or_else(|| reason.to_string(), |s| s.to_string());
        meta.insert("disconnect_reason".to_string(), name.clone());
        if *reason != 1 {
            level = Level::Warn;
        }
        format!("participant left room {room} (reason: {name})")
    };
    v.app_log.log(
        level,
        "livekit",
        Some(identity),
        None,
        &message,
        &meta,
        request_id,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_parse_like_protojson() {
        let e = parse_event(br#"{"event":"participant_left","room":{"name":"s:c","sid":"RM"},"participant":{"identity":"u","disconnectReason":"CLIENT_INITIATED"},"createdAt":"1700000000","extra":1}"#).unwrap();
        assert_eq!(e.event, "participant_left");
        assert_eq!(e.room.as_deref(), Some("s:c"));
        assert_eq!(e.participant, Some(("u".to_string(), 1)));
        assert_eq!(e.created_at, 1_700_000_000);
        assert!(parse_event(b"[]").is_none());
        assert!(parse_event(br#"{"event":5}"#).is_none());
    }

    #[test]
    fn rooms_split_once() {
        assert_eq!(split_room("a:b"), Some(("a", "b")));
        assert_eq!(split_room("a:b:c"), None);
        assert_eq!(split_room(":b"), None);
    }
}
