//! The Resend HTTP API client as pkg/email/email.go drives resend-go v3.17.0:
//! `POST {RESEND_BASE_URL}emails` with the SDK's headers and a body written
//! by json.Encoder (HTML escapes and a trailing newline), a one-minute client
//! timeout, any 2xx as success and the 409 `invalid_idempotent_request`
//! answer kept apart (idempotencyTransport).
//!
//! RESEND_BASE_URL is read once at start, as resend-go reads it into a
//! package variable (default `https://api.resend.com/`).
//!
//! The request goes through `crate::gohttp`, the port of the net/http client
//! Go's `http.DefaultTransport` gives the SDK: the body chunked (the SDK sets
//! `req.Body` after `http.NewRequest`, so its length is not declared),
//! connections kept alive and pooled, redirects by net/http's rules (301,
//! 302 and 303 become a GET; 307 and 308 are the answer, since the body
//! cannot be sent again), `Accept-Encoding: gzip`, and the proxies of
//! HTTPS_PROXY / HTTP_PROXY / NO_PROXY. HTTP/2 is the one thing Go's
//! transport offers that this one does not (parity-notes/w9-outbound.md).
//!
//! The one-shot `exchange` below the client is what the Hetzner client and
//! the LiveKit metrics scrape still use.

use crate::gohttp::{self, Cause, Ctx};
use crate::msgextras::gourl::{self, Url};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const USER_AGENT: &str = "resend-go/3.17.0";
/// resend-go's http.Client Timeout.
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// email.ErrImmutableEmailPayload: the provider refused a changed payload
    /// for an idempotency key it already saw.
    Immutable,
    /// Anything else; the text never reaches a client.
    Failed(String),
}

impl SendError {
    /// err.Error(): the text a log record carries.
    pub fn text(&self) -> String {
        match self {
            SendError::Immutable => "provider rejected immutable email payload".to_string(),
            SendError::Failed(t) => t.clone(),
        }
    }
}

/// http.DefaultTransport: one per process, its idle connections shared by
/// every client over it (resend-go's and the LiveKit server SDK's).
pub(crate) fn default_transport() -> Arc<gohttp::Transport> {
    static TRANSPORT: OnceLock<Arc<gohttp::Transport>> = OnceLock::new();
    TRANSPORT
        .get_or_init(|| {
            let mut t = gohttp::Transport::new(
                gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
                gohttp::ProxySource::Environment,
                gohttp::roots::system(),
                true,
            );
            t.tls_handshake_timeout = Some(Duration::from_secs(10));
            Arc::new(t)
        })
        .clone()
}

/// `http.Client{Transport: idempotencyTransport{http.DefaultTransport},
/// Timeout: time.Minute}`.
fn http_client() -> gohttp::Client {
    gohttp::Client {
        transport: default_transport(),
        timeout: Some(CLIENT_TIMEOUT),
        check_redirect: None,
        wrapped_transport: true,
    }
}

/// The same client over a transport of its own with a fixed proxy
/// configuration, for tests.
#[cfg(test)]
fn http_client_with(proxy: gohttp::ProxySource) -> gohttp::Client {
    let mut t = gohttp::Transport::new(
        gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
        proxy,
        gohttp::roots::system(),
        true,
    );
    t.tls_handshake_timeout = Some(Duration::from_secs(10));
    gohttp::Client {
        transport: Arc::new(t),
        timeout: Some(CLIENT_TIMEOUT),
        check_redirect: None,
        wrapped_transport: true,
    }
}

/// The configured client: the API key as NewCustomClient trims it.
#[derive(Clone)]
pub struct Client {
    api_key: String,
    /// c.BaseURL.Parse("emails").
    url: Result<Url, String>,
    http: gohttp::Client,
}

