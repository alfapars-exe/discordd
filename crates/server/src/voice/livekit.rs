//! What the Go server takes from the LiveKit libraries: the access token of
//! livekit/protocol/auth (AccessToken.ToJWT with golang-jwt v5), and the
//! RoomService Twirp client of server-sdk-go (protobuf over HTTP POST to
//! `<url>/twirp/livekit.RoomService/<Method>`).

use crate::goresp::Obj;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// voiceTokenTTL.
pub const VOICE_TOKEN_TTL: i64 = 15 * 60;
/// auth.defaultValidDuration (the server SDK's own admin tokens).
const DEFAULT_VALID: i64 = 6 * 60 * 60;

/// livekit.TrackSource names as sourceToString writes them.
pub const MICROPHONE: &str = "microphone";
pub const CAMERA: &str = "camera";
pub const SCREEN_SHARE: &str = "screen_share";
pub const SCREEN_SHARE_AUDIO: &str = "screen_share_audio";

/// auth.VideoGrant, the fields HiChat sets, in declaration order.
#[derive(Default, Clone)]
pub struct VideoGrant {
    pub room_admin: bool,
    pub room_join: bool,
    pub room: String,
    pub can_publish: Option<bool>,
    pub can_subscribe: Option<bool>,
    pub can_publish_data: Option<bool>,
    /// SetCanPublishSources; an empty list is omitted (omitempty).
    pub can_publish_sources: Vec<&'static str>,
}

impl VideoGrant {
    fn to_json(&self) -> String {
        let mut o = Obj::new();
        if self.room_admin {
            o = o.bool("roomAdmin", true);
        }
        if self.room_join {
            o = o.bool("roomJoin", true);
        }
        if !self.room.is_empty() {
            o = o.str("room", &self.room);
        }
        if let Some(b) = self.can_publish {
            o = o.bool("canPublish", b);
        }
        if let Some(b) = self.can_subscribe {
            o = o.bool("canSubscribe", b);
        }
        if let Some(b) = self.can_publish_data {
            o = o.bool("canPublishData", b);
        }
        if !self.can_publish_sources.is_empty() {
            let list: Vec<String> = self
                .can_publish_sources
                .iter()
                .map(|s| crate::goresp::json_string(s))
                .collect();
            o = o.raw("canPublishSources", &format!("[{}]", list.join(",")));
        }
        o.finish()
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// AccessToken{identity, name, video}.SetValidFor(valid).ToJWT(): the
/// registered claims (iss, sub, exp, nbf, iat) then the grants.
pub fn access_token(
    api_key: &str,
    secret: &str,
    identity: &str,
    name: &str,
    grant: &VideoGrant,
    valid_secs: i64,
) -> Result<String, String> {
    if api_key.is_empty() || secret.is_empty() {
        return Err("api-key and api-secret must be set".into());
    }
    let now = unix_now();
    let mut o = Obj::new().str("iss", api_key);
    if !identity.is_empty() {
        o = o.str("sub", identity);
    }
    o = o
        .raw("exp", &(now + valid_secs).to_string())
        .raw("nbf", &now.to_string())
        .raw("iat", &now.to_string());
    if !identity.is_empty() {
        o = o.str("identity", identity);
    }
    if !name.is_empty() {
        o = o.str("name", name);
    }
    let claims = o.raw("video", &grant.to_json()).finish();
    let signing = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims.as_bytes())
    );
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(signing.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{signing}.{sig}"))
}

// ---------------------------------------------------------------- protobuf

/// A protobuf message as its fields in wire order: (number, wire type, raw
/// value bytes). Varints keep their decoded value in `varint`.
#[derive(Clone, Debug, Default)]
pub struct Fields(pub Vec<Field>);

#[derive(Clone, Debug)]
pub struct Field {
    pub number: u64,
    pub wire: u8,
    pub varint: u64,
    pub bytes: Vec<u8>,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*i)?;
        *i += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

impl Fields {
    pub fn decode(b: &[u8]) -> Option<Fields> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let key = get_varint(b, &mut i)?;
            let (number, wire) = (key >> 3, (key & 7) as u8);
            let mut f = Field {
                number,
                wire,
                varint: 0,
                bytes: Vec::new(),
            };
            match wire {
                0 => f.varint = get_varint(b, &mut i)?,
                1 => {
                    f.bytes = b.get(i..i + 8)?.to_vec();
                    i += 8;
                }
                2 => {
                    let n = get_varint(b, &mut i)? as usize;
                    f.bytes = b.get(i..i.checked_add(n)?)?.to_vec();
                    i += n;
                }
                5 => {
                    f.bytes = b.get(i..i + 4)?.to_vec();
                    i += 4;
                }
                _ => return None,
            }
            out.push(f);
        }
        Some(Fields(out))
    }

    /// proto.Marshal: known fields in number order.
    pub fn encode(&self) -> Vec<u8> {
        let mut fields = self.0.clone();
        fields.sort_by_key(|f| f.number);
        let mut out = Vec::new();
        for f in &fields {
            put_varint(&mut out, (f.number << 3) | u64::from(f.wire));
            match f.wire {
                0 => put_varint(&mut out, f.varint),
                2 => {
                    put_varint(&mut out, f.bytes.len() as u64);
                    out.extend_from_slice(&f.bytes);
                }
                _ => out.extend_from_slice(&f.bytes),
            }
        }
        out
    }

    pub fn string(&self, number: u64) -> String {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 2)
            .map(|f| String::from_utf8_lossy(&f.bytes).into_owned())
            .unwrap_or_default()
    }

    pub fn varint(&self, number: u64) -> u64 {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 0)
            .map(|f| f.varint)
            .unwrap_or(0)
    }

    pub fn messages(&self, number: u64) -> Vec<Fields> {
        self.0
            .iter()
            .filter(|f| f.number == number && f.wire == 2)
            .filter_map(|f| Fields::decode(&f.bytes))
            .collect()
    }

    pub fn message(&self, number: u64) -> Option<Fields> {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 2)
            .and_then(|f| Fields::decode(&f.bytes))
    }

    pub fn remove(&mut self, number: u64) {
        self.0.retain(|f| f.number != number);
    }

    pub fn set_str(&mut self, number: u64, s: &str) {
        self.remove(number);
        if !s.is_empty() {
            self.0.push(Field {
                number,
                wire: 2,
                varint: 0,
                bytes: s.as_bytes().to_vec(),
            });
        }
    }

    pub fn set_bool(&mut self, number: u64, b: bool) {
        self.remove(number);
        if b {
            self.0.push(Field {
                number,
                wire: 0,
                varint: 1,
                bytes: Vec::new(),
            });
        }
    }

    pub fn set_message(&mut self, number: u64, m: &Fields) {
        self.remove(number);
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes: m.encode(),
        });
    }

    /// A packed repeated enum (absent when empty).
    pub fn set_packed(&mut self, number: u64, values: &[u64]) {
        self.remove(number);
        if values.is_empty() {
            return;
        }
        let mut bytes = Vec::new();
        for v in values {
            put_varint(&mut bytes, *v);
        }
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes,
        });
    }
}

