//! The link preview's HTTP client: Go's `http.Client` as NewLinkPreviewService
//! builds it, over blocking sockets (run it inside `spawn_blocking`).
//!
//! - The dialer allows ports 80 and 443 only, resolves the host and refuses
//!   the target when any address is private or reserved (isPrivateIP), then
//!   dials the first address with a 5-second timeout.
//! - Two redirects at most (301, 302, 303, 307, 308 with a Location): Go's
//!   CheckRedirect refuses once `via` holds maxRedirects (3) requests; each
//!   target's host is resolved and checked again before it is dialled.
//! - 8 seconds for the whole exchange, body included; TLS 1.2 or later.
//! - No keep-alive (`Connection: close`), HTTP/1.1 only, no proxy.
//!
//! Differences from Go's transport: no `Accept-Encoding: gzip` (Go asks for
//! gzip and inflates it; there is no inflater in this crate), the web PKI
//! roots come from webpki-roots instead of the system store, and IDN hosts
//! are not converted to punycode.

use super::gourl::{self, Url};
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchErr {
    /// errPreviewBlocked: a policy refusal, never cached.
    Blocked(String),
    /// A net.Error that timed out, or a deadline: 504.
    Timeout,
    /// Anything else: 502, cached as a failed fetch.
    Upstream(String),
}

pub type FetchResult<T> = Result<T, FetchErr>;

fn upstream(e: impl std::fmt::Display) -> FetchErr {
    FetchErr::Upstream(e.to_string())
}

/// The reserved ranges Go adds to net.IP's own checks.
const RESERVED_V4: &[(Ipv4Addr, u8)] = &[
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

/// isPrivateIP, with net.IP's IsLoopback, IsPrivate, IsLinkLocalUnicast,
/// IsLinkLocalMulticast, IsMulticast and IsUnspecified (each of which sees
/// an IPv4-mapped IPv6 address as IPv4).
pub fn is_private_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 127
                || o[0] == 10
                || (o[0] == 172 && o[1] & 0xf0 == 16)
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 224 && o[1] == 0 && o[2] == 0)
                || o[0] & 0xf0 == 224
                || v4.is_unspecified()
            {
                return true;
            }
            let n = u32::from(v4);
            RESERVED_V4.iter().any(|(net, bits)| {
                let mask = u32::MAX << (32 - u32::from(*bits));
                n & mask == u32::from(*net) & mask
            })
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback()
                || s[0] & 0xfe00 == 0xfc00
                || s[0] & 0xffc0 == 0xfe80
                || (s[0] & 0xff0f == 0xff02)
                || s[0] & 0xff00 == 0xff00
                || v6.is_unspecified()
        }
    }
}

/// net.DefaultResolver.LookupIPAddr: an IP literal is itself.
fn lookup(host: &str) -> FetchResult<Vec<IpAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    if host.is_empty() {
        return Err(upstream("DNS lookup failed: no such host"));
    }
    let addrs = (host, 0)
        .to_socket_addrs()
        .map_err(|e| upstream(format!("DNS lookup failed: {e}")))?;
    let ips: Vec<IpAddr> = addrs.map(|a| a.ip()).collect();
    if ips.is_empty() {
        return Err(upstream("DNS lookup failed: no such host"));
    }
    Ok(ips)
}

/// The CheckRedirect host check: a lookup failure is an upstream error, a
/// private address a refusal.
fn check_host(host: &str) -> FetchResult<()> {
    let ips = lookup(host).map_err(|e| match e {
        FetchErr::Upstream(m) => FetchErr::Upstream(format!("redirect {m}")),
        other => other,
    })?;
    if ips.into_iter().any(is_private_ip) {
        return Err(FetchErr::Blocked("private redirect target".into()));
    }
    Ok(())
}

/// ring, the provider sqlx already links; it has no post-quantum key
/// exchange, which rustls marks deprecated.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

static TLS: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(ring_provider()))
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
});

/// The time left before the client's deadline, or a timeout.
fn remaining(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"));
    }
    Ok(left)
}

/// A TCP stream whose every read and write is bounded by the deadline.
struct Timed {
    sock: TcpStream,
    deadline: Instant,
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.sock
            .set_read_timeout(Some(remaining(self.deadline)?))?;
        self.sock.read(buf)
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sock
            .set_write_timeout(Some(remaining(self.deadline)?))?;
        self.sock.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sock.flush()
    }
}