/// What json.NewDecoder(body).Decode reads before it returns, as Go 1.27's
/// encoding/json (over jsontext.Decoder) reads it: a 64-byte buffer filled
/// read by read, doubled whenever a read leaves it three quarters full;
/// each byte checked once as it arrives (`godecode::Stream`); reading stops
/// at the first refused byte or where the first value ends, so a body with
/// more behind it is not read to its end and its connection is not kept.
/// The buffer has no bound, as Go's has none.
///
/// The answer: the bytes read, how the value stood, and the error of the
/// read that ended it (a read that returned bytes is not an error yet: the
/// next read returns it, as fetch ignores an error that came with data).
fn decoder_read(body: &mut dyn Read) -> (Vec<u8>, super::godecode::Fed, Option<std::io::Error>) {
    use super::godecode::{Fed, Stream};
    let mut stream = Stream::default();
    let mut buf: Vec<u8> = Vec::new();
    let mut cap = 64usize;
    loop {
        // fetch: grow when three quarters of the buffer are in use.
        if buf.len() >= cap / 4 * 3 {
            cap = cap.saturating_mul(2);
        }
        let have = buf.len();
        buf.resize(cap, 0);
        let read = loop {
            match body.read(&mut buf[have..]) {
                Ok(n) => break Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        match read {
            Ok(0) => {
                buf.truncate(have);
                return (buf, stream.at_eof(), None);
            }
            Ok(n) => {
                buf.truncate(have + n);
                let fed = stream.feed(&buf[have..]);
                if fed != Fed::More {
                    return (buf, fed, None);
                }
            }
            Err(e) => {
                buf.truncate(have);
                return (buf, Fed::More, Some(e));
            }
        }
    }
}

/// Emails.SendWithContext under `ctx`, on the calling (blocking) thread.
fn perform(http: &gohttp::Client, req: gohttp::Request, ctx: &Ctx) -> Result<String, SendError> {
    let mut resp = http
        .do_(req, ctx)
        .map_err(|e| SendError::Failed(e.text()))?;
    let mut replay: Vec<u8> = Vec::new();
    if resp.status == 409 {
        // idempotencyTransport: at most 64 KiB and a byte are read for the
        // sentinel name; what was read is given back to the SDK.
        let mut limited = (&mut resp.body).take(65537);
        if limited.read_to_end(&mut replay).is_err() {
            return Err(SendError::Failed(
                gohttp::url_error(
                    "POST",
                    &resp.url,
                    Cause::new("provider response unavailable"),
                )
                .text(),
            ));
        }
        if replay.len() <= 65536
            && let Some(crate::gojson::Value::Object(m)) = crate::gojson::parse_document(&replay)
        {
            let mut name = None;
            for (k, v) in m {
                if k == "name" {
                    name = Some(v);
                }
            }
            if name
                == Some(crate::gojson::Value::Str(
                    "invalid_idempotent_request".into(),
                ))
            {
                return Err(SendError::Immutable);
            }
        }
    }
    let status = resp.status;
    let status_text = resp.status_text.clone();
    let header = resp.header.clone();
    let mut body = std::io::Cursor::new(replay).chain(resp.body);
    if !(200..300).contains(&status) {
        return Err(SendError::Failed(provider_error(
            status,
            &status_text,
            &header,
            &mut body,
        )));
    }
    if status == 204 {
        return Ok(String::new());
    }
    let (payload, fed, read_err) = decoder_read(&mut body);
    // The decoder's error is the send's, in its order: a refused byte among
    // those read, then the read that failed (as it is: a timeout's or a
    // reset's text), then the end of the input.
    if let Some(e) = read_err {
        return Err(SendError::Failed(e.to_string()));
    }
    if let Some(text) = super::godecode::stream_error(&payload, fed) {
        return Err(SendError::Failed(text));
    }
    let (fields, _) = crate::gojson::decode(&payload, &[("id", crate::gojson::Kind::Str)]);
    Ok(fields[0].string())
}

impl Client {
    /// A client with its own connections and the given proxies.
    #[cfg(test)]
    fn for_test(api_key: &str, base_url: &str, proxy: gohttp::ProxySource) -> Client {
        Client {
            http: http_client_with(proxy),
            ..Client::new(api_key, base_url)
        }
    }

    /// One send on the calling thread, under a context ending at `deadline`.
    #[cfg(test)]
    fn send_blocking(
        &self,
        body: String,
        idempotency_key: &str,
        deadline: Option<Instant>,
    ) -> Result<String, SendError> {
        let (req, _) = self.request(body, Some(idempotency_key.to_string()))?;
        let ctx = Ctx {
            deadline,
            cancel: gohttp::Cancel::new(),
        };
        perform(&self.http, req, &ctx)
    }

    /// NewRequestWithOptions: the request and its URL.
    fn request(
        &self,
        body: String,
        idempotency_key: Option<String>,
    ) -> Result<(gohttp::Request, Url), SendError> {
        let url = self.url.clone().map_err(SendError::Failed)?;
        // NewRequest's headers; the transport writes them sorted.
        let mut header: gohttp::Header = vec![
            ("Content-Type".into(), b"application/json".to_vec()),
            ("Accept".into(), b"application/json".to_vec()),
            ("User-Agent".into(), USER_AGENT.as_bytes().to_vec()),
            (
                "Authorization".into(),
                format!("Bearer {}", self.api_key).into_bytes(),
            ),
        ];
        if let Some(k) = idempotency_key.filter(|k| !k.is_empty()) {
            header.push(("Idempotency-Key".into(), k.into_bytes()));
        }
        let req = gohttp::Request {
            method: "POST",
            url: url.clone(),
            header,
            body: Some(body.into_bytes()),
            known_length: false,
        };
        Ok((req, url))
    }

    /// A send whose context was cancelled in flight: net/http's
    /// `Post "<url>": context canceled` (or the URL's parse error, which
    /// fails the send before anything is in flight).
    pub fn canceled_text(&self) -> String {
        match &self.url {
            Ok(url) => gohttp::url_error("POST", url, gohttp::Cause::canceled()).text(),
            Err(e) => e.clone(),
        }
    }

    pub fn new(api_key: &str, base_url: &str) -> Client {
        let url = gourl::parse(base_url.as_bytes())
            .and_then(|base| base.parse_ref(b"emails"))
            .ok_or_else(|| format!("parse {}: invalid URL", crate::social::go_quote(base_url)));
        Client {
            api_key: api_key.trim().trim_matches('\'').to_string(),
            url,
            http: http_client(),
        }
    }

    /// Emails.SendWithContext / SendWithOptions: the provider's email id
    /// ("" when a 2xx carried none, or no body for 204). A `timeout` under
    /// the client's minute is the caller's context deadline.
    pub async fn send(
        &self,
        body: String,
        idempotency_key: Option<String>,
        timeout: Duration,
    ) -> Result<String, SendError> {
        let deadline = (timeout < CLIENT_TIMEOUT).then(|| Instant::now() + timeout);
        self.send_until(body, idempotency_key, deadline).await
    }

    /// The same under a context that ends at `deadline` (None: no deadline
    /// but the client's own timeout).
    pub async fn send_until(
        &self,
        body: String,
        idempotency_key: Option<String>,
        deadline: Option<Instant>,
    ) -> Result<String, SendError> {
        let (req, url) = self.request(body, idempotency_key)?;
        let ctx = Ctx {
            deadline,
            cancel: gohttp::Cancel::new(),
        };
        let http = self.http.clone();
        let job_ctx = ctx.clone();
        // Dropping the send (its caller gave up, a batch timed out, a
        // service stopped) cancels the request, as cancelling the context
        // aborts Go's: the blocking exchange ends at once.
        let _abort = gohttp::CancelOnDrop(ctx.cancel.clone());
        let job = tokio::task::spawn_blocking(move || perform(&http, req, &job_ctx));
        // The client observes its deadlines itself; this only bounds a step
        // that cannot be interrupted (a name lookup).
        let limit = deadline
            .unwrap_or_else(|| Instant::now() + CLIENT_TIMEOUT)
            .min(Instant::now() + CLIENT_TIMEOUT)
            + Duration::from_secs(2);
        let finished = tokio::time::timeout_at(limit.into(), job).await;
        match finished {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => Err(SendError::Failed(e.to_string())),
            Err(_) => {
                ctx.cancel.cancel();
                Err(SendError::Failed(
                    gohttp::url_error("POST", &url, Cause::deadline()).text(),
                ))
            }
        }
    }
}

// ------------------------------------------------- one-shot exchange (LiveKit)

#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub(crate) tls: bool,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// The Host header: the authority as written.
    pub(crate) authority: String,
    pub(crate) path: String,
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)] // the provider sqlx itself uses
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("default protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            // No ClientSessionCache in Go's clients: no resumption.
            config.resumption = rustls::client::Resumption::disabled();
            Arc::new(config)
        })
        .clone()
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("context deadline exceeded".into());
    }
    Ok(left)
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    let mut last = String::from("no address");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, remaining(deadline)?) {
            Ok(s) => return Ok(s),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// The CONNECT tunnel through an HTTP proxy for an https target.
fn tunnel(tcp: &mut TcpStream, target: &Target) -> Result<(), String> {
    let hostport = if target.host.contains(':') {
        format!("[{}]:{}", target.host, target.port)
    } else {
        format!("{}:{}", target.host, target.port)
    };
    tcp.write_all(format!("CONNECT {hostport} HTTP/1.1\r\nHost: {hostport}\r\n\r\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 64 << 10 {
            return Err("proxy response too large".into());
        }
        let n = tcp.read(&mut byte).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unexpected EOF from proxy".into());
        }
        head.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&head);
    let status = line.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!("proxy refused CONNECT: {status}"));
    }
    Ok(())
}

