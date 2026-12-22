//! The Resend HTTP API client as pkg/email/email.go drives resend-go v3.17.0:
//! `POST {RESEND_BASE_URL}emails` with the SDK's headers and a body written
//! by json.Encoder (HTML escapes and a trailing newline) and sent chunked,
//! as Go sends a body resend-go gives it without a length, a one-minute client
//! timeout, any 2xx as success and the 409 `invalid_idempotent_request`
//! answer kept apart (idempotencyTransport).
//!
//! RESEND_BASE_URL is read once at start, as resend-go reads it into a
//! package variable (default `https://api.resend.com/`). HTTP/1.1 is spoken
//! directly, over rustls for https, with `Accept-Encoding: gzip` and a gzip
//! answer unzipped as Go's Transport does; differences from Go's net/http
//! client (no redirects followed, one connection per request) are listed in
//! the parity notes.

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

#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub(crate) tls: bool,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// The Host header: the authority as written.
    pub(crate) authority: String,
    pub(crate) path: String,
}

/// url.Parse(base).Parse("emails") for the http(s) forms the SDK can use.
fn resolve(base: &str) -> Result<Target, String> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| format!("unsupported protocol scheme in {base:?}"))?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        other => return Err(format!("unsupported protocol scheme {other:?}")),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let mut path = &rest[end..];
    if let Some(i) = path.find(['?', '#']) {
        path = &path[..i];
    }
    let authority = authority.rsplit('@').next().unwrap_or("");
    if authority.is_empty() {
        return Err("no Host in request URL".into());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6.split_once(']').ok_or("bad host")?;
        (h.to_string(), tail.strip_prefix(':').unwrap_or(""))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p),
            None => (authority.to_string(), ""),
        }
    };
    let port = if port.is_empty() {
        if tls { 443 } else { 80 }
    } else {
        port.parse().map_err(|_| format!("invalid port {port:?}"))?
    };
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    Ok(Target {
        tls,
        host,
        port,
        authority: authority.to_string(),
        path: format!("{dir}emails"),
    })
}

/// The configured client: the API key as NewCustomClient trims it.
#[derive(Clone)]
pub struct Client {
    api_key: String,
    target: Result<Target, String>,
}

impl Client {
    pub fn new(api_key: &str, base_url: &str) -> Client {
        Client {
            api_key: api_key.trim().trim_matches('\'').to_string(),
            target: resolve(base_url),
        }
    }

