//! The signal WebSocket as gorilla/websocket's `DefaultDialer` and `Conn`
//! make it for server-sdk-go (plan-v2 §5.2, §5.3):
//!
//! - dial: `ws`/`wss` only and no user info ("malformed ws or wss URL");
//!   the 45 s handshake timeout under the caller's deadline; the proxy of
//!   http.ProxyFromEnvironment (HTTP CONNECT as gorilla writes it, an HTTPS
//!   proxy over TLS, SOCKS5); TLS (rustls with ring and the system roots,
//!   no ALPN) to the server; the upgrade request with Go's header order;
//!   the 101 checks ("websocket: bad handshake"); bytes that came with the
//!   101 are kept for the first frame.
//! - frames: client frames are masked; a message is written in frames of at
//!   most 4096 bytes (gorilla's write buffer); a ping is answered with a
//!   pong carrying its payload; a close with the code alone (nothing for a
//!   close without a status); protocol errors are answered with a 1002
//!   close carrying gorilla's text; no read limit, but a frame length past
//!   2^63-1 and a message length that overflows int64 are "websocket: read
//!   limit exceeded"; a data payload is read as it arrives, never allocated
//!   from the length the frame claims; text frames are not checked for
//!   UTF-8; the end of the connection, TLS without close_notify included,
//!   is a 1006 "unexpected EOF".
//! - writes: a message's frames go out together (the SDK's SendMessage
//!   lock, signaltransport_websocket.go:164-166), control frames between
//!   them as gorilla's WriteControl may; the first write error is sticky
//!   (gorilla's writeErr), a sent close makes it "websocket: close sent".
//! - close: like `Conn.Close` it sends no close frame; over TLS a
//!   close_notify goes out first.
//!
//! A [`Conn`] also comes from an upgraded request ([`Conn::server`], for the
//! music worker's two sockets), as gorilla's `Upgrader` makes one: frames go
//! out unmasked and must come in masked, a message past the read limit is
//! answered with a 1009 close, and the read deadline is moved by a pong
//! alone.
//!
//! The framing is written here rather than taken from tokio-tungstenite
//! because tungstenite echoes the close reason and checks UTF-8, where
//! gorilla does neither.

use crate::gohttp::proxy;
use crate::msgextras::gourl::Url;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

/// DefaultDialer.HandshakeTimeout.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
pub const ERR_MALFORMED_URL: &str = "malformed ws or wss URL";
pub const ERR_BAD_HANDSHAKE: &str = "websocket: bad handshake";
/// errWriteTimeout (conn.go:176).
const ERR_WRITE_TIMEOUT: &str = "websocket: write timeout";
pub const ERR_CLOSE_SENT: &str = "websocket: close sent";
/// gorilla's write buffer: the payload of one frame at most.
const WRITE_CHUNK: usize = 4096;
/// The fixed GUID of RFC 6455's accept key.
const KEY_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub const TEXT: u8 = 1;
pub const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

/// Anything the signal connection runs over: TCP, TLS over TCP, TLS over
/// TLS (an HTTPS proxy).
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type BoxIo = Box<dyn Io>;

/// Where the dial looks for a proxy.
#[allow(dead_code)] // tests and examples/lk-join.rs
#[derive(Clone)]
pub enum Proxies {
    /// http.ProxyFromEnvironment (read once per process).
    Environment,
    /// A fixed configuration (tests).
    Fixed(Arc<proxy::Config>),
    /// http.ProxyURL: this proxy for every request (tests).
    Url(Arc<Url>),
    /// No proxy.
    None,
}

/// The dialer: gorilla's DefaultDialer.
#[derive(Clone)]
pub struct Dialer {
    pub proxies: Proxies,
    pub roots: Arc<rustls::RootCertStore>,
    pub handshake_timeout: Duration,
}

impl Default for Dialer {
    fn default() -> Dialer {
        Dialer {
            proxies: Proxies::Environment,
            roots: crate::gohttp::roots::system(),
            handshake_timeout: HANDSHAKE_TIMEOUT,
        }
    }
}

/// A failed dial: Go's error text, and the HTTP response when there was
/// one (status and up to 1024 bytes of its body, which Go only logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialError {
    pub text: String,
    pub status: Option<u16>,
    pub body: Vec<u8>,
}

impl DialError {
    fn new(text: impl Into<String>) -> DialError {
        DialError {
            text: text.into(),
            status: None,
            body: Vec::new(),
        }
    }
}

impl From<String> for DialError {
    fn from(text: String) -> DialError {
        DialError::new(text)
    }
}

/// gorilla's checks of the URL it is given: parsed, ws or wss, no user
/// info.
pub fn check_url(raw: &str) -> Result<Url, String> {
    let u = super::url::parse_url(raw)?;
    if !matches!(u.scheme.as_slice(), b"ws" | b"wss") || u.user.is_some() {
        return Err(ERR_MALFORMED_URL.into());
    }
    Ok(u)
}

/// computeAcceptKey.
pub fn accept_key(key: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(key.as_bytes());
    h.update(KEY_GUID);
    B64.encode(h.finalize())
}

fn challenge_key() -> String {
    let mut k = [0u8; 16];
    getrandom::fill(&mut k).expect("random");
    B64.encode(k)
}

/// hostPortNoPort: the address to dial (default port by scheme) and the
/// host for TLS.
fn host_port(u: &Url) -> (String, String) {
    let host = String::from_utf8_lossy(&u.host).into_owned();
    let colon = host.rfind(':');
    let bracket = host.rfind(']');
    if colon.is_some_and(|c| bracket.is_none_or(|b| c > b)) {
        let c = colon.unwrap_or_default();
        (host.clone(), host[..c].to_string())
    } else {
        let port = match u.scheme.as_slice() {
            b"https" | b"wss" => ":443",
            _ => ":80",
        };
        (format!("{host}{port}"), host)
    }
}

/// The address the proxy is dialed at. gorilla's proxyFromURL: an http
/// or https proxy through httpProxyDialer at hostPortNoPort (80 or 443 by
/// scheme); anything else through x/net proxy.FromURL, where socks5 and
/// socks5h are `net.JoinHostPort(u.Hostname(), port)` with port 1080 when
/// the URL has none (x/net proxy/proxy.go:93-98).
pub fn proxy_addr(p: &Url) -> Result<String, String> {
    match p.scheme.as_slice() {
        b"http" | b"https" => Ok(host_port(p).0),
        b"socks5" | b"socks5h" => {
            let host = String::from_utf8_lossy(&p.hostname()).into_owned();
            let mut port = String::from_utf8_lossy(&p.port()).into_owned();
            if port.is_empty() {
                port = "1080".into();
            }
            Ok(join_host_port(&host, &port))
        }
        s => Err(format!(
            "proxy: unknown scheme: {}",
            String::from_utf8_lossy(s)
        )),
    }
}

/// net.JoinHostPort.
fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Request.Write's header values: CR and LF become spaces
/// (headerNewlineToSpace), then textproto.TrimString.
fn wire_header_value(v: &str) -> String {
    v.replace(['\r', '\n'], " ")
        .trim_matches([' ', '\t', '\r', '\n'])
        .to_string()
}

fn io_text(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::TimedOut {
        "i/o timeout".into()
    } else {
        e.to_string()
    }
}

/// The addresses of a TCP connection, for Go's `read tcp L->R:` texts.
#[derive(Clone, Copy)]
struct Addrs {
    local: Option<SocketAddr>,
    remote: Option<SocketAddr>,
}

impl Addrs {
    fn op(&self, op: &str, what: &str) -> String {
        match (self.local, self.remote) {
            (Some(l), Some(r)) => format!("{op} tcp {l}->{r}: {what}"),
            _ => format!("{op} tcp: {what}"),
        }
    }
}

/// Runs `f` until `deadline`, else `on_timeout`.
async fn until<T>(
    deadline: Instant,
    f: impl std::future::Future<Output = Result<T, String>>,
    on_timeout: impl FnOnce() -> String,
) -> Result<T, String> {
    match tokio::time::timeout_at(deadline, f).await {
        Ok(r) => r,
        Err(_) => Err(on_timeout()),
    }
}

/// TcpStream::connect with Go's loopback rule on Windows: a refused local
/// port fails at once (gohttp's fail_fast_on_loopback).
async fn connect(addr: &str) -> std::io::Result<TcpStream> {
    #[cfg(windows)]
    {
        let mut last = None;
        // WSATRY_AGAIN is asked once more within 5 s, as gohttp's `resolve` does.
        let asked = Instant::now();
        let found = match tokio::net::lookup_host(addr).await {
            Err(e)
                if e.raw_os_error() == Some(11002) && asked.elapsed() <= Duration::from_secs(5) =>
            {
                tokio::net::lookup_host(addr).await?
            }
            r => r?,
        };
        for a in found {
            let s = if a.is_ipv4() {
                tokio::net::TcpSocket::new_v4()?
            } else {
                tokio::net::TcpSocket::new_v6()?
            };
            crate::gohttp::fail_fast_on_loopback(&s, &a);
            match s.connect(a).await {
                Ok(s) => return Ok(s),
                Err(e) => last = Some(e),
            }
        }
        Err(last
            .unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no address")))
    }
    #[cfg(not(windows))]
    TcpStream::connect(addr).await
}

async fn tcp(addr: &str, deadline: Instant) -> Result<(TcpStream, Addrs), String> {
    let s = until(
        deadline,
        async {
            connect(addr)
                .await
                .map_err(|e| format!("dial tcp {addr}: {}", io_text(&e)))
        },
        || format!("dial tcp {addr}: i/o timeout"),
    )
    .await?;
    let _ = s.set_nodelay(true);
    // gorilla dials with a zero net.Dialer (client.go:436), whose
    // keep-alive is on: 15 s idle, then 9 probes 15 s apart
    // (net/dial.go, tcpsockopt_*.go).
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(15))
        .with_retries(9);
    let _ = socket2::SockRef::from(&s).set_tcp_keepalive(&probes);
    let addrs = Addrs {
        local: s.local_addr().ok(),
        remote: s.peer_addr().ok(),
    };
    Ok((s, addrs))
}

/// ring, the provider the server already links.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// tls.Client with a default config: system roots, no ALPN, the host as
/// server name (an IP literal is verified as an IP).
async fn tls(
    io: BoxIo,
    host: &str,
    roots: &Arc<rustls::RootCertStore>,
    deadline: Instant,
) -> Result<BoxIo, String> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(ring_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    let name = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let server_name = rustls::pki_types::ServerName::try_from(name)
        .map_err(|_| format!("tls: invalid server name {host:?}"))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let s = until(
        deadline,
        async {
            connector
                .connect(server_name, io)
                .await
                .map_err(|e| e.to_string())
        },
        || "context deadline exceeded".to_string(),
    )
    .await?;
    Ok(Box::new(s))
}

/// A response head: status line parts and headers in order.
struct Head {
    status: u16,
    /// resp.Status: "200 OK".
    status_text: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn get(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map_or("", |(_, v)| v.as_str())
    }
}