// ---- the one-shot path (`exchange`) and what its callers need: the
// LiveKit room client and the Hetzner metrics client still use it.

/// One request on a fresh connection: (status, content type, body).
/// Proxy settings read once, like httpproxy.FromEnvironment.
struct ProxyEnv {
    https: String,
    http: String,
    no_proxy: String,
}

fn proxy_env() -> &'static ProxyEnv {
    static ENV: OnceLock<ProxyEnv> = OnceLock::new();
    ENV.get_or_init(|| {
        let get = |upper: &str, lower: &str| {
            std::env::var(upper)
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var(lower).ok())
                .unwrap_or_default()
        };
        let cgi = std::env::var("REQUEST_METHOD").is_ok_and(|v| !v.is_empty());
        ProxyEnv {
            https: get("HTTPS_PROXY", "https_proxy"),
            http: if cgi {
                String::new()
            } else {
                get("HTTP_PROXY", "http_proxy")
            },
            no_proxy: get("NO_PROXY", "no_proxy"),
        }
    })
}

/// http.ProxyFromEnvironment for this client: no proxy for localhost and
/// loopback addresses or NO_PROXY matches ("*", a host, or a domain with or
/// without a leading dot; ports and CIDR entries are not interpreted). Only
/// http:// proxies without credentials are supported; any other proxy
/// setting fails the request instead of bypassing the proxy.
pub(crate) fn proxy_for(target: &Target) -> Result<Option<(String, u16)>, String> {
    let env = proxy_env();
    let raw = if target.tls { &env.https } else { &env.http };
    if raw.is_empty() {
        return Ok(None);
    }
    let host = target.host.to_ascii_lowercase();
    let loopback = host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if loopback {
        return Ok(None);
    }
    for entry in env.no_proxy.split([',', ' ']).filter(|e| !e.is_empty()) {
        let entry = entry.to_ascii_lowercase();
        if entry == "*" {
            return Ok(None);
        }
        let entry = entry.split(':').next().unwrap_or("");
        let bare = entry.trim_start_matches('.');
        if !bare.is_empty() && (host == bare || host.ends_with(&format!(".{bare}"))) {
            return Ok(None);
        }
    }
    let url = if raw.contains("://") {
        raw.clone()
    } else {
        format!("http://{raw}")
    };
    let (scheme, rest) = url.split_once("://").unwrap_or(("", ""));
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(format!("unsupported proxy scheme {scheme:?}"));
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if authority.contains('@') {
        return Err("proxy credentials are not supported".into());
    }
    let (h, p) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| "invalid proxy port")?,
        ),
        _ => (authority.to_string(), 80),
    };
    let h = h.trim_start_matches('[').trim_end_matches(']').to_string();
    if h.is_empty() {
        return Err("invalid proxy address".into());
    }
    Ok(Some((h, p)))
}