enum Conn {
    Plain(Timed),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, Timed>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => match s.read(buf) {
                // A peer that closes without close_notify: the end of the body.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn io_err(e: io::Error) -> FetchErr {
    if is_timeout(&e) {
        FetchErr::Timeout
    } else {
        upstream(e)
    }
}

/// The response body as Go's transport frames it.
enum Framing {
    Length(u64),
    Chunked { left: u64, done: bool },
    Close,
}

pub struct Body {
    conn: io::BufReader<Conn>,
    framing: Framing,
}

impl Body {
    fn chunk_line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        self.conn.read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "chunk"));
        }
        Ok(String::from_utf8_lossy(&line).trim_end().to_string())
    }
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match &mut self.framing {
            Framing::Close => self.conn.read(buf),
            Framing::Length(left) => {
                if *left == 0 {
                    return Ok(0);
                }
                let want = buf.len().min(*left as usize);
                let n = self.conn.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "body"));
                }
                if let Framing::Length(left) = &mut self.framing {
                    *left -= n as u64;
                }
                Ok(n)
            }
            Framing::Chunked { .. } => loop {
                let (left, done) = match self.framing {
                    Framing::Chunked { left, done } => (left, done),
                    _ => unreachable!(),
                };
                if done {
                    return Ok(0);
                }
                if left == 0 {
                    let line = self.chunk_line()?;
                    let size = line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid byte in chunk length")
                    })?;
                    if size == 0 {
                        self.framing = Framing::Chunked {
                            left: 0,
                            done: true,
                        };
                        return Ok(0);
                    }
                    self.framing = Framing::Chunked {
                        left: size,
                        done: false,
                    };
                    continue;
                }
                let want = buf.len().min(left as usize);
                let n = self.conn.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "chunk"));
                }
                let left = left - n as u64;
                if left == 0 {
                    // The CRLF after the chunk data.
                    let line = self.chunk_line()?;
                    if !line.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "malformed chunk",
                        ));
                    }
                }
                self.framing = Framing::Chunked { left, done: false };
                return Ok(n);
            },
        }
    }
}

pub struct Response {
    pub status: u16,
    headers: Vec<(String, Vec<u8>)>,
    pub body: Body,
}

impl Response {
    /// Header.Get: the first value, "" when absent.
    pub fn header(&self, name: &str) -> Vec<u8> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }
}

/// The client: the SSRF policy can be turned off for tests against a local
/// server, as Go's newLinkPreviewServiceForTest swaps the client.
#[derive(Clone, Copy)]
pub struct Client {
    pub allow_private: bool,
}

const MAX_REDIRECTS: usize = 3;

impl Client {
    /// client.Do(GET url) with the redirect policy; the deadline is the
    /// client's 8-second Timeout (or the flight's, if sooner).
    pub fn get(
        &self,
        url: &Url,
        headers: &[(&str, &[u8])],
        deadline: Instant,
    ) -> FetchResult<Response> {
        let mut current = url.clone();
        let mut sent: Vec<Url> = Vec::new();
        loop {
            let mut hop_headers: Vec<(&str, Vec<u8>)> =
                headers.iter().map(|(k, v)| (*k, v.to_vec())).collect();
            if let Some(prev) = sent.last() {
                // refererForURL: never from https to http, user info stripped.
                if !(prev.scheme == b"https" && current.scheme == b"http") {
                    let mut r = prev.clone();
                    r.user = None;
                    r.fragment.clear();
                    r.raw_fragment.clear();
                    hop_headers.push(("Referer", r.string()));
                }
            }
            let resp = self.send(&current, &hop_headers, deadline)?;
            sent.push(current.clone());
            if !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                return Ok(resp);
            }
            let loc = resp.header("Location");
            if loc.is_empty() {
                return Ok(resp);
            }
            let next = current
                .parse_ref(&loc)
                .ok_or_else(|| upstream("failed to parse Location header"))?;
            if sent.len() >= MAX_REDIRECTS {
                return Err(upstream(format!(
                    "too many redirects (max {MAX_REDIRECTS})"
                )));
            }
            if !self.allow_private {
                check_host(&String::from_utf8_lossy(&next.hostname()))?;
            }
            current = next;
        }
    }

    /// One request on a fresh connection.
    fn send(
        &self,
        url: &Url,
        headers: &[(&str, Vec<u8>)],
        deadline: Instant,
    ) -> FetchResult<Response> {
        let https = match url.scheme.as_slice() {
            b"http" => false,
            b"https" => true,
            _ => return Err(upstream("unsupported protocol scheme")),
        };
        if url.host.is_empty() {
            return Err(upstream("no Host in request URL"));
        }
        let host = String::from_utf8_lossy(&url.hostname()).into_owned();
        let mut port = String::from_utf8_lossy(&url.port()).into_owned();
        if port.is_empty() {
            port = if https { "443" } else { "80" }.to_string();
        }
        // The DialContext policy.
        if !self.allow_private && port != "80" && port != "443" {
            return Err(FetchErr::Blocked(format!("port {port} not allowed")));
        }
        let ips = lookup(&host)?;
        if !self.allow_private && ips.iter().any(|ip| is_private_ip(*ip)) {
            return Err(FetchErr::Blocked("private target".into()));
        }
        let port_n: u16 = port.parse().map_err(|_| upstream("invalid port"))?;
        let dial = remaining(deadline)
            .map_err(io_err)?
            .min(Duration::from_secs(5));
        let sock =
            TcpStream::connect_timeout(&SocketAddr::new(ips[0], port_n), dial).map_err(io_err)?;
        let timed = Timed { sock, deadline };
        let mut conn = if https {
            let name = rustls::pki_types::ServerName::try_from(host.clone())
                .map_err(upstream)?
                .to_owned();
            let tls = rustls::ClientConnection::new(TLS.clone(), name).map_err(upstream)?;
            Conn::Tls(Box::new(rustls::StreamOwned::new(tls, timed)))
        } else {
            Conn::Plain(timed)
        };
        let mut req = Vec::new();
        req.extend(b"GET ");
        req.extend(url.request_uri());
        req.extend(b" HTTP/1.1\r\nHost: ");
        req.extend(&url.host);
        req.extend(b"\r\n");
        let has_ua = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("User-Agent"));
        if !has_ua {
            req.extend(b"User-Agent: Go-http-client/1.1\r\n");
        }
        for (k, v) in headers {
            req.extend(k.as_bytes());
            req.extend(b": ");
            req.extend(v);
            req.extend(b"\r\n");
        }
        req.extend(b"Connection: close\r\n\r\n");
        conn.write_all(&req).map_err(io_err)?;
        conn.flush().map_err(io_err)?;
        let mut reader = io::BufReader::new(conn);
        loop {
            let (status, headers) = read_head(&mut reader)?;
            // 1xx answers before the real one are skipped (101 is final).
            if (100..200).contains(&status) && status != 101 {
                continue;
            }
            let te = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("Transfer-Encoding"))
                .map(|(_, v)| String::from_utf8_lossy(v).to_ascii_lowercase());
            let cl = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
                .map(|(_, v)| String::from_utf8_lossy(v).trim().to_string());
            let framing = if status == 204 || status == 304 {
                Framing::Length(0)
            } else if te.is_some_and(|t| t.contains("chunked")) {
                Framing::Chunked {
                    left: 0,
                    done: false,
                }
            } else if let Some(cl) = cl {
                Framing::Length(cl.parse().map_err(|_| upstream("bad Content-Length"))?)
            } else {
                Framing::Close
            };
            return Ok(Response {
                status,
                headers,
                body: Body {
                    conn: reader,
                    framing,
                },
            });
        }
    }
}