/// Reads up to the end of a response head; returns the head bytes and the
/// bytes read past it.
async fn read_head(
    io: &mut BoxIo,
    addrs: Addrs,
    deadline: Instant,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    until(
        deadline,
        async {
            loop {
                if let Some(end) = find_head_end(&buf) {
                    let rest = buf.split_off(end);
                    return Ok((buf, rest));
                }
                let n = io
                    .read(&mut chunk)
                    .await
                    .map_err(|e| addrs.op("read", &io_text(&e)))?;
                if n == 0 {
                    return Err(if buf.is_empty() {
                        "EOF"
                    } else {
                        "unexpected EOF"
                    }
                    .to_string());
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        },
        || addrs.op("read", "i/o timeout"),
    )
    .await
}

/// The end of "\r\n\r\n" (or bare "\n\n", which textproto also accepts).
fn find_head_end(b: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\n' {
            if b.get(i + 1) == Some(&b'\n') {
                return Some(i + 2);
            }
            if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') {
                return Some(i + 3);
            }
        }
        i += 1;
    }
    None
}

/// http.ReadResponse's head parsing, with its error texts for the cases
/// that matter.
fn parse_head(raw: &[u8]) -> Result<Head, String> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let line = lines.next().unwrap_or("");
    let Some((proto, status)) = line.split_once(' ') else {
        return Err(format!("malformed HTTP response {line:?}"));
    };
    let status = status.trim_start_matches(' ');
    let code = status.split(' ').next().unwrap_or("");
    if code.len() != 3 {
        return Err(format!("malformed HTTP status code {code:?}"));
    }
    let Ok(n) = code.parse::<u16>() else {
        return Err(format!("malformed HTTP status code {code:?}"));
    };
    let version_ok = proto
        .strip_prefix("HTTP/")
        .and_then(|v| v.split_once('.'))
        .is_some_and(|(a, b)| a.parse::<u8>().is_ok() && b.parse::<u8>().is_ok());
    if !version_ok {
        return Err(format!("malformed HTTP version {proto:?}"));
    }
    let mut headers = Vec::new();
    for l in lines {
        if l.is_empty() {
            break;
        }
        let Some((k, v)) = l.split_once(':') else {
            return Err(format!("malformed MIME header line: {l}"));
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(Head {
        status: n,
        status_text: status.to_string(),
        headers,
    })
}

/// tokenListContainsValue.
fn token_list_contains(head: &Head, name: &str, value: &str) -> bool {
    head.values(name).any(|v| {
        v.split(',').any(|t| {
            t.trim_matches(|c| c == ' ' || c == '\t')
                .eq_ignore_ascii_case(value)
        })
    })
}

/// httpProxyDialer: CONNECT through an HTTP(S) proxy, as gorilla writes it
/// (Proxy-Authorization only when the proxy URL has a password). Bytes
/// after the proxy's response head are dropped, as gorilla does.
async fn connect_proxy(
    io: &mut BoxIo,
    addrs: Addrs,
    proxy_url: &Url,
    target: &str,
    deadline: Instant,
) -> Result<(), String> {
    let mut req = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nUser-Agent: Go-http-client/1.1\r\n"
    );
    if let Some(user) = &proxy_url.user
        && let Some(pw) = &user.password
    {
        let mut cred = user.username.clone();
        cred.push(b':');
        cred.extend(pw);
        req.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            B64.encode(cred)
        ));
    }
    req.push_str("\r\n");
    until(
        deadline,
        async {
            io.write_all(req.as_bytes())
                .await
                .map_err(|e| addrs.op("write", &io_text(&e)))
        },
        || addrs.op("write", "i/o timeout"),
    )
    .await?;
    let (head, _dropped) = read_head(io, addrs, deadline).await?;
    let head = parse_head(&head)?;
    if head.status != 200 {
        // strings.SplitN(resp.Status, " ", 2)[1]. A status line with no
        // reason phrase makes gorilla panic (index out of range); here it
        // is an empty error text instead.
        return Err(head
            .status_text
            .split_once(' ')
            .map(|(_, t)| t.to_string())
            .unwrap_or_default());
    }
    Ok(())
}

/// x/net internal/socks Addr.String of a "host:port": the IP in Go's form
/// (an IPv4-mapped address as IPv4) or the name. None when splitHostPort
/// fails (pathAddrs then leaves both addresses out of the error).
fn socks_addr(hostport: &str) -> Option<String> {
    let (host, port) = socks_split(hostport).ok()?;
    let host = match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => v6.to_string(),
        },
        Ok(ip) => ip.to_string(),
        Err(_) => host,
    };
    Some(join_host_port(&host, &port.to_string()))
}

/// internal/socks splitHostPort: net.SplitHostPort, then strconv.Atoi and
/// the 1..=65535 check.
fn socks_split(hostport: &str) -> Result<(String, u16), String> {
    let (host, port) = crate::gohttp::idna::split_host_port(hostport.as_bytes())
        .ok_or_else(|| format!("address {hostport}: missing port in address"))?;
    let port = String::from_utf8_lossy(&port).into_owned();
    let n: i64 = port
        .parse()
        .map_err(|_| format!("strconv.Atoi: parsing {port:?}: invalid syntax"))?;
    if !(1..=0xffff).contains(&n) {
        return Err(format!("port number out of range {port}"));
    }
    Ok((String::from_utf8_lossy(&host).into_owned(), n as u16))
}

/// The net.OpError internal/socks wraps every failure in: `socks connect
/// tcp <proxy>-><target>: <err>`, or `socks connect tcp: <err>` when an
/// address does not split.
fn socks_error(proxy: &str, target: &str, err: &str) -> String {
    match (socks_addr(proxy), socks_addr(target)) {
        (Some(p), Some(t)) => format!("socks connect tcp {p}->{t}: {err}"),
        _ => format!("socks connect tcp: {err}"),
    }
}

/// io.ReadFull: "EOF" when nothing came, "unexpected EOF" when part did.
async fn read_full(io: &mut BoxIo, addrs: Addrs, buf: &mut [u8]) -> Result<(), String> {
    let mut n = 0;
    while n < buf.len() {
        match io.read(&mut buf[n..]).await {
            Ok(0) => return Err(if n == 0 { "EOF" } else { "unexpected EOF" }.into()),
            Ok(k) => n += k,
            Err(e) => return Err(addrs.op("read", &io_text(&e))),
        }
    }
    Ok(())
}

/// golang.org/x/net v0.64.0 internal/socks Dialer.connect with the
/// UsernamePassword authenticator of proxy.SOCKS5: methods [0] without
/// user info in the URL, [0, 2] with it (even an empty user name); the
/// method the server picks is then authenticated only when there is user
/// info (0: nothing; 2: user/password; anything else is refused). The
/// target goes as an IPv4 (IPv4-mapped included), IPv6 or name; the reply
/// is checked field by field with x/net's texts. Errors are not wrapped
/// here (see `socks_error`).
async fn socks_connect(
    io: &mut BoxIo,
    addrs: Addrs,
    proxy_url: &Url,
    target: &str,
) -> Result<(), String> {
    let (host, port) = socks_split(target)?;
    let auth = proxy_url
        .user
        .as_ref()
        .map(|u| (u.username.clone(), u.password.clone().unwrap_or_default()));
    let write = |e: std::io::Error| addrs.op("write", &io_text(&e));
    let methods: &[u8] = if auth.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    };
    io.write_all(methods).await.map_err(write)?;
    let mut b = [0u8; 2];
    read_full(io, addrs, &mut b).await?;
    if b[0] != 5 {
        return Err(format!("unexpected protocol version {}", b[0]));
    }
    if b[1] == 0xff {
        return Err("no acceptable authentication methods".into());
    }
    if let Some((user, pw)) = &auth {
        match b[1] {
            0 => {}
            2 => {
                if user.is_empty() || user.len() > 255 || pw.len() > 255 {
                    return Err("invalid username/password".into());
                }
                let mut m = vec![1, user.len() as u8];
                m.extend(user);
                m.push(pw.len() as u8);
                m.extend(pw);
                io.write_all(&m).await.map_err(write)?;
                read_full(io, addrs, &mut b).await?;
                if b[0] != 1 {
                    return Err("invalid username/password version".into());
                }
                if b[1] != 0 {
                    return Err("username/password authentication failed".into());
                }
            }
            m => return Err(format!("unsupported authentication method {m}")),
        }
    }
    let mut m = vec![5, 1, 0];
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            m.push(1);
            m.extend(v4.octets());
        }
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => {
                m.push(1);
                m.extend(v4.octets());
            }
            None => {
                m.push(4);
                m.extend(v6.octets());
            }
        },
        Err(_) => {
            if host.len() > 255 {
                return Err("FQDN too long".into());
            }
            m.push(3);
            m.push(host.len() as u8);
            m.extend(host.as_bytes());
        }
    }
    m.extend(port.to_be_bytes());
    io.write_all(&m).await.map_err(write)?;
    let mut rep = [0u8; 4];
    read_full(io, addrs, &mut rep).await?;
    if rep[0] != 5 {
        return Err(format!("unexpected protocol version {}", rep[0]));
    }
    if rep[1] != 0 {
        return Err(format!("unknown error {}", socks_reply(rep[1])));
    }
    if rep[2] != 0 {
        return Err("non-zero reserved field".into());
    }
    let len = match rep[3] {
        1 => 4 + 2,
        4 => 16 + 2,
        3 => {
            let mut l = [0u8; 1];
            read_full(io, addrs, &mut l).await?;
            usize::from(l[0]) + 2
        }
        t => return Err(format!("unknown address type {t}")),
    };
    let mut rest = vec![0u8; len];
    read_full(io, addrs, &mut rest).await
}

/// internal/socks Reply.String.
fn socks_reply(code: u8) -> String {
    match code {
        0 => "succeeded",
        1 => "general SOCKS server failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        n => return format!("unknown code: {n}"),
    }
    .to_string()
}

impl Dialer {
    /// Dialer.DialContext(ctx, url, {"Authorization": "Bearer " + token}):
    /// `deadline` is the context's.
    pub async fn dial(
        &self,
        url: &str,
        token: &str,
        deadline: Option<Instant>,
    ) -> Result<Conn, DialError> {
        self.dial_with_key(url, token, deadline, &challenge_key())
            .await
    }