/// The first value of a response header (canonical-name lookup, as
/// http.Header.Get does), or "".
pub(crate) fn head_field(head: &str, name: &str) -> String {
    head.split("\r\n")
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default()
}

pub(crate) fn exchange(
    target: &Target,
    proxy: Option<&(String, u16)>,
    request: &[u8],
    deadline: Instant,
) -> Result<(u16, String, Vec<u8>), String> {
    let mut tcp = match proxy {
        Some((h, p)) => connect(h, *p, deadline)?,
        None => connect(&target.host, target.port, deadline)?,
    };
    tcp.set_read_timeout(Some(remaining(deadline)?))
        .map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(remaining(deadline)?))
        .map_err(|e| e.to_string())?;
    if proxy.is_some() && target.tls {
        tunnel(&mut tcp, target)?;
    }
    let mut raw = Vec::new();
    if target.tls {
        let name = rustls::pki_types::ServerName::try_from(target.host.clone())
            .map_err(|e| e.to_string())?;
        let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| e.to_string())?;
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        tls.write_all(request).map_err(|e| e.to_string())?;
        tls.flush().map_err(|e| e.to_string())?;
        read_all(&mut tls, &mut raw, deadline)?;
    } else {
        tcp.write_all(request).map_err(|e| e.to_string())?;
        read_all(&mut tcp, &mut raw, deadline)?;
    }
    let (status, _, body) = parse_response(&raw, true)?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0);
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    if gzip_encoded(&raw) && !body.is_empty() {
        return Ok((status, head, gunzip(&body)?));
    }
    Ok((status, head, body))
}