/// The status line and header block (textproto: "\r\n" or "\n" line ends).
/// Response header fields, names canonicalized.
type Headers = Vec<(String, Vec<u8>)>;

fn read_head(r: &mut io::BufReader<Conn>) -> FetchResult<(u16, Headers)> {
    let mut line = Vec::new();
    let mut read_line = |r: &mut io::BufReader<Conn>| -> FetchResult<Vec<u8>> {
        line.clear();
        r.read_until(b'\n', &mut line).map_err(io_err)?;
        if !line.ends_with(b"\n") {
            return Err(upstream("unexpected EOF reading the response"));
        }
        let mut l = line.clone();
        l.pop();
        if l.ends_with(b"\r") {
            l.pop();
        }
        Ok(l)
    };
    let status_line = read_line(r)?;
    let text = String::from_utf8_lossy(&status_line).into_owned();
    let mut parts = text.splitn(3, ' ');
    let proto = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/") || code.len() != 3 {
        return Err(upstream("malformed HTTP response"));
    }
    let status: u16 = code
        .parse()
        .map_err(|_| upstream("malformed HTTP status code"))?;
    let mut headers = Vec::new();
    loop {
        let l = read_line(r)?;
        if l.is_empty() {
            break;
        }
        let Some(colon) = l.iter().position(|&c| c == b':') else {
            return Err(upstream("malformed MIME header line"));
        };
        let key = String::from_utf8_lossy(&l[..colon]).trim().to_string();
        let mut v = &l[colon + 1..];
        while let [b' ' | b'\t', rest @ ..] = v {
            v = rest;
        }
        while let [rest @ .., b' ' | b'\t'] = v {
            v = rest;
        }
        headers.push((key, v.to_vec()));
    }
    Ok((status, headers))
}

/// A reader of at most `n` bytes (io.LimitReader).
pub struct Limit<R: Read> {
    pub inner: R,
    pub left: u64,
}

impl<R: Read> Read for Limit<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.left as usize);
        let n = self.inner.read(&mut buf[..want])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Parses a raw URL as http.NewRequest does.
pub fn request_url(raw: &[u8]) -> FetchResult<Url> {
    gourl::parse(raw).ok_or_else(|| upstream("create request: invalid URL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ranges() {
        for (ip, want) in [
            ("127.0.0.1", true),
            ("10.1.2.3", true),
            ("172.16.0.1", true),
            ("172.32.0.1", false),
            ("192.168.1.1", true),
            ("169.254.169.254", true),
            ("224.0.0.1", true),
            ("239.1.1.1", true),
            ("0.0.0.0", true),
            ("100.64.0.1", true),
            ("100.128.0.1", false),
            ("198.19.255.255", true),
            ("203.0.113.9", true),
            ("250.0.0.1", true),
            ("8.8.8.8", false),
            ("::1", true),
            ("::", true),
            ("fc00::1", true),
            ("fe80::1", true),
            ("ff02::1", true),
            ("ff0e::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:100.64.0.1", true),
            ("2001:4860:4860::8888", false),
        ] {
            assert_eq!(is_private_ip(ip.parse().unwrap()), want, "{ip}");
        }
    }
}