    async fn dial_with_key(
        &self,
        url: &str,
        token: &str,
        deadline: Option<Instant>,
        key: &str,
    ) -> Result<Conn, DialError> {
        let mut u = check_url(url)?;
        u.scheme = if u.scheme == b"ws" {
            b"http".to_vec()
        } else {
            b"https".to_vec()
        };
        let handshake = Instant::now() + self.handshake_timeout;
        let deadline = deadline.map_or(handshake, |d| d.min(handshake));

        let proxy_url = match &self.proxies {
            Proxies::None => None,
            Proxies::Environment => proxy::Config::from_environment().proxy_for(&u)?.cloned(),
            Proxies::Fixed(c) => c.proxy_for(&u)?.cloned(),
            Proxies::Url(p) => Some((**p).clone()),
        };
        let (target, target_host) = host_port(&u);
        let (mut io, addrs): (BoxIo, Addrs) = match &proxy_url {
            None => {
                let (s, a) = tcp(&target, deadline).await?;
                (Box::new(s), a)
            }
            Some(p) => {
                let paddr = proxy_addr(p)?;
                let socks = matches!(p.scheme.as_slice(), b"socks5" | b"socks5h");
                let (s, a) = match tcp(&paddr, deadline).await {
                    Ok(c) => c,
                    Err(e) if socks => return Err(socks_error(&paddr, &target, &e).into()),
                    Err(e) => return Err(e.into()),
                };
                let mut io: BoxIo = Box::new(s);
                if socks {
                    // The proxy connection carries the context's deadline
                    // (gorilla sets it on the forward dial's connection).
                    until(deadline, socks_connect(&mut io, a, p, &target), || {
                        a.op("read", "i/o timeout")
                    })
                    .await
                    .map_err(|e| socks_error(&paddr, &target, &e))?;
                } else {
                    if p.scheme == b"https" {
                        let phost = host_port(p).1;
                        io = tls(io, &phost, &self.roots, deadline).await?;
                    }
                    connect_proxy(&mut io, a, p, &target, deadline).await?;
                }
                (io, a)
            }
        };
        if u.scheme == b"https" {
            io = tls(io, &target_host, &self.roots, deadline).await?;
        }

        // Request.Write: the request line, Host, User-Agent, then the
        // header sorted by name, values with CR/LF as spaces and trimmed.
        let host =
            crate::gohttp::idna::punycode_host_port(&u.host).unwrap_or_else(|_| u.host.clone());
        let head = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Go-http-client/1.1\r\nAuthorization: {}\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUpgrade: websocket\r\n\r\n",
            String::from_utf8_lossy(&u.request_uri()),
            String::from_utf8_lossy(&host),
            wire_header_value(&format!("Bearer {token}")),
        );
        until(
            deadline,
            async {
                io.write_all(head.as_bytes())
                    .await
                    .map_err(|e| addrs.op("write", &io_text(&e)))
            },
            || addrs.op("write", "i/o timeout"),
        )
        .await?;
        let (raw, rest) = read_head(&mut io, addrs, deadline).await?;
        let resp = parse_head(&raw)?;
        if resp.status != 101
            || !token_list_contains(&resp, "Upgrade", "websocket")
            || !token_list_contains(&resp, "Connection", "upgrade")
            || resp.get("Sec-Websocket-Accept") != accept_key(key)
        {
            let body = read_body(&mut io, &resp, rest, addrs, deadline).await;
            return Err(DialError {
                text: ERR_BAD_HANDSHAKE.into(),
                status: Some(resp.status),
                body,
            });
        }
        // The dialer offered no extension; gorilla would switch to
        // permessage-deflate if a server answered with it anyway.
        if resp.values("Sec-WebSocket-Extensions").any(|v| {
            v.split(',')
                .any(|e| e.split(';').next().unwrap_or("").trim() == "permessage-deflate")
        }) {
            return Err(DialError::new("websocket: invalid compression negotiation"));
        }
        Ok(Conn::new(io, rest, addrs, None))
    }
}

/// The body of a refused upgrade, for the log: none for 1xx/204/304, else
/// at most 1024 bytes by Content-Length or until the connection ends.
async fn read_body(
    io: &mut BoxIo,
    head: &Head,
    mut have: Vec<u8>,
    addrs: Addrs,
    deadline: Instant,
) -> Vec<u8> {
    if (100..200).contains(&head.status) || head.status == 204 || head.status == 304 {
        return Vec::new();
    }
    if !head.get("Transfer-Encoding").is_empty() {
        return Vec::new();
    }
    let limit = head
        .get("Content-Length")
        .parse::<usize>()
        .map_or(1024, |n| n.min(1024));
    let _ = until(
        deadline,
        async {
            let mut chunk = [0u8; 1024];
            while have.len() < limit {
                let n = io
                    .read(&mut chunk)
                    .await
                    .map_err(|e| addrs.op("read", &io_text(&e)))?;
                if n == 0 {
                    break;
                }
                have.extend_from_slice(&chunk[..n]);
            }
            Ok(())
        },
        String::new,
    )
    .await;
    have.truncate(limit);
    have
}

/// An open signal connection: one reader, any number of writers.
pub struct Conn {
    pub reader: Reader,
    pub writer: Writer,
}

/// What Conn.SetReadLimit, SetReadDeadline and SetPongHandler set on the
/// server's side.
#[derive(Clone, Copy)]
pub struct ServerRead {
    /// The most bytes a message may have.
    pub limit: i64,
    /// Reading ends this long after the start or the last pong.
    pub idle: Option<Duration>,
}

impl Conn {
    fn new(io: BoxIo, rest: Vec<u8>, addrs: Addrs, server: Option<ServerRead>) -> Conn {
        let (r, w) = tokio::io::split(io);
        let (closed_tx, closed_rx) = watch::channel(false);
        let writer = Writer(Arc::new(WriterInner {
            io: Mutex::new(Some(w)),
            message: Mutex::new(()),
            err: std::sync::Mutex::new(None),
            addrs,
            closed: closed_tx,
            server: server.is_some(),
        }));
        let idle = server.and_then(|s| s.idle);
        Conn {
            reader: Reader {
                io: r,
                buf: rest,
                pos: 0,
                addrs,
                writer: writer.clone(),
                closed: closed_rx,
                err: None,
                read_final: true,
                read_length: 0,
                limit: server.map(|s| s.limit),
                mask: None,
                idle,
                deadline: idle.map(|d| Instant::now() + d),
            },
            writer,
        }
    }

    /// A client's connection whose handshake the test made itself.
    #[cfg(test)]
    pub fn client(io: impl Io + 'static) -> Conn {
        let addrs = Addrs {
            local: None,
            remote: None,
        };
        Conn::new(Box::new(io), Vec::new(), addrs, None)
    }

    /// Upgrader.Upgrade's connection, once the 101 is out.
    pub fn server(io: impl Io + 'static, read: ServerRead) -> Conn {
        let addrs = Addrs {
            local: None,
            remote: None,
        };
        Conn::new(Box::new(io), Vec::new(), addrs, Some(read))
    }
}

struct WriterInner {
    io: Mutex<Option<WriteHalf<BoxIo>>>,
    /// Held for a whole message: the SDK's SendMessage lock.
    message: Mutex<()>,
    /// gorilla's writeErr: the first write error, or ErrCloseSent once a
    /// close went out.
    err: std::sync::Mutex<Option<String>>,
    addrs: Addrs,
    closed: watch::Sender<bool>,
    /// The server's side: its frames are not masked.
    server: bool,
}

/// The writing side: a message's frames together (the SDK's SendMessage
/// lock), each frame under gorilla's write mutex, so that a pong or close
/// may go out between two frames of a message as WriteControl allows.
#[derive(Clone)]
pub struct Writer(Arc<WriterInner>);

fn mask_key() -> [u8; 4] {
    let mut k = [0u8; 4];
    getrandom::fill(&mut k).expect("random");
    k
}

/// One client frame, masked.
fn frame(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
    frame_as(false, fin, op, payload)
}

/// One frame: masked from a client, as it is from a server.
fn frame_as(server: bool, fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(op | if fin { 0x80 } else { 0 });
    let n = payload.len();
    let bit = if server { 0 } else { 0x80 };
    if n >= 65536 {
        out.push(bit | 127);
        out.extend((n as u64).to_be_bytes());
    } else if n > 125 {
        out.push(bit | 126);
        out.extend((n as u16).to_be_bytes());
    } else {
        out.push(bit | n as u8);
    }
    if server {
        out.extend(payload);
        return out;
    }
    let key = mask_key();
    out.extend(key);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    out
}

impl Writer {
    fn sticky(&self) -> Option<String> {
        self.0.err.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Conn.write: the sticky error, else the frame; a failed write is
    /// fatal (`write tcp L->R: ...`) and a sent close makes every later
    /// write "websocket: close sent".
    ///
    /// `deadline` is WriteControl's: while it waits for the connection it
    /// only gives up (`websocket: write timeout`); once it writes, part of
    /// the frame may be out, so the timeout is fatal as any write error.
    async fn write_frame(
        &self,
        op: u8,
        bytes: &[u8],
        deadline: Option<Instant>,
    ) -> Result<(), String> {
        let mut io = match deadline {
            None => self.0.io.lock().await,
            Some(d) => tokio::time::timeout_at(d, self.0.io.lock())
                .await
                .map_err(|_| ERR_WRITE_TIMEOUT.to_string())?,
        };
        if let Some(e) = self.sticky() {
            return Err(e);
        }
        let addrs = self.0.addrs;
        let mut closed = self.0.closed.subscribe();
        // Close does not wait for this lock before it says so.
        let gone = *closed.borrow();
        let timeout = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        let r = match io.as_mut().filter(|_| !gone) {
            // After Conn.Close gorilla fails at SetWriteDeadline: an
            // OpError "set" with the local address alone.
            None => Err(match addrs.local {
                Some(l) => format!("set tcp {l}: use of closed network connection"),
                None => "set tcp: use of closed network connection".to_string(),
            }),
            Some(w) => tokio::select! {
                biased;
                r = async {
                    w.write_all(bytes).await?;
                    w.flush().await
                } => r.map_err(|e| addrs.op("write", &io_text(&e))),
                _ = closed.wait_for(|c| *c) => {
                    Err(addrs.op("write", "use of closed network connection"))
                }
                _ = timeout => Err(addrs.op("write", "i/o timeout")),
            },
        };
        match r {
            Err(e) => {
                let mut err = self.0.err.lock().unwrap_or_else(|e| e.into_inner());
                err.get_or_insert(e.clone());
                Err(e)
            }
            Ok(()) => {
                if op == CLOSE {
                    let mut err = self.0.err.lock().unwrap_or_else(|e| e.into_inner());
                    err.get_or_insert(ERR_CLOSE_SENT.to_string());
                }
                Ok(())
            }
        }
    }

    /// Conn.WriteMessage(BinaryMessage, data): frames of up to 4096 bytes,
    /// the first with the binary opcode, the rest continuations.
    pub async fn write_binary(&self, data: &[u8]) -> Result<(), String> {
        self.write_message(BINARY, data).await
    }

    pub async fn write_message(&self, op: u8, data: &[u8]) -> Result<(), String> {
        let _message = self.0.message.lock().await;
        if let Some(e) = self.sticky() {
            return Err(e);
        }
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(WRITE_CHUNK).collect()
        };
        let last = chunks.len() - 1;
        for (i, c) in chunks.into_iter().enumerate() {
            let op = if i == 0 { op } else { 0 };
            self.write_frame(op, &frame(i == last, op, c), None).await?;
        }
        Ok(())
    }

    /// WriteControl: errors are the caller's to ignore.
    async fn write_control(&self, op: u8, payload: &[u8]) -> Result<(), String> {
        self.write_control_within(op, payload, Duration::from_secs(1))
            .await
    }

    async fn write_control_within(
        &self,
        op: u8,
        payload: &[u8],
        limit: Duration,
    ) -> Result<(), String> {
        let f = frame_as(self.0.server, true, op, payload);
        self.write_frame(op, &f, Some(Instant::now() + limit)).await
    }