/// The first value of a response header (http.Header.Get), or "".
fn header(h: &gohttp::Header, name: &str) -> String {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| crate::gojson::go_lossy(v))
        .unwrap_or_default()
}

/// resend-go's handleError text for a non-2xx answer: the JSON `message`
/// when the body decodes (Content-Type starting application/json), else
/// resp.Status.
fn provider_error(
    status: u16,
    status_text: &str,
    head: &gohttp::Header,
    body: &mut dyn Read,
) -> String {
    use crate::gojson::{Kind, decode};
    let json = header(head, "content-type").starts_with("application/json");
    let mut message = |spec: &[(&str, Kind)], at: usize| -> String {
        if !json {
            return status_text.to_string();
        }
        // Any decode error, a failed read's included, is resp.Status.
        let (payload, fed, read_err) = decoder_read(body);
        if read_err.is_some() || super::godecode::stream_error(&payload, fed).is_some() {
            return status_text.to_string();
        }
        let (fields, res) = decode(&payload, spec);
        if res.is_err() {
            return status_text.to_string();
        }
        fields[at].string()
    };
    match status {
        429 => format!(
            "rate limit exceeded: {} (limit: {}, remaining: {}, reset: {}, retry after: {})",
            message(&[("message", Kind::Str)], 0),
            header(head, "ratelimit-limit"),
            header(head, "ratelimit-remaining"),
            header(head, "ratelimit-reset"),
            header(head, "retry-after"),
        ),
        400 | 422 => format!(
            "[ERROR]: {}",
            message(
                &[
                    ("statusCode", Kind::Int),
                    ("name", Kind::Str),
                    ("message", Kind::Str)
                ],
                2
            )
        ),
        _ => match message(&[("message", Kind::Str)], 0) {
            m if m.is_empty() => "[ERROR]: Unknown Error".to_string(),
            m => format!("[ERROR]: {m}"),
        },
    }
}

/// The answer's Content-Encoding is gzip (compared as net/http does,
/// ASCII case-insensitively): the Transport that asked for it unzips it.
fn gzip_encoded(raw: &[u8]) -> bool {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut value = None;
    for line in head.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-encoding")
            && value.is_none()
        {
            value = Some(v.trim().to_string());
        }
    }
    value.is_some_and(|v| v.eq_ignore_ascii_case("gzip"))
}

/// gzip.Reader over the whole body (multistream, as Go reads it).
fn gunzip(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(body)
        .take(16 << 20)
        .read_to_end(&mut out)
        .map_err(|e| format!("gzip: {e}"))?;
    Ok(out)
}