/// livekit.TrackSource numbers.
pub fn source_number(name: &str) -> u64 {
    match name {
        CAMERA => 1,
        MICROPHONE => 2,
        SCREEN_SHARE => 3,
        SCREEN_SHARE_AUDIO => 4,
        _ => 0,
    }
}

/// A TrackInfo of ParticipantInfo.tracks: sid (1), type (2), source (9).
pub struct Track {
    pub sid: String,
    pub kind: u64,
    pub source: u64,
}

/// livekit.ParticipantInfo, the parts HiChat reads.
pub struct Participant {
    pub tracks: Vec<Track>,
    /// The raw ParticipantPermission (field 11), if present.
    pub permission: Option<Fields>,
}

impl Participant {
    fn decode(b: &[u8]) -> Option<Participant> {
        let f = Fields::decode(b)?;
        Some(Participant {
            tracks: f
                .messages(4)
                .into_iter()
                .map(|t| Track {
                    sid: t.string(1),
                    kind: t.varint(2),
                    source: t.varint(9),
                })
                .collect(),
            permission: f.message(11),
        })
    }
}

// ---------------------------------------------------------------- twirp

/// A Twirp error: `twirp error <code>: <msg>`.
#[derive(Debug, Clone)]
pub struct TwirpError {
    pub code: String,
    pub msg: String,
}

impl std::fmt::Display for TwirpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "twirp error {}: {}", self.code, self.msg)
    }
}

