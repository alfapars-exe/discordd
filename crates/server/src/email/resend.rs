//! The Resend HTTP API client as pkg/email/email.go drives resend-go v3.17.0:
//! `POST {RESEND_BASE_URL}emails` with the SDK's headers and a body written
//! by json.Encoder (HTML escapes and a trailing newline), a one-minute client
//! timeout, any 2xx as success and the 409 `invalid_idempotent_request`
//! answer kept apart (idempotencyTransport).
//!
//! RESEND_BASE_URL is read once at start, as resend-go reads it into a
//! package variable (default `https://api.resend.com/`). HTTP/1.1 is spoken
//! directly, over rustls for https; differences from Go's net/http client
//! (no `Accept-Encoding: gzip`, no redirects followed, one connection per
//! request) are listed in the parity notes.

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

#[derive(Debug, Clone)]
struct Target {
    tls: bool,
    host: String,
    port: u16,
    /// The Host header: the authority as written.
    authority: String,
    path: String,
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
        let mut head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nContent-Length: {}\r\nAccept: application/json\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\n",
            target.path,
            target.authority,
            body.len(),
            self.api_key
        );
        if let Some(k) = idempotency_key.filter(|k| !k.is_empty()) {
            head.push_str(&format!("Idempotency-Key: {k}\r\n"));
        }
        head.push_str("Connection: close\r\n\r\n");
        let mut request = head.into_bytes();
        request.extend_from_slice(body.as_bytes());
        let timeout = timeout.min(CLIENT_TIMEOUT);
        let deadline = Instant::now() + timeout;
        let job = tokio::task::spawn_blocking(move || exchange(&target, &request, deadline));
        let (status, content_type, payload) = match tokio::time::timeout(timeout, job).await {
            Ok(Ok(r)) => r.map_err(SendError::Failed)?,
            Ok(Err(e)) => return Err(SendError::Failed(e.to_string())),
            Err(_) => return Err(SendError::Failed("context deadline exceeded".into())),
        };
        let _ = content_type;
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
            return Err(SendError::Failed(format!("provider status {status}")));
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
fn exchange(
    target: &Target,
    request: &[u8],
    deadline: Instant,
) -> Result<(u16, String, Vec<u8>), String> {
    let addrs: Vec<_> = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    let mut last = String::from("no address");
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, remaining(deadline)?) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e.to_string(),
        }
    }
    let tcp = stream.ok_or(last)?;
    tcp.set_read_timeout(Some(remaining(deadline)?))
        .map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(remaining(deadline)?))
        .map_err(|e| e.to_string())?;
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
        let mut tcp = tcp;
        tcp.write_all(request).map_err(|e| e.to_string())?;
        read_all(&mut tcp, &mut raw, deadline)?;
    }
    parse_response(&raw, true)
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