fn read_all(r: &mut impl Read, out: &mut Vec<u8>, deadline: Instant) -> Result<(), String> {
    let mut buf = [0u8; 8192];
    loop {
        remaining(deadline)?;
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > 16 << 20 {
                    return Err("provider response too large".into());
                }
                // A complete Content-Length or chunked response ends here
                // even if the peer keeps the connection open.
                if parse_response(out, false).is_ok() {
                    return Ok(());
                }
            }
            // A TLS peer that closes without close_notify still delivered
            // what it sent.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Status, content type and the (de-chunked) body of a complete response.
fn parse_response(raw: &[u8], closed: bool) -> Result<(u16, String, Vec<u8>), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("incomplete response head")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "bad response head")?;
    let body = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("bad status line")?;
    let mut content_type = String::new();
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "content-type" => content_type = v.to_string(),
            "content-length" => length = v.parse::<usize>().ok(),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    if status == 204 || status == 304 || (100..200).contains(&status) {
        return Ok((status, content_type, Vec::new()));
    }
    if chunked {
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let rel = body[i..]
                .windows(2)
                .position(|w| w == b"\r\n")
                .ok_or("incomplete chunk")?;
            let size_text = std::str::from_utf8(&body[i..i + rel]).map_err(|_| "bad chunk")?;
            let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| "bad chunk size")?;
            i += rel + 2;
            if size == 0 {
                return Ok((status, content_type, out));
            }
            if body.len() < i + size + 2 {
                return Err("incomplete chunk".into());
            }
            out.extend_from_slice(&body[i..i + size]);
            i += size + 2;
        }
    }
    match length {
        Some(n) if body.len() >= n => Ok((status, content_type, body[..n].to_vec())),
        Some(_) => Err("incomplete body".into()),
        // Without a length the body runs to the end of the connection.
        None if closed => Ok((status, content_type, body.to_vec())),
        None => Err("body until close".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gohttp::testwire;

    /// A send whose future is dropped (its caller timed out or stopped)
    /// ends its request: the provider sees the connection close at once,
    /// not when the client's minute is up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_send_ends_its_request() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().expect("accept");
            let mut buf = [0u8; 4096];
            // Read the request, answer nothing, wait for the hang-up.
            loop {
                match c.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = tx.send(Instant::now());
        });
        let client = Client::for_test(
            "re_test",
            &format!("http://127.0.0.1:{port}/"),
            gohttp::ProxySource::None,
        );
        let send = client.send_until("{}".into(), None, None);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), send)
                .await
                .is_err()
        );
        let dropped = Instant::now();
        let closed = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("join")
            .expect("the request was not ended");
        assert!(
            closed.saturating_duration_since(dropped) < Duration::from_secs(2),
            "{:?}",
            closed.saturating_duration_since(dropped)
        );
    }

    /// A send whose caller stops waiting (the caller's context cancelled,
    /// as DiagnosticsHandler.Stop does) ends the exchange in flight: the
    /// provider sees the connection closed, without waiting for any
    /// deadline. A send that completes leaves its connection alone.
    #[tokio::test]
    async fn an_abandoned_send_closes_its_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (got_request, request_seen) = std::sync::mpsc::channel::<()>();
        let (closed_tx, closed) = std::sync::mpsc::channel::<Instant>();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let mut seen = Vec::new();
            loop {
                match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        seen.extend_from_slice(&buf[..n]);
                        if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                            let _ = got_request.send(());
                            // Never answer; wait for the client to go.
                            loop {
                                match sock.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                            }
                            break;
                        }
                    }
                }
            }
            let _ = closed_tx.send(Instant::now());
        });
        let none = gohttp::proxy::Env {
            http_proxy: String::new(),
            https_proxy: String::new(),
            no_proxy: String::new(),
            cgi: false,
        };
        let client = Client::for_test(
            "re_x",
            &format!("http://127.0.0.1:{port}/"),
            gohttp::ProxySource::Fixed(Arc::new(gohttp::proxy::Config::new(&none))),
        );
        let send = tokio::spawn(async move {
            client
                .send_until(
                    "{}".into(),
                    None,
                    Some(Instant::now() + Duration::from_secs(30)),
                )
                .await
        });
        tokio::task::spawn_blocking(move || request_seen.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("join")
            .expect("the request never arrived");
        let dropped_at = Instant::now();
        send.abort();
        let _ = send.await;
        let closed_at =
            tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(10)))
                .await
                .expect("join")
                .expect("the connection stayed open");
        assert!(
            closed_at.duration_since(dropped_at) < Duration::from_secs(2),
            "{:?}",
            closed_at.duration_since(dropped_at)
        );
    }

    /// One e-mail scenario of tools/outbound-vectors.go as its child
    /// process runs it: SendPreparedCategoryEmail `sends` times, 150 ms
    /// apart, over one client.
    fn run_email(sc: &testwire::Scenario, fakes: &testwire::Fakes) -> Vec<String> {
        let env = gohttp::proxy::Env {
            http_proxy: fakes.sub(&sc.http_proxy),
            https_proxy: fakes.sub(&sc.https_proxy),
            no_proxy: fakes.sub(&sc.no_proxy),
            cgi: false,
        };
        let client = Client::for_test(
            " 're_test_key' ",
            &fakes.sub(&sc.url),
            gohttp::ProxySource::Fixed(Arc::new(gohttp::proxy::Config::new(&env))),
        );
        let mut out = Vec::new();
        for i in 0..sc.sends {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(150));
            }
            let key = if i > 0 {
                format!("key-{i}")
            } else {
                String::new()
            };
            let body = crate::email::request_json(
                "HiChat <noreply@example.test>",
                "user@example.test",
                &format!("S <{i}>"),
                "<p>hi & bye</p>",
                "",
            );
            let deadline =
                (sc.timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(sc.timeout_ms));
            let url = client.url.clone().expect("url");
            out.push(match client.send_blocking(body, &key, deadline) {
                // Sender::send_prepared's check.
                Ok(id) if id.is_empty() => "err category delivery unconfirmed".to_string(),
                Ok(id) => format!("id {id}"),
                // idempotencyTransport's error under Client.Do's url.Error.
                Err(SendError::Immutable) => format!(
                    "err {}",
                    fakes.norm(
                        &gohttp::url_error(
                            "POST",
                            &url,
                            Cause::new("provider rejected immutable email payload")
                        )
                        .text()
                    )
                ),
                Err(SendError::Failed(text)) => format!("err {}", fakes.norm(&text)),
            });
        }
        out
    }

    /// The Resend client against Go's (resend-go over http.DefaultTransport):
    /// every scenario's requests as the provider or the proxy saw them, and
    /// what each send returned.
    ///
    /// One difference is expected and written into the comparison: Go
    /// offers `h2` before `http/1.1` in its TLS hello, this client offers
    /// `http/1.1` only (parity-notes/w9-outbound.md).
    #[test]
    fn email_wire_matches_go() {
        let all = testwire::scenarios("email");
        assert!(all.len() >= 28, "{} email scenarios", all.len());
        let mut failed = Vec::new();
        for sc in &all {
            let fakes = sc.start();
            let got = run_email(sc, &fakes);
            let wire = fakes.finish();
            let want: Vec<(usize, usize, Vec<u8>)> = sc
                .expect
                .iter()
                .map(|(l, c, b)| {
                    let text = String::from_utf8_lossy(b).into_owned();
                    let b = if text.starts_with("sni=") {
                        text.replace("alpn=h2,http/1.1", "alpn=http/1.1")
                            .into_bytes()
                    } else {
                        b.clone()
                    };
                    (*l, *c, b)
                })
                .collect();
            let show = |v: &[(usize, usize, Vec<u8>)]| -> Vec<String> {
                v.iter()
                    .map(|(l, c, b)| format!("{l}/{c} {:?}", String::from_utf8_lossy(b)))
                    .collect()
            };
            if got != sc.results {
                failed.push(format!(
                    "{}: results\n  rust {got:#?}\n  go   {:#?}",
                    sc.name, sc.results
                ));
            }
            if wire != want {
                failed.push(format!(
                    "{}: wire\n  rust {:#?}\n  go   {:#?}",
                    sc.name,
                    show(&wire),
                    show(&want)
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn responses_parse() {
        let r = parse_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"id\":\"x\"}\n",
            false,
        )
        .unwrap();
        assert_eq!(r.0, 200);
        assert_eq!(r.2, b"{\"id\":\"x\"}\n");
        let r = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
            false,
        )
        .unwrap();
        assert_eq!(r.2, b"abc");
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", true).is_err());
    }
}