impl TwirpError {
    fn transport(msg: impl Into<String>) -> TwirpError {
        TwirpError {
            code: "internal".into(),
            msg: msg.into(),
        }
    }
    /// The `not_found` / `not found` text check of the Go callers.
    pub fn not_found_text(&self) -> bool {
        let s = self.to_string();
        s.contains("not_found") || s.contains("not found")
    }
}

/// twirp.IsValidErrorCode.
const TWIRP_CODES: [&str; 18] = [
    "canceled",
    "unknown",
    "invalid_argument",
    "malformed",
    "deadline_exceeded",
    "not_found",
    "bad_route",
    "already_exists",
    "permission_denied",
    "unauthenticated",
    "resource_exhausted",
    "failed_precondition",
    "aborted",
    "out_of_range",
    "unimplemented",
    "internal",
    "unavailable",
    "data_loss",
];

/// errorFromResponse's decode of twerrJSON (`code`, `msg`, `meta`) with
/// DisallowUnknownFields: the first JSON value of the body, names matched
/// without regard to case as encoding/json does; an unknown name, a value of
/// another type or an empty code is not a Twirp error (None).
fn twirp_error_json(payload: &[u8]) -> Option<(String, String)> {
    use crate::gojson::Value;
    let Ok(Value::Object(fields)) = crate::gojson::first_value(payload) else {
        return None;
    };
    let (mut code, mut msg) = (String::new(), String::new());
    for (k, v) in fields {
        let slot = if k.eq_ignore_ascii_case("code") {
            Some(&mut code)
        } else if k.eq_ignore_ascii_case("msg") {
            Some(&mut msg)
        } else if k.eq_ignore_ascii_case("meta") {
            None
        } else {
            return None;
        };
        match (slot, v) {
            (_, Value::Null) => {}
            (Some(slot), Value::Str(s)) => *slot = s,
            (None, Value::Object(meta))
                if meta
                    .iter()
                    .all(|(_, m)| matches!(m, Value::Str(_) | Value::Null)) => {}
            _ => return None,
        }
    }
    (!code.is_empty()).then_some((code, msg))
}

/// twirp's codeFromIntermediary for a non-Twirp error response.
fn intermediary_code(status: u16) -> &'static str {
    match status {
        400 => "internal",
        401 => "unauthenticated",
        403 => "permission_denied",
        404 => "bad_route",
        429 => "resource_exhausted",
        502..=504 => "unavailable",
        _ => "unknown",
    }
}

/// lksdk's userAgent (server-sdk-go v2.19.0), set by its failover transport
/// on every API request.
const USER_AGENT: &str = "livekit-server-sdk-go/2.19.0";

/// doProtobufRequest's exchange on the calling (blocking) thread: the
/// status, the Location header and the whole body, or Twirp's internal
/// error for a request that failed or a body that could not be read.
fn exchange(
    client: &crate::gohttp::Client,
    req: crate::gohttp::Request,
    ctx: &crate::gohttp::Ctx,
) -> Result<(u16, String, Vec<u8>), TwirpError> {
    use std::io::Read;
    let mut resp = client
        .do_(req, ctx)
        .map_err(|e| TwirpError::transport(format!("failed to do request: {}", e.text())))?;
    let location = String::from_utf8_lossy(&resp.get("Location")).into_owned();
    let redirect = (300..=399).contains(&resp.status);
    let mut payload = Vec::new();
    if !redirect && let Err(e) = resp.body.read_to_end(&mut payload) {
        let what = if resp.status == 200 {
            "failed to read response body"
        } else {
            "failed to read server error response body"
        };
        return Err(TwirpError::transport(format!("{what}: {e}")));
    }
    Ok((resp.status, location, payload))
}

/// lksdk.RoomServiceClient for one instance.
pub struct RoomClient {
    base: String,
    api_key: String,
    api_secret: String,
}

/// signalling.ToHttpURL: the first "ws" becomes "http".
fn to_http_url(raw: &str) -> String {
    if raw.starts_with("ws") {
        raw.replacen("ws", "http", 1)
    } else {
        raw.to_string()
    }
}