    /// WriteControl(PingMessage, nil, now + limit).
    pub async fn ping(&self, limit: Duration) -> Result<(), String> {
        self.write_control_within(PING, &[], limit).await
    }

    /// The server's SetWriteDeadline(now + limit) and one text message.
    /// `json`: written as WriteJSON does, through the write buffer, where a
    /// payload past twice the buffer (its 14 bytes of head counted) goes
    /// out as it is, in a frame that an empty last one follows. Otherwise
    /// as WriteMessage: one frame.
    pub async fn write_text(&self, data: &[u8], json: bool, limit: Duration) -> Result<(), String> {
        let _message = self.0.message.lock().await;
        let deadline = Some(Instant::now() + limit);
        let frames: Vec<&[u8]> = if !json || data.len() <= WRITE_CHUNK {
            vec![data]
        } else if data.len() > 2 * (WRITE_CHUNK + 14) {
            vec![data, &[]]
        } else {
            data.chunks(WRITE_CHUNK).collect()
        };
        let last = frames.len() - 1;
        for (i, f) in frames.into_iter().enumerate() {
            let op = if i == 0 { TEXT } else { 0 };
            let bytes = frame_as(self.0.server, i == last, op, f);
            self.write_frame(op, &bytes, deadline).await?;
        }
        Ok(())
    }

    /// Conn.Close from where nothing can be awaited: reads and writes end
    /// at once. The connection itself goes with `close` or its last owner.
    pub fn kill(&self) {
        self.0.closed.send_replace(true);
    }

    /// Conn.Close: no close frame; TLS sends close_notify, then the
    /// connection is shut. A write that is waiting for the peer and the
    /// reader end at once (conn.go:343-345 takes no lock).
    pub async fn close(&self) {
        self.0.closed.send_replace(true);
        let mut io = self.0.io.lock().await;
        if let Some(mut w) = io.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), w.shutdown()).await;
        }
    }
}

/// Why reading stopped, with gorilla's error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// A close frame (CloseError): its code and text.
    Close(u16, String),
    /// Anything else.
    Other(String),
}

/// CloseError.Error().
pub fn close_text(code: u16, text: &str) -> String {
    let name = match code {
        1000 => " (normal)",
        1001 => " (going away)",
        1002 => " (protocol error)",
        1003 => " (unsupported data)",
        1005 => " (no status)",
        1006 => " (abnormal closure)",
        1007 => " (invalid payload data)",
        1008 => " (policy violation)",
        1009 => " (message too big)",
        1010 => " (mandatory extension missing)",
        1011 => " (internal server error)",
        1015 => " (TLS handshake error)",
        _ => "",
    };
    let mut s = format!("websocket: close {code}{name}");
    if !text.is_empty() {
        s.push_str(": ");
        s.push_str(text);
    }
    s
}

impl ReadError {
    pub fn text(&self) -> String {
        match self {
            ReadError::Close(code, text) => close_text(*code, text),
            ReadError::Other(t) => t.clone(),
        }
    }

    /// isIgnoredWebsocketError: not logged by the SDK.
    pub fn ignored(&self) -> bool {
        match self {
            ReadError::Close(code, _) => matches!(code, 1000 | 1001 | 1005 | 1006),
            ReadError::Other(t) => {
                t == "EOF"
                    || t.contains("use of closed network connection")
                    || t.contains("connection reset by peer")
            }
        }
    }
}

fn unexpected_eof() -> ReadError {
    ReadError::Close(1006, "unexpected EOF".into())
}

/// isValidReceivedCloseCode.
fn valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1011 | 1012 | 1013) || (3000..=4999).contains(&code)
}

/// The reading side: whole messages, control frames handled on the way.
pub struct Reader {
    io: ReadHalf<BoxIo>,
    buf: Vec<u8>,
    pos: usize,
    addrs: Addrs,
    writer: Writer,
    closed: watch::Receiver<bool>,
    err: Option<ReadError>,
    /// No data message is in progress.
    read_final: bool,
    /// gorilla's readLength: the bytes the current message's frames claim.
    read_length: i64,
    /// The server's side: the read limit. None: a client, without one.
    limit: Option<i64>,
    /// The key of the frame being read, and how far it is used.
    mask: Option<([u8; 4], usize)>,
    /// How far a pong moves the read deadline.
    idle: Option<Duration>,
    deadline: Option<Instant>,
}

impl Reader {
    /// Makes `n` bytes available at `pos`, reading at most 64 KiB at a
    /// time: what is allocated follows what arrives.
    async fn fill(&mut self, n: usize) -> Result<(), ReadError> {
        while self.buf.len() - self.pos < n {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let have = self.buf.len();
            let want = (n - have).clamp(4096, 65536);
            self.buf.resize(have + want, 0);
            let deadline = self.deadline;
            let late = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            let read = tokio::select! {
                biased;
                _ = late => {
                    self.buf.truncate(have);
                    return Err(ReadError::Other(self.addrs.op("read", "i/o timeout")));
                }
                r = self.io.read(&mut self.buf[have..]) => r,
                _ = self.closed.wait_for(|c| *c) => {
                    self.buf.truncate(have);
                    return Err(ReadError::Other(self.addrs.op("read", "use of closed network connection")));
                }
            };
            match read {
                Ok(0) => {
                    self.buf.truncate(have);
                    return Err(unexpected_eof());
                }
                Ok(k) => self.buf.truncate(have + k),
                // rustls: the peer closed without close_notify. Go's
                // crypto/tls gives io.EOF there and gorilla a 1006.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.buf.truncate(have);
                    return Err(unexpected_eof());
                }
                Err(e) => {
                    self.buf.truncate(have);
                    return Err(ReadError::Other(self.addrs.op("read", &io_text(&e))));
                }
            }
        }
        Ok(())
    }

    /// A data frame's payload, appended to `out` as it arrives (gorilla's
    /// messageReader): a length the bytes never meet ends in an unexpected
    /// EOF, not in an allocation of that length.
    async fn read_payload(&mut self, len: u64, out: &mut Vec<u8>) -> Result<(), ReadError> {
        let mut left = len;
        while left > 0 {
            if self.pos == self.buf.len() {
                self.fill(1).await?;
            }
            let k = ((self.buf.len() - self.pos) as u64).min(left) as usize;
            let from = out.len();
            out.extend_from_slice(&self.buf[self.pos..self.pos + k]);
            self.unmask(&mut out[from..]);
            self.pos += k;
            left -= k as u64;
        }
        Ok(())
    }

    /// maskBytes: the frame's payload in turn.
    fn unmask(&mut self, bytes: &mut [u8]) {
        if let Some((key, at)) = &mut self.mask {
            for b in bytes {
                *b ^= key[*at % 4];
                *at += 1;
            }
        }
    }

    async fn take(&mut self, n: usize) -> Result<Vec<u8>, ReadError> {
        self.fill(n).await?;
        let out = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        Ok(out)
    }

    /// handleProtocolError: a best-effort 1002 close with the text.
    async fn protocol_error(&mut self, message: &str) -> ReadError {
        let mut data = 1002u16.to_be_bytes().to_vec();
        data.extend(message.as_bytes());
        data.truncate(125);
        let _ = self.writer.write_control(CLOSE, &data).await;
        ReadError::Other(format!("websocket: {message}"))
    }

    /// advanceFrame: the next data frame's (opcode, fin, payload length),
    /// its payload still to be read; control frames answered on the way.
    async fn next_frame(&mut self) -> Result<(u8, bool, u64), ReadError> {
        loop {
            let h = self.take(2).await?;
            let op = h[0] & 0x0f;
            let fin = h[0] & 0x80 != 0;
            let masked = h[1] & 0x80 != 0;
            let mut len = u64::from(h[1] & 0x7f);
            let mut errors: Vec<String> = Vec::new();
            for (bit, name) in [(0x40, "RSV1 set"), (0x20, "RSV2 set"), (0x10, "RSV3 set")] {
                if h[0] & bit != 0 {
                    errors.push(name.into());
                }
            }
            let mut read_final = self.read_final;
            match op {
                CLOSE | PING | PONG => {
                    if len > 125 {
                        errors.push("len > 125 for control".into());
                    }
                    if !fin {
                        errors.push("FIN not set on control".into());
                    }
                }
                TEXT | BINARY => {
                    if !self.read_final {
                        errors.push("data before FIN".into());
                    }
                    read_final = fin;
                }
                0 => {
                    if self.read_final {
                        errors.push("continuation after FIN".into());
                    }
                    read_final = fin;
                }
                _ => errors.push(format!("bad opcode {op}")),
            }
            if masked != self.limit.is_some() {
                errors.push("bad MASK".into());
            }
            if !errors.is_empty() {
                return Err(self.protocol_error(&errors.join(", ")).await);
            }
            self.read_final = read_final;
            if len == 126 {
                let l = self.take(2).await?;
                len = u64::from(u16::from_be_bytes([l[0], l[1]]));
            } else if len == 127 {
                let l = self.take(8).await?;
                len = u64::from_be_bytes(l.try_into().expect("8 bytes"));
                if len > i64::MAX as u64 {
                    return Err(ReadError::Other("websocket: read limit exceeded".into()));
                }
            }
            if self.limit.is_some() {
                let key = self.take(4).await?;
                self.mask = Some((key.try_into().expect("4 bytes"), 0));
            }
            if matches!(op, TEXT | BINARY | 0) {
                // NextReader starts a message at zero; a sum past int64 is
                // ErrReadLimit (conn.go advanceFrame, step 5).
                if op != 0 {
                    self.read_length = 0;
                }
                self.read_length = self
                    .read_length
                    .checked_add(len as i64)
                    .ok_or_else(|| ReadError::Other("websocket: read limit exceeded".into()))?;
                if self.limit.is_some_and(|limit| self.read_length > limit) {
                    // FormatCloseMessage(CloseMessageTooBig, "").
                    let code = 1009u16.to_be_bytes();
                    let _ = self.writer.write_control(CLOSE, &code).await;
                    return Err(ReadError::Other("websocket: read limit exceeded".into()));
                }
                return Ok((op, fin, len));
            }
            let mut payload = self.take(len as usize).await?;
            self.unmask(&mut payload);
            match op {
                PONG => {
                    if let Some(idle) = self.idle {
                        self.deadline = Some(Instant::now() + idle);
                    }
                    continue;
                }
                PING => {
                    let _ = self.writer.write_control(PONG, &payload).await;
                    continue;
                }
                CLOSE => {
                    let (mut code, mut text) = (1005u16, String::new());
                    if payload.len() >= 2 {
                        code = u16::from_be_bytes([payload[0], payload[1]]);
                        if !valid_close_code(code) {
                            return Err(self
                                .protocol_error(&format!("bad close code {code}"))
                                .await);
                        }
                        match std::str::from_utf8(&payload[2..]) {
                            Ok(t) => text = t.to_string(),
                            Err(_) => {
                                return Err(self
                                    .protocol_error("invalid utf8 payload in close frame")
                                    .await);
                            }
                        }
                    }
                    // The default close handler: the code alone (nothing
                    // for 1005).
                    let reply = if code == 1005 {
                        Vec::new()
                    } else {
                        code.to_be_bytes().to_vec()
                    };
                    let _ = self.writer.write_control(CLOSE, &reply).await;
                    return Err(ReadError::Close(code, text));
                }
                _ => unreachable!("control frames only"),
            }
        }
    }

    /// Conn.ReadMessage: the next text or binary message. An error is
    /// sticky, as gorilla's readErr is.
    pub async fn read_message(&mut self) -> Result<(u8, Vec<u8>), ReadError> {
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        let r = self.read_message_inner().await;
        if let Err(e) = &r {
            self.err = Some(e.clone());
        }
        r
    }

    async fn read_message_inner(&mut self) -> Result<(u8, Vec<u8>), ReadError> {
        // NextReader skips continuation frames left from an abandoned
        // message; ReadMessage always reads messages whole, so there are
        // none.
        let (op, mut fin, len) = loop {
            let (op, fin, len) = self.next_frame().await?;
            if op == TEXT || op == BINARY {
                break (op, fin, len);
            }
            self.read_payload(len, &mut Vec::new()).await?;
        };
        let mut data = Vec::new();
        self.read_payload(len, &mut data).await?;
        while !fin {
            let (op, f, len) = self.next_frame().await?;
            if op != 0 {
                return Err(ReadError::Other(
                    "websocket: internal error, unexpected text or binary in Reader".into(),
                ));
            }
            self.read_payload(len, &mut data).await?;
            fin = f;
        }
        Ok((op, data))
    }
}