    /// Emails.SendWithContext / SendWithOptions: the provider's email id
    /// ("" when a 2xx carried none, or no body for 204).
    pub async fn send(
        &self,
        body: String,
        idempotency_key: Option<String>,
        timeout: Duration,
    ) -> Result<String, SendError> {
        let target = self.target.clone().map_err(SendError::Failed)?;
        let proxy = proxy_for(&target).map_err(SendError::Failed)?;
        // Through an HTTP proxy a plain-http request names the whole URL.
        let line_target = match (&proxy, target.tls) {
            (Some(_), false) => format!("http://{}{}", target.authority, target.path),
            _ => target.path.clone(),
        };
        let request = request_bytes(
            &line_target,
            &target.authority,
            &self.api_key,
            idempotency_key.as_deref(),
            &body,
        );
        let timeout = timeout.min(CLIENT_TIMEOUT);
        let deadline = Instant::now() + timeout;
        let job = tokio::task::spawn_blocking(move || {
            exchange(&target, proxy.as_ref(), &request, deadline)
        });
        let (status, head, payload) = match tokio::time::timeout(timeout, job).await {
            Ok(Ok(r)) => r.map_err(SendError::Failed)?,
            Ok(Err(e)) => return Err(SendError::Failed(e.to_string())),
            Err(_) => return Err(SendError::Failed("context deadline exceeded".into())),
        };
        if status == 409 {
            // idempotencyTransport: only a complete body up to 64 KiB is read
            // for the sentinel name.
            if payload.len() <= 65536
                && let Some(crate::gojson::Value::Object(m)) =
                    crate::gojson::parse_document(&payload)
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
        if !(200..300).contains(&status) {
            return Err(SendError::Failed(provider_error(status, &head, &payload)));
        }
        if status == 204 {
            return Ok(String::new());
        }
        let (fields, res) = crate::gojson::decode(&payload, &[("id", crate::gojson::Kind::Str)]);
        if res.is_err() {
            return Err(SendError::Failed("undecodable provider response".into()));
        }
        Ok(fields[0].string())
    }
}

/// The request as net/http writes resend-go's: Host, User-Agent, the
/// transfer header, the SDK's headers in sorted order, then the Transport's
/// own Accept-Encoding. resend-go hands the body over as an io.NopCloser
/// with no length, so Go sends it chunked, the whole document as one chunk
/// (captured from the Go server: `Transfer-Encoding: chunked`, then
/// `{hex length}\r\n{body}\r\n0\r\n\r\n`). `Connection: close` is this
/// client's own: it uses one connection per request.
fn request_bytes(
    line_target: &str,
    authority: &str,
    api_key: &str,
    idempotency_key: Option<&str>,
    body: &str,
) -> Vec<u8> {
    let mut head = format!(
        "POST {line_target} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: {USER_AGENT}\r\nTransfer-Encoding: chunked\r\nAccept: application/json\r\nAuthorization: Bearer {api_key}\r\nContent-Type: application/json\r\n"
    );
    if let Some(k) = idempotency_key.filter(|k| !k.is_empty()) {
        head.push_str(&format!("Idempotency-Key: {k}\r\n"));
    }
    // net/http's Transport asks for gzip itself and unzips the answer.
    head.push_str("Accept-Encoding: gzip\r\nConnection: close\r\n\r\n");
    let mut request = head.into_bytes();
    if !body.is_empty() {
        request.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
        request.extend_from_slice(body.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");
    request
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)] // the provider sqlx itself uses
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            Arc::new(
                rustls::ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .expect("default protocol versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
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

/// The first value of a response header (canonical-name lookup, as
/// http.Header.Get does), or "".
pub(crate) fn header(head: &str, name: &str) -> String {
    head.split("\r\n")
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default()
}

/// resend-go's handleError text for a non-2xx answer: the JSON `message`
/// when the body decodes (Content-Type starting application/json), else
/// resp.Status.
fn provider_error(status: u16, head: &str, body: &[u8]) -> String {
    use crate::gojson::{Kind, decode};
    let status_text = head
        .split("\r\n")
        .next()
        .and_then(|l| l.split_once(' '))
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| status.to_string());
    let json = header(head, "content-type").starts_with("application/json");
    let message = |spec: &[(&str, Kind)], at: usize| -> String {
        if !json {
            return status_text.clone();
        }
        let (fields, res) = decode(body, spec);
        if res.is_err() {
            return status_text.clone();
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

    #[test]
    fn base_url_resolves_like_net_url() {
        let t = resolve("https://api.resend.com/").unwrap();
        assert!(t.tls);
        assert_eq!(
            (t.host.as_str(), t.port, t.path.as_str()),
            ("api.resend.com", 443, "/emails")
        );
        let t = resolve("http://127.0.0.1:9999").unwrap();
        assert_eq!(
            (t.port, t.path.as_str(), t.authority.as_str()),
            (9999, "/emails", "127.0.0.1:9999")
        );
        let t = resolve("http://h/v1/x?q=1").unwrap();
        assert_eq!(t.path, "/v1/emails");
        assert!(resolve("ftp://h/").is_err());
    }

    #[test]
    fn request_is_chunked_as_go_sends_it() {
        // The bytes the Go server sent for a ban notice, with this client's
        // Connection header added (captured with a raw TCP listener).
        let body = "{\"from\":\"mqvi <a@b.c>\",\"to\":[\"x@y.z\"]}\n";
        let got = request_bytes("/emails", "127.0.0.1:9884", "re_test_key", None, body);
        let want = format!(
            "POST /emails HTTP/1.1\r\nHost: 127.0.0.1:9884\r\nUser-Agent: resend-go/3.17.0\r\nTransfer-Encoding: chunked\r\nAccept: application/json\r\nAuthorization: Bearer re_test_key\r\nContent-Type: application/json\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        );
        assert_eq!(String::from_utf8(got).unwrap(), want);
        // The chunk size is in bytes, in lower-case hex, also past 32 KiB.
        let big = "é".repeat(21_146);
        let got = request_bytes("/emails", "h", "k", Some("key-1"), &big);
        let text = String::from_utf8(got).unwrap();
        assert!(text.contains(
            "Content-Type: application/json\r\nIdempotency-Key: key-1\r\nAccept-Encoding: gzip\r\n"
        ));
        assert!(!text.to_ascii_lowercase().contains("content-length"));
        let payload = &text[text.find("\r\n\r\n").unwrap() + 4..];
        assert!(payload.starts_with("a534\r\n"));
        assert!(payload.ends_with("é\r\n0\r\n\r\n"));
        // An empty idempotency key sets no header.
        let none = String::from_utf8(request_bytes("/emails", "h", "k", Some(""), "{}\n")).unwrap();
        assert!(!none.contains("Idempotency-Key"));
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