/// The target of a base URL plus a path (url.Parse for http and https).
pub(crate) fn target(base: &str, path: &str) -> Result<crate::email::resend::Target, String> {
    let (scheme, rest) = match base.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => ("http".to_string(), base),
    };
    let tls = match scheme.as_str() {
        "https" => true,
        "http" => false,
        other => return Err(format!("unsupported protocol scheme {other:?}")),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..end].rsplit('@').next().unwrap_or("").to_string();
    let mut prefix = &rest[end..];
    if let Some(i) = prefix.find(['?', '#']) {
        prefix = &prefix[..i];
    }
    if authority.is_empty() {
        return Err("no Host in request URL".into());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6.split_once(']').ok_or("bad host")?;
        (
            h.to_string(),
            tail.strip_prefix(':').unwrap_or("").to_string(),
        )
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.to_string()),
            None => (authority.clone(), String::new()),
        }
    };
    let port = if port.is_empty() {
        if tls { 443 } else { 80 }
    } else {
        port.parse().map_err(|_| format!("invalid port {port:?}"))?
    };
    Ok(crate::email::resend::Target {
        tls,
        host,
        port,
        authority,
        path: format!("{prefix}{path}"),
    })
}

/// One blocking HTTP exchange off the runtime: (status, content type, body).
pub(crate) async fn http(
    method: &str,
    url_base: &str,
    path: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
    timeout: Duration,
) -> Result<(u16, String, Vec<u8>), String> {
    let target = target(url_base, path)?;
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Go-http-client/1.1\r\n",
        target.path, target.authority
    );
    if method != "GET" || !body.is_empty() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut request = head.into_bytes();
    request.extend_from_slice(&body);
    let deadline = Instant::now() + timeout;
    let job = tokio::task::spawn_blocking(move || {
        crate::email::resend::exchange(&target, None, &request, deadline)
    });
    match tokio::time::timeout(timeout, job).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("context deadline exceeded".into()),
    }
}

impl RoomClient {
    pub fn new(url: &str, api_key: &str, api_secret: &str) -> RoomClient {
        RoomClient {
            base: to_http_url(url),
            api_key: api_key.to_string(),
            api_secret: api_secret.to_string(),
        }
    }

    async fn call(&self, method: &str, room: &str, body: Vec<u8>) -> Result<Vec<u8>, TwirpError> {
        let grant = VideoGrant {
            room_admin: true,
            room: room.to_string(),
            ..VideoGrant::default()
        };
        let token = access_token(
            &self.api_key,
            &self.api_secret,
            "",
            "",
            &grant,
            DEFAULT_VALID,
        )
        .map_err(TwirpError::transport)?;
        let header: crate::gohttp::Header = [
            ("Accept", "application/protobuf".to_string()),
            ("Content-Type", "application/protobuf".to_string()),
            ("Twirp-Version", "v8.1.3".to_string()),
            ("Authorization", format!("Bearer {token}")),
            ("X-Livekit-Request-Id", uuid::Uuid::new_v4().to_string()),
            // failoverTransport.RoundTrip.
            ("User-Agent", USER_AGENT.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into_bytes()))
        .collect();
        let raw = format!("{}/twirp/livekit.RoomService/{method}", self.base);
        let url = crate::msgextras::gourl::parse(raw.as_bytes()).ok_or_else(|| {
            TwirpError::transport(format!(
                "could not build request: parse {}: invalid URL",
                crate::social::go_quote(&raw)
            ))
        })?;
        // Twirp's request over lksdk's client: http.DefaultTransport behind
        // the failover transport (one attempt for a self-hosted server,
        // bounded by its ten-second default budget). Twirp's
        // withoutRedirects makes a redirect the answer. Dropping the call
        // cancels it.
        let req = crate::gohttp::Request::with_body("POST", url, header, body);
        let ctx = crate::gohttp::Ctx {
            deadline: Some(Instant::now() + Duration::from_secs(10)),
            cancel: crate::gohttp::Cancel::new(),
        };
        let _abort = crate::gohttp::CancelOnDrop(ctx.cancel.clone());
        let client = crate::gohttp::Client {
            transport: crate::email::resend::default_transport(),
            timeout: None,
            check_redirect: Some(crate::gohttp::use_last_response()),
            wrapped_transport: true,
        };
        let job = tokio::task::spawn_blocking(move || exchange(&client, req, &ctx));
        let (status, location, payload) = match job.await {
            Ok(r) => r?,
            Err(e) => return Err(TwirpError::transport(e.to_string())),
        };
        if status == 200 {
            return Ok(payload);
        }
        let status_text = axum::http::StatusCode::from_u16(status)
            .ok()
            .and_then(|c| c.canonical_reason())
            .unwrap_or("");
        // errorFromResponse: a redirect that was not followed, a Twirp JSON
        // error, else the HTTP status.
        if (300..=399).contains(&status) {
            return Err(TwirpError {
                code: "internal".into(),
                msg: format!(
                    "unexpected HTTP status code {status} {status_text:?} received, Location={}",
                    crate::social::go_quote(&location)
                ),
            });
        }
        if let Some((code, msg)) = twirp_error_json(&payload) {
            if !TWIRP_CODES.contains(&code.as_str()) {
                return Err(TwirpError {
                    code: "internal".into(),
                    msg: format!("invalid type returned from server error response: {code}"),
                });
            }
            return Err(TwirpError { code, msg });
        }
        Err(TwirpError {
            code: intermediary_code(status).into(),
            msg: format!("Error from intermediary with HTTP status code {status} {status_text:?}"),
        })
    }