/// readResponse: a binary message is protobuf, a text message protojson.
pub fn decode(op: u8, payload: &[u8]) -> Result<super::proto::Response, String> {
    if op == TEXT {
        super::proto::from_json(payload)
    } else {
        super::proto::decode_response(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::tests_support::{VECTORS, text, unhex};
    use super::super::proto::{self, CLIENT_INITIATED, SessionDescription};
    use super::*;
    use tokio::net::TcpListener;

    struct Scenario {
        name: String,
        deadline_ms: u64,
        token: String,
        steps: Vec<(String, Vec<u8>)>,
        got: Vec<String>,
        msgs: Vec<String>,
        result: String,
    }

    fn scenarios() -> Vec<Scenario> {
        let mut out: Vec<Scenario> = Vec::new();
        for l in VECTORS.lines() {
            let f: Vec<&str> = l.split('\t').collect();
            let last = out.last_mut();
            match f[0] {
                "ws" => out.push(Scenario {
                    name: f[1].into(),
                    deadline_ms: f[3].parse().unwrap(),
                    token: text(f[4]),
                    steps: Vec::new(),
                    got: Vec::new(),
                    msgs: Vec::new(),
                    result: String::new(),
                }),
                "ws-step" => last.unwrap().steps.push((f[1].into(), unhex(f[2]))),
                "ws-got" => last.unwrap().got.push(text(f[1])),
                "ws-msg" => last.unwrap().msgs.push(text(f[1])),
                "ws-result" => last.unwrap().result = text(f[1]),
                _ => {}
            }
        }
        out
    }

    async fn read_head_srv(
        r: &mut tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> (String, bool) {
        use tokio::io::AsyncBufReadExt;
        let mut head = String::new();
        loop {
            let mut line = String::new();
            match r.read_line(&mut line).await {
                Ok(0) | Err(_) => return (head, false),
                Ok(_) => {}
            }
            head.push_str(&line);
            if line == "\r\n" {
                return (head, true);
            }
        }
    }

    fn header_value(head: &str, name: &str) -> String {
        head.split("\r\n")
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim().to_string())
            })
            .unwrap_or_default()
    }

    async fn read_frame_srv(
        r: &mut tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> Option<String> {
        let mut h = [0u8; 2];
        r.read_exact(&mut h).await.ok()?;
        let mut n = u64::from(h[1] & 0x7f);
        if n == 126 {
            let mut l = [0u8; 2];
            r.read_exact(&mut l).await.ok()?;
            n = u64::from(u16::from_be_bytes(l));
        } else if n == 127 {
            let mut l = [0u8; 8];
            r.read_exact(&mut l).await.ok()?;
            n = u64::from_be_bytes(l);
        }
        let masked = h[1] & 0x80 != 0;
        let mut key = [0u8; 4];
        if masked {
            r.read_exact(&mut key).await.ok()?;
        }
        let mut p = vec![0u8; n as usize];
        r.read_exact(&mut p).await.ok()?;
        if masked {
            for (i, b) in p.iter_mut().enumerate() {
                *b ^= key[i % 4];
            }
        }
        Some(format!(
            "frame fin={} rsv={} op={} masked={masked} payload={}",
            h[0] >> 7,
            (h[0] >> 4) & 7,
            h[0] & 0x0f,
            hex::encode(&p)
        ))
    }

    /// The Go tool's runFake: runs the steps on the first connection and
    /// records what it read.
    async fn run_fake(ln: TcpListener, steps: Vec<(String, Vec<u8>)>) -> Vec<String> {
        let mut got = Vec::new();
        let Ok((c, _)) = ln.accept().await else {
            return got;
        };
        let (r, mut w) = c.into_split();
        let mut r = tokio::io::BufReader::new(r);
        let mut key = String::new();
        for (kind, arg) in steps {
            match kind.as_str() {
                "read-head" => {
                    let (head, ok) = read_head_srv(&mut r).await;
                    key = header_value(&head, "Sec-WebSocket-Key");
                    got.push(format!("head {head}"));
                    if !ok {
                        return got;
                    }
                }
                "reply" => {
                    let s = String::from_utf8_lossy(&arg).into_owned();
                    let b = if s.contains("ACCEPT") {
                        let mut b = Vec::new();
                        // Replace ACCEPT in the raw bytes.
                        let mut i = 0;
                        while i < arg.len() {
                            if arg[i..].starts_with(b"ACCEPT") {
                                b.extend(accept_key(&key).as_bytes());
                                i += 6;
                            } else {
                                b.push(arg[i]);
                                i += 1;
                            }
                        }
                        b
                    } else {
                        arg
                    };
                    if w.write_all(&b).await.is_err() {
                        return got;
                    }
                }
                "read-frame" => match read_frame_srv(&mut r).await {
                    Some(f) => got.push(f),
                    None => {
                        got.push("read-error".into());
                        return got;
                    }
                },
                "read-eof" => {
                    let mut b = [0u8; 1];
                    match tokio::time::timeout(Duration::from_secs(3), r.read(&mut b)).await {
                        Ok(Ok(0)) => got.push("eof".into()),
                        Ok(Ok(_)) => got.push("not-eof <nil>".into()),
                        Ok(Err(e)) => got.push(format!("not-eof {e}")),
                        Err(_) => got.push("not-eof i/o timeout".into()),
                    }
                }
                "sleep" => tokio::time::sleep(Duration::from_millis(u64::from(arg[0]) * 10)).await,
                "close" => return got,
                k => panic!("{k}"),
            }
        }
        got
    }

    fn summary(r: &proto::Response) -> String {
        proto::tests::summary(r)
    }

    /// What the Go tool's transport sends after the join, per scenario.
    fn sends(name: &str) -> Vec<Vec<u8>> {
        match name {
            "ok" => vec![proto::leave(CLIENT_INITIATED)],
            "big-send" => vec![
                proto::offer(&SessionDescription {
                    kind: "offer".into(),
                    sdp: "a=x\r\n".repeat(1640),
                    id: 0,
                }),
                proto::offer(&SessionDescription {
                    kind: "offer".into(),
                    sdp: "y".repeat(4096 - 14),
                    id: 0,
                }),
            ],
            _ => Vec::new(),
        }
    }

    fn after_msgs(name: &str) -> usize {
        match name {
            "ok" => 2,
            "long-frames" => 1,
            _ => 0,
        }
    }

    /// The Go tool masks the port, the GOOS and the key; the local port of
    /// an i/o timeout is left as it was, so it is masked here too.
    fn mask(s: &str, port: &str, key: Option<&str>) -> String {
        let mut s = s
            .replace(port, "PORT")
            .replace(&format!("os={}", super::super::url::goos()), "os=GOOS");
        if let Some(k) = key {
            s = s.replace(k, "KEY");
        }
        s
    }

    fn local_port_masked(s: &str) -> String {
        // "read tcp 127.0.0.1:54362->" -> "read tcp 127.0.0.1:LOCAL->"
        match (s.find("127.0.0.1:"), s.find("->")) {
            (Some(a), Some(b)) if a < b => format!("{}127.0.0.1:LOCAL{}", &s[..a], &s[b..]),
            _ => s.to_string(),
        }
    }

    /// The protobuf error texts start with "proto:" and a space that
    /// protobuf-go picks per binary (U+0020 or U+00A0, detrand).
    fn nbsp(s: &str) -> String {
        s.replace('\u{a0}', " ")
    }

    /// U6: each scenario of tools/lk-signal-vectors.go wsScenarios, the Go
    /// side being signalTransportWebSocket over gorilla's DefaultDialer:
    /// what the fake server read (the upgrade request byte for byte, every
    /// client frame unmasked), the messages handed to the signal handler,
    /// and the join's error text.
    #[tokio::test]
    async fn ws_scenarios_like_go() {
        let all = scenarios();
        assert_eq!(all.len(), 25);
        for sc in all {
            let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = ln.local_addr().unwrap().port().to_string();
            let fake = tokio::spawn(run_fake(ln, sc.steps.clone()));
            let url = format!("http://127.0.0.1:{port}");
            let deadline = (sc.deadline_ms > 0)
                .then(|| Instant::now() + Duration::from_millis(sc.deadline_ms));
            let dialer = Dialer {
                proxies: Proxies::None,
                ..Dialer::default()
            };
            let key = challenge_key();
            let ws_url = super::super::url::join_url(&url).unwrap();
            let mut msgs: Vec<String> = Vec::new();
            let mut result = String::new();
            match dialer
                .dial_with_key(&ws_url, &sc.token, deadline, &key)
                .await
            {
                Err(e) => result = e.text,
                Ok(conn) => {
                    let Conn { mut reader, writer } = conn;
                    // readResponse for the join; then the read worker.
                    let first = reader.read_message().await;
                    match first
                        .map_err(|e| e.text())
                        .and_then(|(op, p)| decode(op, &p))
                    {
                        Err(e) => {
                            result = e;
                            writer.close().await;
                        }
                        Ok(r) => {
                            msgs.push(summary(&r));
                            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                            let worker = tokio::spawn(async move {
                                loop {
                                    let Ok((op, p)) = reader.read_message().await else {
                                        return;
                                    };
                                    let Ok(r) = decode(op, &p) else { return };
                                    let _ = tx.send(summary(&r));
                                }
                            });
                            for _ in 0..after_msgs(&sc.name) {
                                let m =
                                    tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
                                msgs.push(m.expect("message").expect("message"));
                            }
                            for m in sends(&sc.name) {
                                writer.write_binary(&m).await.unwrap();
                            }
                            let mut worker = worker;
                            if tokio::time::timeout(Duration::from_secs(5), &mut worker)
                                .await
                                .is_err()
                            {
                                writer.close().await;
                                let _ = worker.await;
                            }
                            while let Ok(m) = rx.try_recv() {
                                msgs.push(m);
                            }
                            writer.close().await;
                        }
                    }
                }
            }
            if !result.is_empty() {
                // engine.go cleanupConnection after a failed join: the
                // connection is gone with the error here.
            }
            let got = fake.await.unwrap();
            let got: Vec<String> = got.iter().map(|g| mask(g, &port, Some(&key))).collect();
            assert_eq!(got, sc.got, "{}", sc.name);
            assert_eq!(msgs, sc.msgs, "{}", sc.name);
            assert_eq!(
                local_port_masked(&nbsp(&mask(&result, &port, None))),
                local_port_masked(&nbsp(&sc.result)),
                "{}",
                sc.name
            );
        }
    }

    /// The proxy scenarios (tools/lk-signal-vectors.go proxyScenarios, Go
    /// run with HTTP_PROXY set): the CONNECT request byte for byte
    /// (Proxy-Authorization only with a password), the upgrade through the
    /// tunnel, and the error for a refused CONNECT.
    #[tokio::test]
    async fn http_proxy_connect_like_go() {
        struct P {
            proxy: String,
            dial: String,
            status: Vec<u8>,
            got: Vec<String>,
            result: String,
        }
        let mut all: Vec<P> = Vec::new();
        for l in VECTORS.lines() {
            let f: Vec<&str> = l.split('\t').collect();
            match f[0] {
                "proxy" => all.push(P {
                    proxy: text(f[2]),
                    dial: text(f[3]),
                    status: unhex(f[4]),
                    got: Vec::new(),
                    result: String::new(),
                }),
                "proxy-got" => all.last_mut().unwrap().got.push(text(f[1])),
                "proxy-result" => all.last_mut().unwrap().result = text(f[1]),
                _ => {}
            }
        }
        assert_eq!(all.len(), 4);
        for p in all {
            let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = ln.local_addr().unwrap().port().to_string();
            let status = p.status.clone();
            let fake = tokio::spawn(async move {
                let mut got = Vec::new();
                let Ok((c, _)) = ln.accept().await else {
                    return got;
                };
                let (r, mut w) = c.into_split();
                let mut r = tokio::io::BufReader::new(r);
                let (head, ok) = read_head_srv(&mut r).await;
                got.push(format!("connect {head}"));
                if !ok {
                    return got;
                }
                let _ = w.write_all(&status).await;
                if !String::from_utf8_lossy(&status).contains(" 200 ") {
                    let mut sink = Vec::new();
                    let _ = r.read_to_end(&mut sink).await;
                    return got;
                }
                let (head, ok) = read_head_srv(&mut r).await;
                let k = header_value(&head, "Sec-WebSocket-Key");
                got.push(format!("head {}", head.replace(&k, "KEY")));
                if !ok {
                    return got;
                }
                let mut reply = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                    accept_key(&k)
                )
                .into_bytes();
                // The Go tool's joinFrame(): the first ws "ok" reply frame.
                reply.extend(join_frame());
                let _ = w.write_all(&reply).await;
                let mut sink = Vec::new();
                let _ = r.read_to_end(&mut sink).await;
                got
            });
            let env = proxy::Env {
                http_proxy: p.proxy.replace("PORT", &port),
                ..proxy::Env::default()
            };
            let dialer = Dialer {
                proxies: Proxies::Fixed(Arc::new(proxy::Config::new(&env))),
                ..Dialer::default()
            };
            let ws_url = super::super::url::join_url(&p.dial).unwrap();
            let deadline = Some(Instant::now() + Duration::from_secs(10));
            let result = match dialer.dial(&ws_url, "tok", deadline).await {
                Err(e) => format!("error {}", e.text),
                Ok(Conn { mut reader, writer }) => {
                    let (op, payload) = reader.read_message().await.unwrap();
                    let r = decode(op, &payload).unwrap();
                    writer.close().await;
                    drop(reader);
                    format!("ok {}", summary(&r).replace('\n', "|"))
                }
            };
            let got = fake.await.unwrap();
            let got: Vec<String> = got.iter().map(|g| mask(g, &port, None)).collect();
            assert_eq!(got, p.got, "{}", p.proxy);
            assert_eq!(result, p.result, "{}", p.proxy);
        }
    }

    /// tools/lk-signal-vectors.go proxyAddrs: the address gorilla dials for
    /// each proxy URL (http.ProxyURL, the dial recorded and refused), and
    /// the error that refusal comes back as (x/net wraps it for SOCKS5).
    #[test]
    fn proxy_addr_like_go() {
        let mut n = 0;
        for f in VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|f| f[0] == "proxy-addr")
        {
            let (pu, dialed, err) = (text(f[1]), text(f[2]), text(f[3]));
            let p = super::super::url::parse_url(&pu).unwrap();
            assert_eq!(proxy_addr(&p).unwrap(), dialed, "{pu}");
            let got = if p.scheme.starts_with(b"socks") {
                socks_error(&dialed, "lk.test:7880", "recorded")
            } else {
                "recorded".to_string()
            };
            assert_eq!(got, err, "{pu}");
            n += 1;
        }
        assert_eq!(n, 13);
    }

    /// tools/lk-signal-vectors.go socksScenarios: x/net's SOCKS5 client
    /// as gorilla reaches it, against the same scripted fake: every byte
    /// it sent, and the join's result or error text.
    #[tokio::test]
    async fn socks5_like_go() {
        struct S {
            name: String,
            proxy: String,
            dial: String,
            steps: Vec<(String, Vec<u8>)>,
            got: Vec<String>,
            result: String,
        }
        let mut all: Vec<S> = Vec::new();
        for l in VECTORS.lines() {
            let f: Vec<&str> = l.split('\t').collect();
            match f[0] {
                "socks" => all.push(S {
                    name: f[1].into(),
                    proxy: text(f[2]),
                    dial: text(f[3]),
                    steps: Vec::new(),
                    got: Vec::new(),
                    result: String::new(),
                }),
                "socks-step" => all
                    .last_mut()
                    .unwrap()
                    .steps
                    .push((f[1].into(), unhex(f[2]))),
                "socks-got" => all.last_mut().unwrap().got.push(text(f[1])),
                "socks-result" => all.last_mut().unwrap().result = text(f[1]),
                _ => {}
            }
        }
        assert_eq!(all.len(), 29);
        let join = join_frame();
        for sc in all {
            let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = ln.local_addr().unwrap().port().to_string();
            let closed = sc.steps.is_empty();
            let ln = (!closed).then_some(ln);
            let (steps, join) = (sc.steps.clone(), join.clone());
            let fake = tokio::spawn(async move {
                let mut got: Vec<String> = Vec::new();
                let Some(ln) = ln else {
                    return got;
                };
                let Ok((c, _)) = ln.accept().await else {
                    return got;
                };
                let (r, mut w) = c.into_split();
                let mut r = tokio::io::BufReader::new(r);
                let three = Duration::from_secs(3);
                for (kind, arg) in steps {
                    match kind.as_str() {
                        "read" => {
                            let mut b = vec![0u8; usize::from(arg[0])];
                            let mut n = 0;
                            while n < b.len() {
                                match tokio::time::timeout(three, r.read(&mut b[n..])).await {
                                    Ok(Ok(k)) if k > 0 => n += k,
                                    _ => break,
                                }
                            }
                            if n < b.len() {
                                got.push(format!("short {}", hex::encode(&b[..n])));
                                return got;
                            }
                            got.push(hex::encode(&b));
                        }
                        "read-eof" => {
                            let mut b = [0u8; 1];
                            match tokio::time::timeout(three, r.read(&mut b)).await {
                                Ok(Ok(0)) => got.push("eof".into()),
                                Ok(Ok(_)) => got.push("not-eof <nil>".into()),
                                Ok(Err(e)) => got.push(format!("not-eof {e}")),
                                Err(_) => got.push("not-eof i/o timeout".into()),
                            }
                        }
                        "write" => {
                            let _ = w.write_all(&arg).await;
                        }
                        "ws" => {
                            let (head, ok) = read_head_srv(&mut r).await;
                            let k = header_value(&head, "Sec-WebSocket-Key");
                            got.push(format!("head {}", head.replace(&k, "KEY")));
                            if !ok {
                                return got;
                            }
                            let mut reply = format!(
                                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                                accept_key(&k)
                            )
                            .into_bytes();
                            reply.extend(&join);
                            let _ = w.write_all(&reply).await;
                            let mut sink = Vec::new();
                            let _ = r.read_to_end(&mut sink).await;
                        }
                        "close" => return got,
                        k => panic!("{k}"),
                    }
                }
                got
            });
            let proxy = super::super::url::parse_url(&sc.proxy.replace("PORT", &port)).unwrap();
            let dialer = Dialer {
                proxies: Proxies::Url(Arc::new(proxy)),
                ..Dialer::default()
            };
            let ws_url = super::super::url::join_url(&sc.dial).unwrap();
            let deadline = Some(Instant::now() + Duration::from_secs(10));
            let result = match dialer.dial(&ws_url, "tok", deadline).await {
                Err(e) => format!("error {}", e.text),
                Ok(Conn { mut reader, writer }) => {
                    let (op, payload) = reader.read_message().await.unwrap();
                    let r = decode(op, &payload).unwrap();
                    writer.close().await;
                    drop(reader);
                    format!("ok {}", summary(&r).replace('\n', "|"))
                }
            };
            let got = fake.await.unwrap();
            // Only a request head names the port; the digits can also turn up in
            // the bytes written as hex.
            let got: Vec<String> = got
                .into_iter()
                .map(|g| match g.starts_with("head ") {
                    true => mask(&g, &port, None),
                    false => g,
                })
                .collect();
            assert_eq!(got, sc.got, "{}", sc.name);
            let result = mask(&result, &port, None);
            if sc.name == "proxy-closed" {
                // The OS's text after "dial tcp ...: " is localized.
                let cut = sc.result.find("connectex:").unwrap();
                assert!(
                    result.starts_with(&sc.result[..cut]),
                    "{result} vs {}",
                    sc.result
                );
            } else {
                assert_eq!(result, sc.result, "{}", sc.name);
            }
        }
    }

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match content.len() {
            n @ 0..=127 => out.push(n as u8),
            n @ 128..=255 => out.extend([0x81, n as u8]),
            n => out.extend([0x82, (n >> 8) as u8, n as u8]),
        }
        out.extend_from_slice(content);
        out
    }

    /// A self-signed Ed25519 certificate for `host` and its key (the
    /// builder of uploads/klipy_tests.rs).
    fn identity(
        host: &str,
    ) -> (
        rustls::pki_types::CertificateDer<'static>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ) {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let mut pkcs8 = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("random");
        pkcs8.extend_from_slice(&seed);
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8));
        let key = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("key");
        let spki = key.public_key().expect("public key");
        let algorithm = der(0x30, &der(0x06, &[0x2b, 0x65, 0x70]));
        let common_name = [der(0x06, &[0x55, 0x04, 0x03]), der(0x0c, host.as_bytes())].concat();
        let name = der(0x30, &der(0x31, &der(0x30, &common_name)));
        let validity = der(
            0x30,
            &[der(0x17, b"200101000000Z"), der(0x17, b"491231235959Z")].concat(),
        );
        let alt_names = der(0x30, &der(0x82, host.as_bytes()));
        let san = der(
            0x30,
            &[der(0x06, &[0x55, 0x1d, 0x11]), der(0x04, &alt_names)].concat(),
        );
        let tbs = der(
            0x30,
            &[
                der(0xa0, &der(0x02, &[2])),
                der(0x02, &[1]),
                algorithm.clone(),
                name.clone(),
                validity,
                name,
                spki.as_ref().to_vec(),
                der(0xa3, &der(0x30, &san)),
            ]
            .concat(),
        );
        let signature = key
            .choose_scheme(&[rustls::SignatureScheme::ED25519])
            .expect("scheme")
            .sign(&tbs)
            .expect("sign");
        let bits = [&[0u8][..], &signature].concat();
        let cert = der(0x30, &[tbs, algorithm, der(0x03, &bits)].concat());
        (CertificateDer::from(cert), key_der)
    }

    /// tools/lk-signal-vectors.go tlsEOF: over wss, the server's TCP
    /// connection ends after a frame with no TLS close_notify; gorilla's
    /// next ReadMessage is a 1006 "unexpected EOF".
    #[tokio::test]
    async fn tls_eof_without_close_notify_like_go() {
        let f: Vec<&str> = VECTORS
            .lines()
            .find(|l| l.starts_with("tls-eof\t"))
            .unwrap()
            .split('\t')
            .collect();
        let (first, want) = (unhex(f[1]), text(f[2]));
        let (cert, key) = identity("localhost");
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key)
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).unwrap();
        let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = ln.local_addr().unwrap().port();
        let payload = first.clone();
        let fake = tokio::spawn(async move {
            let (c, _) = ln.accept().await.unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
            let s = acceptor.accept(c).await.unwrap();
            let (r, mut w) = tokio::io::split(s);
            let mut r = tokio::io::BufReader::new(r);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut r, &mut line)
                    .await
                    .unwrap();
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let k = header_value(&head, "Sec-WebSocket-Key");
            let mut reply = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_key(&k)
            )
            .into_bytes();
            reply.extend([0x82, payload.len() as u8]);
            reply.extend(&payload);
            w.write_all(&reply).await.unwrap();
            w.flush().await.unwrap();
            // Drop the TCP connection under TLS: no close_notify.
            let s = r.into_inner().unsplit(w);
            let (tcp, _) = s.into_inner();
            drop(tcp);
        });
        let dialer = Dialer {
            proxies: Proxies::None,
            roots: Arc::new(roots),
            handshake_timeout: HANDSHAKE_TIMEOUT,
        };
        let Conn { mut reader, writer } = dialer
            .dial(&format!("wss://localhost:{port}/rtc"), "t", None)
            .await
            .unwrap();
        assert_eq!(reader.read_message().await.unwrap(), (BINARY, first));
        let e = reader.read_message().await.unwrap_err();
        assert_eq!(e.text(), want);
        writer.close().await;
        fake.await.unwrap();
    }

    /// A writer over one end of a pipe, and the other end.
    fn pipe_writer() -> (Writer, tokio::io::DuplexStream) {
        pipe_writer_sized(1 << 20)
    }

    fn pipe_writer_sized(size: usize) -> (Writer, tokio::io::DuplexStream) {
        let (a, b) = tokio::io::duplex(size);
        let io: BoxIo = Box::new(a);
        let (_r, w) = tokio::io::split(io);
        let (closed, _) = watch::channel(false);
        let addrs = Addrs {
            local: Some("127.0.0.1:1".parse().unwrap()),
            remote: Some("127.0.0.1:2".parse().unwrap()),
        };
        let writer = Writer(Arc::new(WriterInner {
            io: Mutex::new(Some(w)),
            message: Mutex::new(()),
            err: std::sync::Mutex::new(None),
            addrs,
            closed,
            server: false,
        }));
        (writer, b)
    }

    /// Reads client frames off `r`: (fin, opcode, payload).
    async fn client_frames(
        r: &mut tokio::io::DuplexStream,
        want: usize,
    ) -> Vec<(bool, u8, Vec<u8>)> {
        let mut out = Vec::new();
        while out.len() < want {
            let mut h = [0u8; 2];
            r.read_exact(&mut h).await.unwrap();
            let mut n = u64::from(h[1] & 0x7f);
            if n == 126 {
                let mut l = [0u8; 2];
                r.read_exact(&mut l).await.unwrap();
                n = u64::from(u16::from_be_bytes(l));
            } else if n == 127 {
                let mut l = [0u8; 8];
                r.read_exact(&mut l).await.unwrap();
                n = u64::from_be_bytes(l);
            }
            let mut key = [0u8; 4];
            r.read_exact(&mut key).await.unwrap();
            let mut p = vec![0u8; n as usize];
            r.read_exact(&mut p).await.unwrap();
            for (i, b) in p.iter_mut().enumerate() {
                *b ^= key[i % 4];
            }
            out.push((h[0] & 0x80 != 0, h[0] & 0x0f, p));
        }
        out
    }

    /// signaltransport_websocket.go:164-166: SendMessage holds the
    /// transport's lock around WriteMessage, so messages sent at once from
    /// many tasks never interleave their frames; a pong (WriteControl) may
    /// go between two frames of one message, as gorilla allows.
    ///
    /// The pipe holds 1 KiB, so every frame write waits for the reader in
    /// the middle and the writers really overlap.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_messages_do_not_interleave() {
        let (writer, mut peer) = pipe_writer_sized(1024);
        let messages: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 3 * WRITE_CHUNK + 7]).collect();
        let reader = tokio::spawn(async move { client_frames(&mut peer, 8 * 4 + 1).await });
        let mut tasks = Vec::new();
        for m in messages.clone() {
            let w = writer.clone();
            tasks.push(tokio::spawn(async move { w.write_binary(&m).await }));
        }
        let w = writer.clone();
        tasks.push(tokio::spawn(
            async move { w.write_control(PONG, b"p").await },
        ));
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let frames = reader.await.unwrap();
        let mut got: Vec<Vec<u8>> = Vec::new();
        let mut current: Option<Vec<u8>> = None;
        for (fin, op, p) in frames {
            match op {
                PONG => {
                    assert_eq!(p, b"p");
                    continue;
                }
                BINARY => {
                    assert!(current.is_none(), "a message began inside another");
                    current = Some(p);
                }
                0 => current
                    .as_mut()
                    .expect("continuation outside a message")
                    .extend(p),
                op => panic!("opcode {op}"),
            }
            if fin {
                got.push(current.take().unwrap());
            }
        }
        got.sort();
        assert_eq!(got, messages);
    }

    /// tools/lk-signal-vectors.go writeErrors: gorilla's write errors on a
    /// real connection. After a close frame every write is "websocket:
    /// close sent"; after Conn.Close every write fails at SetWriteDeadline
    /// with the same sticky text.
    #[tokio::test]
    async fn write_errors_are_sticky_like_gorilla() {
        let want: Vec<Vec<String>> = VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|f| f[0] == "write-err")
            .map(|f| f[2..5].iter().map(|h| text(h)).collect())
            .collect();
        assert_eq!(want.len(), 2);
        let masked = |r: Result<(), String>| {
            r.err()
                .unwrap_or_default()
                .replace("127.0.0.1:1", "LOCAL")
                .replace("127.0.0.1:2", "REMOTE")
        };

        let (writer, peer) = pipe_writer();
        let got = vec![
            masked(writer.write_control(CLOSE, &1000u16.to_be_bytes()).await),
            masked(writer.write_binary(b"x").await),
            masked(writer.write_control(PING, b"").await),
        ];
        assert_eq!(got, want[0]);
        drop(peer);

        let (writer, peer) = pipe_writer();
        writer.close().await;
        let got = vec![
            String::new(),
            masked(writer.write_binary(b"x").await),
            masked(writer.write_control(CLOSE, &1000u16.to_be_bytes()).await),
        ];
        assert_eq!(got, want[1]);
        drop(peer);
    }

    /// A peer that has stopped reading (tools/lk-stuck-write-vectors.go):
    /// Close returns at once and ends the write; a control frame gives up
    /// on a connection in use without a trace, and spoils it for good when
    /// its own write was cut.
    #[tokio::test]
    async fn stuck_writes_end_like_gorillas() {
        let vectors = include_str!("../../../tests/lk_stuck_write_go_vectors.txt");
        let mut want = vectors.lines();
        let mut check = |name: &str, since: Instant, r: Result<(), String>| {
            let text = r.err().unwrap_or("<nil>".into());
            let text = text
                .replace("127.0.0.1:1", "LOCAL")
                .replace("127.0.0.1:2", "REMOTE");
            let tenths = (since.elapsed().as_millis() + 50) / 100;
            let w: Vec<&str> = want.next().unwrap().split('\t').collect();
            assert_eq!((name, text.as_str()), (w[0], w[2]));
            let w: u128 = w[1].parse().unwrap();
            assert!(tenths.abs_diff(w) <= 3, "{name}: {tenths} against {w}");
        };
        // A write that never ends fails the test instead of hanging it.
        async fn ends<T>(f: impl Future<Output = T>) -> T {
            tokio::time::timeout(Duration::from_secs(5), f)
                .await
                .expect("still blocked after 5 s")
        }
        let (writer, _peer) = pipe_writer_sized(16);
        let w = writer.clone();
        let message = tokio::spawn(async move { w.write_binary(&[0; 64]).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t = Instant::now();
        check(
            "control-waits",
            t,
            ends(writer.write_control(PONG, b"p")).await,
        );
        assert_eq!(writer.sticky(), None);
        let t = Instant::now();
        ends(writer.close()).await;
        let closed = t.elapsed();
        check("message-after", t, ends(message).await.unwrap());
        check("close-returns", Instant::now() - closed, Ok(()));

        let (writer, _peer) = pipe_writer_sized(16);
        let t = Instant::now();
        check(
            "control-stuck",
            t,
            ends(writer.write_control(PONG, &[0; 125])).await,
        );
        let t = Instant::now();
        check("after-stuck", t, ends(writer.write_binary(b"x")).await);
        check(
            "control-again",
            t,
            ends(writer.write_control(PING, b"")).await,
        );
    }

    /// The dialled socket sends Go's keep-alive probes.
    #[tokio::test]
    async fn the_connection_is_kept_alive_like_gos() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (s, _) = tcp(&addr, Instant::now() + Duration::from_secs(5))
            .await
            .unwrap();
        let s = socket2::SockRef::from(&s);
        assert!(s.keepalive().unwrap());
        // socket2 reads these two back on unix only.
        #[cfg(unix)]
        {
            assert_eq!(s.tcp_keepalive_time().unwrap(), Duration::from_secs(15));
            assert_eq!(s.tcp_keepalive_interval().unwrap(), Duration::from_secs(15));
        }
        assert_eq!(s.tcp_keepalive_retries().unwrap(), 9);
    }

    /// Request.Write's header values (the ws token-crlf and token-empty
    /// scenarios check the same on the wire).
    #[test]
    fn header_values_like_go() {
        assert_eq!(wire_header_value("Bearer  a\r\nb\t"), "Bearer  a  b");
        assert_eq!(wire_header_value("Bearer "), "Bearer");
    }

    /// Masks what changes from one connection to the next in a summary:
    /// the room's name, the sids, the node id and the SIF trailer.
    fn live_mask(s: &str, room: &str) -> String {
        let s = s.replace(room, "ROOM");
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some((i, n)) = ["RM_", "PA_", "ND_", "sif_trailer="]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
            .min()
        {
            out.push_str(&rest[..i + n]);
            rest = &rest[i + n..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(rest.len());
            out.push('*');
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }

    /// The live check (ignored: it needs a LiveKit server). With the
    /// server of tools/lk-signal-vectors.go's `live` command running and
    /// that command's output in LK_LIVE_GO, the bot's join, messages,
    /// leave and validate (good and bad token) against the same server
    /// must match Go's: the join and the leave masked, the kinds of
    /// messages, the validate texts (the token masked). LK_LIVE_URL,
    /// LK_LIVE_KEY and LK_LIVE_SECRET name the server; the bot joins
    /// LK_LIVE_ROOM, LK_LIVE_GO_ROOM is the room Go joined.
    #[tokio::test]
    #[ignore]
    async fn live_livekit_like_go() {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k}"));
        let (url, key, secret) = (
            env("LK_LIVE_URL"),
            env("LK_LIVE_KEY"),
            env("LK_LIVE_SECRET"),
        );
        let (room, go_room) = (env("LK_LIVE_ROOM"), env("LK_LIVE_GO_ROOM"));
        let go = std::fs::read_to_string(env("LK_LIVE_GO")).unwrap();
        let field = |tag: &str| -> Vec<Vec<String>> {
            go.lines()
                .map(|l| l.trim_end_matches('\r').split('\t').collect::<Vec<_>>())
                .filter(|f| f[0] == tag)
                .map(|f| f[1..].iter().map(|h| text(h)).collect())
                .collect()
        };
        let token = |secret: &str| {
            let grant = crate::voice::livekit::VideoGrant {
                room_join: true,
                room: room.clone(),
                ..Default::default()
            };
            crate::voice::livekit::access_token(&key, secret, "music-bot", "", &grant, 3600)
                .unwrap()
        };
        let dialer = Dialer {
            proxies: Proxies::None,
            ..Dialer::default()
        };
        let ws_url = super::super::url::join_url(&url).unwrap();
        let deadline = Some(Instant::now() + Duration::from_secs(10));
        let Conn { mut reader, writer } = dialer
            .dial(&ws_url, &token(&secret), deadline)
            .await
            .unwrap();
        let (op, p) = reader.read_message().await.unwrap();
        let mut msgs = vec![summary(&decode(op, &p).unwrap())];
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let worker = tokio::spawn(async move {
            while let Ok((op, p)) = reader.read_message().await {
                let Ok(r) = decode(op, &p) else { return };
                let _ = tx.send(summary(&r));
            }
        });
        tokio::time::sleep(Duration::from_secs(2)).await;
        writer
            .write_binary(&proto::leave(CLIENT_INITIATED))
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), worker).await;
        writer.close().await;
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        let want: Vec<String> = field("live-msg")
            .into_iter()
            .map(|f| f[0].clone())
            .collect();
        // Which messages come, not how many trickles or in which order the
        // server's goroutines sent them.
        let kinds = |v: &[String]| {
            let mut k: Vec<String> = v
                .iter()
                .map(|m| m.split([' ', '\n']).next().unwrap_or("").to_string())
                .collect();
            k.sort();
            k.dedup();
            k
        };
        assert_eq!(
            live_mask(&msgs[0], &room),
            live_mask(&want[0], &go_room),
            "join"
        );
        assert_eq!(msgs.last(), want.last(), "leave");
        assert_eq!(kinds(&msgs), kinds(&want), "kinds");
        let ok = super::super::validate::validate(url.clone(), token(&secret)).await;
        let go_ok = &field("live-validate-ok")[0];
        assert_eq!(ok.err().map(|e| e.text).unwrap_or_default(), go_ok[0]);
        let bad_token = token(&format!("{secret}x"));
        let bad = super::super::validate::validate(url, bad_token.clone()).await;
        let go_bad = &field("live-validate-bad")[0];
        assert_eq!(
            bad.unwrap_err().text.replace(&bad_token, "TOKEN"),
            go_bad[0].replace(&go_bad[1], "TOKEN")
        );
        println!("live: {} messages, kinds {:?}", msgs.len(), kinds(&msgs));
    }

    /// A refused loopback port fails at once, as Go's does on Windows too:
    /// here and through gohttp (validate).
    #[tokio::test]
    async fn refused_loopback_port_fails_at_once() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let dialer = Dialer {
            proxies: Proxies::None,
            ..Dialer::default()
        };
        let t = std::time::Instant::now();
        let e = dialer
            .dial(&format!("ws://127.0.0.1:{port}/rtc"), "t", None)
            .await
            .err()
            .expect("refused");
        // The rest of the text is the system's, in its language.
        assert!(e.text.starts_with("dial tcp 127.0.0.1:"), "{}", e.text);
        let ws = t.elapsed();
        let t = std::time::Instant::now();
        let v = super::super::validate::validate(format!("ws://127.0.0.1:{port}"), "t".into());
        let v = v.await.unwrap_err();
        assert!(v.text.contains("dial tcp 127.0.0.1:"), "{}", v.text);
        let http = t.elapsed();
        println!("refused after {ws:?} (ws), {http:?} (validate)");
        // Of several addresses the first one's error is told.
        let first = std::net::ToSocketAddrs::to_socket_addrs(&("localhost", port))
            .unwrap()
            .next()
            .unwrap();
        let v = super::super::validate::validate(format!("ws://localhost:{port}"), "t".into());
        let text = v.await.unwrap_err().text;
        assert!(text.contains(&format!("dial tcp {first}:")), "{text}");
        assert!(ws < Duration::from_millis(500), "{ws:?}");
        assert!(http < Duration::from_millis(500), "{http:?}");
    }

    /// The join frame of the Go tool's fake (taken from the "ok" scenario's
    /// first reply, after the 101 head).
    fn join_frame() -> Vec<u8> {
        let ok = scenarios().into_iter().find(|s| s.name == "ok").unwrap();
        let reply = &ok.steps[1].1;
        let end = find_head_end(reply).unwrap();
        reply[end..].to_vec()
    }

    #[test]
    fn accept_key_rfc6455() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frames_split_like_gorilla() {
        let f = frame(true, BINARY, &[1, 2, 3]);
        assert_eq!(f[0], 0x82);
        assert_eq!(f[1], 0x83);
        assert_eq!(frame(true, BINARY, &[0; 126])[1], 0x80 | 126);
        assert_eq!(frame(true, BINARY, &[0; 65536])[1], 0x80 | 127);
        assert_eq!(
            close_text(1000, "bye"),
            "websocket: close 1000 (normal): bye"
        );
        assert_eq!(close_text(4000, ""), "websocket: close 4000");
    }

    /// A server connection on one end of a pipe.
    fn served(read: ServerRead) -> (Conn, tokio::io::DuplexStream) {
        let (a, b) = tokio::io::duplex(1 << 20);
        (Conn::server(a, read), b)
    }

    async fn exact(io: &mut tokio::io::DuplexStream, n: usize) -> Vec<u8> {
        let mut b = vec![0; n];
        io.read_exact(&mut b).await.unwrap();
        b
    }

    #[tokio::test]
    async fn the_servers_side_reads_masked_frames_within_its_limit() {
        let read = ServerRead {
            limit: 10,
            idle: None,
        };
        let (mut c, mut peer) = served(read);
        let mut wire = frame(false, BINARY, b"01234");
        wire.extend(frame(true, PING, b"hi"));
        wire.extend(frame(true, 0, b"56789"));
        peer.write_all(&wire).await.unwrap();
        let got = c.reader.read_message().await.unwrap();
        assert_eq!(got, (BINARY, b"0123456789".to_vec()));
        // The pong, unmasked.
        assert_eq!(exact(&mut peer, 4).await, [0x8a, 2, b'h', b'i']);
        // One byte more, over two frames: 1009 without a text.
        let mut wire = frame(false, TEXT, b"01234");
        wire.extend(frame(true, 0, b"567890"));
        peer.write_all(&wire).await.unwrap();
        let e = c.reader.read_message().await.unwrap_err();
        assert_eq!(e.text(), "websocket: read limit exceeded");
        assert_eq!(exact(&mut peer, 4).await, [0x88, 2, 0x03, 0xf1]);

        let (mut c, mut peer) = served(read);
        peer.write_all(&[0x82, 1, 7]).await.unwrap();
        let e = c.reader.read_message().await.unwrap_err();
        assert_eq!(e.text(), "websocket: bad MASK");
        assert_eq!(exact(&mut peer, 4).await, [0x88, 10, 0x03, 0xea]);
        assert_eq!(exact(&mut peer, 8).await, b"bad MASK");
    }

    #[tokio::test]
    async fn the_servers_frames_split_like_gorillas() {
        let limit = Duration::from_secs(10);
        let (c, mut peer) = served(ServerRead {
            limit: 10,
            idle: None,
        });
        for (len, json, frames) in [
            (3, true, vec![(0x81, 3)]),
            (4096, true, vec![(0x81, 4096)]),
            (8220, true, vec![(0x01, 4096), (0x00, 4096), (0x80, 28)]),
            (8221, true, vec![(0x01, 8221), (0x80, 0)]),
            (8221, false, vec![(0x81, 8221)]),
        ] {
            let text = vec![b'x'; len];
            c.writer.write_text(&text, json, limit).await.unwrap();
            for (first, size) in frames {
                let h = exact(&mut peer, 2).await;
                let n = match h[1] {
                    126 => {
                        let l = exact(&mut peer, 2).await;
                        usize::from(u16::from_be_bytes([l[0], l[1]]))
                    }
                    n => usize::from(n),
                };
                assert_eq!((h[0], n), (first, size), "{len} {json}");
                exact(&mut peer, n).await;
            }
        }
        c.writer.kill();
        assert!(c.writer.write_text(b"x", false, limit).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_pong_moves_the_servers_read_deadline() {
        let (mut c, mut peer) = served(ServerRead {
            limit: 100,
            idle: Some(Duration::from_secs(45)),
        });
        let started = Instant::now();
        let reading = tokio::spawn(async move { c.reader.read_message().await });
        tokio::time::sleep(Duration::from_secs(30)).await;
        peer.write_all(&frame(true, PONG, b"")).await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        peer.write_all(&frame(true, PING, b"")).await.unwrap();
        let e = reading.await.unwrap().unwrap_err();
        assert_eq!(e.text(), "read tcp: i/o timeout");
        assert_eq!(started.elapsed().as_secs(), 75);
    }
}