    fn identity(room: &str, identity: &str) -> Vec<u8> {
        let mut f = Fields::default();
        f.set_str(1, room);
        f.set_str(2, identity);
        f.encode()
    }

    pub async fn remove_participant(&self, room: &str, identity: &str) -> Result<(), TwirpError> {
        self.call("RemoveParticipant", room, Self::identity(room, identity))
            .await
            .map(|_| ())
    }

    pub async fn get_participant(
        &self,
        room: &str,
        identity: &str,
    ) -> Result<Participant, TwirpError> {
        let b = self
            .call("GetParticipant", room, Self::identity(room, identity))
            .await?;
        Participant::decode(&b).ok_or_else(|| TwirpError::transport("failed to unmarshal proto"))
    }

    pub async fn update_participant_permission(
        &self,
        room: &str,
        identity: &str,
        permission: &Fields,
    ) -> Result<(), TwirpError> {
        let mut f = Fields::default();
        f.set_str(1, room);
        f.set_str(2, identity);
        f.set_message(4, permission);
        self.call("UpdateParticipant", room, f.encode())
            .await
            .map(|_| ())
    }

    pub async fn mute_published_track(
        &self,
        room: &str,
        identity: &str,
        track_sid: &str,
    ) -> Result<(), TwirpError> {
        let mut f = Fields::default();
        f.set_str(1, room);
        f.set_str(2, identity);
        f.set_str(3, track_sid);
        f.set_bool(4, true);
        self.call("MutePublishedTrack", room, f.encode())
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Twirp's withoutRedirects: a 307 is the answer, not followed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn room_calls_do_not_follow_redirects() {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        std::thread::spawn(move || {
            for tcp in l.incoming().flatten() {
                let counter = counter.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(tcp.try_clone().expect("clone"));
                    let mut w = tcp;
                    loop {
                        let mut len = 0usize;
                        loop {
                            let mut line = String::new();
                            if r.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            if let Some(v) = line.strip_prefix("Content-Length: ") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                            if line == "\r\n" {
                                break;
                            }
                        }
                        let mut body = vec![0u8; len];
                        r.read_exact(&mut body).expect("body");
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        w.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n")
                            .expect("reply");
                    }
                });
            }
        });
        let client = RoomClient::new(
            &format!("http://127.0.0.1:{port}"),
            "key",
            "secret-0123456789abcdef",
        );
        let err = client
            .remove_participant("room", "who")
            .await
            .expect_err("redirect");
        assert_eq!(
            err.to_string(),
            "twirp error internal: unexpected HTTP status code 307 \"Temporary Redirect\" received, Location=\"/elsewhere\""
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// errorFromResponse's twerrJSON decode.
    #[test]
    fn twirp_error_bodies() {
        let d = |b: &str| twirp_error_json(b.as_bytes());
        let some = |c: &str, m: &str| Some((c.to_string(), m.to_string()));
        assert_eq!(
            d(r#"{"code":"not_found","msg":"gone"}"#),
            some("not_found", "gone")
        );
        assert_eq!(
            d(r#"{"Code":"not_found","MSG":"gone","meta":{"a":"b"}}"#),
            some("not_found", "gone")
        );
        assert_eq!(
            d(r#"{"code":"x","msg":null,"meta":null} trailing"#),
            some("x", "")
        );
        assert_eq!(d(r#"{"code":"not_found","extra":1}"#), None);
        assert_eq!(d(r#"{"code":"not_found","meta":{"a":1}}"#), None);
        assert_eq!(d(r#"{"code":5}"#), None);
        assert_eq!(d(r#"{"msg":"no code"}"#), None);
        assert_eq!(d("not json"), None);
        assert!(TWIRP_CODES.contains(&"data_loss") && !TWIRP_CODES.contains(&"x"));
    }

    /// The RoomService call as lksdk sends it over http.DefaultTransport:
    /// a declared Content-Length, lksdk's User-Agent, gzip offered, the
    /// connection kept for the next call; a Twirp error read from the body.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn room_calls_go_out_as_lksdk_sends_them() {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let (tx, rx) = std::sync::mpsc::channel::<(usize, String, Vec<u8>)>();
        std::thread::spawn(move || {
            for (conn, tcp) in l.incoming().flatten().enumerate() {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(tcp.try_clone().expect("clone"));
                    let mut w = tcp;
                    for n in 0.. {
                        let mut head = String::new();
                        loop {
                            let mut line = String::new();
                            if r.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            head.push_str(&line);
                            if line == "\r\n" {
                                break;
                            }
                        }
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        let mut body = vec![0u8; len];
                        r.read_exact(&mut body).expect("body");
                        tx.send((conn, head, body)).expect("send");
                        let reply: &[u8] = if n == 0 {
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/protobuf\r\nContent-Length: 0\r\n\r\n"
                        } else {
                            b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 45\r\n\r\n{\"code\":\"not_found\",\"msg\":\"participant gone\"}"
                        };
                        w.write_all(reply).expect("reply");
                    }
                });
            }
        });
        let client = RoomClient::new(
            &format!("ws://127.0.0.1:{port}"),
            "key",
            "secret-0123456789abcdef",
        );
        client
            .remove_participant("room", "who")
            .await
            .expect("first call");
        let err = client
            .remove_participant("room", "who")
            .await
            .expect_err("second call");
        assert_eq!(err.to_string(), "twirp error not_found: participant gone");
        let (c1, head, body) = rx.recv().expect("first");
        let (c2, _, _) = rx.recv().expect("second");
        assert_eq!((c1, c2), (0, 0), "the connection was not kept");
        assert!(
            head.starts_with("POST /twirp/livekit.RoomService/RemoveParticipant HTTP/1.1\r\n"),
            "{head}"
        );
        for line in [
            "User-Agent: livekit-server-sdk-go/2.19.0\r\n",
            &format!("Content-Length: {}\r\n", body.len()),
            "Accept-Encoding: gzip\r\n",
            "Twirp-Version: v8.1.3\r\n",
            "Content-Type: application/protobuf\r\n",
        ] {
            assert!(head.contains(line), "{line:?} missing from {head}");
        }
        assert!(!head.contains("Transfer-Encoding"), "{head}");
        assert_eq!(body, RoomClient::identity("room", "who"));
    }

    #[test]
    fn tokens_carry_go_claims() {
        let g = VideoGrant {
            room_join: true,
            room: "s:c".into(),
            can_publish: Some(false),
            can_subscribe: Some(true),
            can_publish_data: Some(true),
            ..VideoGrant::default()
        };
        let t = access_token("k", "s", "u1", "<A>", &g, 900).unwrap();
        let claims = URL_SAFE_NO_PAD
            .decode(t.split('.').nth(1).unwrap())
            .unwrap();
        let s = String::from_utf8(claims).unwrap();
        assert!(s.starts_with(r#"{"iss":"k","sub":"u1","exp":"#));
        assert!(s.ends_with(
            r#""identity":"u1","name":"\u003cA\u003e","video":{"roomJoin":true,"room":"s:c","canPublish":false,"canSubscribe":true,"canPublishData":true}}"#
        ));
        assert!(access_token("", "s", "", "", &g, 1).is_err());
    }

    #[test]
    fn protobuf_round_trips() {
        let mut f = Fields::default();
        f.set_str(2, "id");
        f.set_str(1, "room");
        f.set_bool(4, true);
        f.set_packed(9, &[2, 1]);
        let b = f.encode();
        assert_eq!(&b[..6], b"\x0a\x04room");
        let back = Fields::decode(&b).unwrap();
        assert_eq!(back.string(2), "id");
        assert_eq!(back.varint(4), 1);
        assert_eq!(to_http_url("wss://a/ws"), "https://a/ws");
        let t = target("http://127.0.0.1:9/x", "/twirp/a").unwrap();
        assert_eq!((t.port, t.path.as_str()), (9, "/x/twirp/a"));
    }
}
