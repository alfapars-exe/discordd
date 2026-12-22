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
//!   close carrying gorilla's text; no read limit; text frames are not
//!   checked for UTF-8.
//! - close: like `Conn.Close` it sends no close frame; over TLS a
//!   close_notify goes out first.
//!
//! The framing is written here rather than taken from tokio-tungstenite
//! because tungstenite echoes the close reason and checks UTF-8, where
//! gorilla does neither.

use crate::gohttp::proxy;
use crate::msgextras::gourl::{self, Url};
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
#[derive(Clone)]
pub enum Proxies {
    /// http.ProxyFromEnvironment (read once per process).
    Environment,
    /// A fixed configuration (tests).
    Fixed(Arc<proxy::Config>),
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
    let u = gourl::parse(raw.as_bytes()).ok_or_else(|| format!("parse {raw:?}: invalid URL"))?;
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

async fn tcp(addr: &str, deadline: Instant) -> Result<(TcpStream, Addrs), String> {
    let s = until(
        deadline,
        async {
            TcpStream::connect(addr)
                .await
                .map_err(|e| format!("dial tcp {addr}: {}", io_text(&e)))
        },
        || format!("dial tcp {addr}: i/o timeout"),
    )
    .await?;
    let _ = s.set_nodelay(true);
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
        // strings.SplitN(resp.Status, " ", 2)[1]
        return Err(head
            .status_text
            .split_once(' ')
            .map(|(_, t)| t.to_string())
            .unwrap_or_default());
    }
    Ok(())
}

/// golang.org/x/net/proxy's SOCKS5 CONNECT (no auth, or user/password when
/// the proxy URL has user info). The host is sent as a name unless it is
/// an IP.
async fn connect_socks5(
    io: &mut BoxIo,
    addrs: Addrs,
    proxy_url: &Url,
    target: &str,
    deadline: Instant,
) -> Result<(), String> {
    let fail = |what: &str| {
        format!(
            "socks connect tcp {}->{target}: {what}",
            addrs.remote.map(|a| a.to_string()).unwrap_or_default()
        )
    };
    let (host, port) = crate::gohttp::idna::split_host_port(target.as_bytes())
        .ok_or_else(|| fail("invalid address"))?;
    let port: u16 = String::from_utf8_lossy(&port)
        .parse()
        .map_err(|_| fail("invalid port"))?;
    let user = proxy_url.user.clone();
    until(
        deadline,
        async {
            let rw = |e: std::io::Error| fail(&io_text(&e));
            let methods: &[u8] = if user.is_some() {
                &[5, 2, 0, 2]
            } else {
                &[5, 1, 0]
            };
            io.write_all(methods).await.map_err(rw)?;
            let mut r = [0u8; 2];
            io.read_exact(&mut r).await.map_err(rw)?;
            if r[0] != 5 {
                return Err(fail(&format!("unexpected protocol version {}", r[0])));
            }
            match r[1] {
                0 => {}
                2 => {
                    let u = user.clone().unwrap_or(gourl::Userinfo {
                        username: Vec::new(),
                        password: None,
                    });
                    let pw = u.password.unwrap_or_default();
                    let mut m = vec![1, u.username.len() as u8];
                    m.extend(&u.username);
                    m.push(pw.len() as u8);
                    m.extend(&pw);
                    io.write_all(&m).await.map_err(rw)?;
                    io.read_exact(&mut r).await.map_err(rw)?;
                    if r[1] != 0 {
                        return Err(fail("username/password authentication failed"));
                    }
                }
                0xff => return Err(fail("no acceptable authentication methods")),
                m => return Err(fail(&format!("unsupported authentication method {m}"))),
            }
            let mut m = vec![5, 1, 0];
            let h = String::from_utf8_lossy(&host).into_owned();
            match h.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(v4)) => {
                    m.push(1);
                    m.extend(v4.octets());
                }
                Ok(std::net::IpAddr::V6(v6)) => {
                    m.push(4);
                    m.extend(v6.octets());
                }
                Err(_) => {
                    m.push(3);
                    m.push(h.len() as u8);
                    m.extend(h.as_bytes());
                }
            }
            m.extend(port.to_be_bytes());
            io.write_all(&m).await.map_err(rw)?;
            let mut rep = [0u8; 4];
            io.read_exact(&mut rep).await.map_err(rw)?;
            if rep[1] != 0 {
                return Err(fail(&format!("unknown error {}", rep[1])));
            }
            let skip = match rep[3] {
                1 => 4,
                4 => 16,
                3 => {
                    let mut l = [0u8; 1];
                    io.read_exact(&mut l).await.map_err(rw)?;
                    usize::from(l[0])
                }
                _ => return Err(fail("unknown address type")),
            };
            let mut rest = vec![0u8; skip + 2];
            io.read_exact(&mut rest).await.map_err(rw)?;
            Ok(())
        },
        || fail("i/o timeout"),
    )
    .await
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
        };
        let (target, target_host) = host_port(&u);
        let (mut io, addrs): (BoxIo, Addrs) = match &proxy_url {
            None => {
                let (s, a) = tcp(&target, deadline).await?;
                (Box::new(s), a)
            }
            Some(p) => {
                let (paddr, phost) = host_port(p);
                let (s, a) = tcp(&paddr, deadline).await?;
                let mut io: BoxIo = Box::new(s);
                match p.scheme.as_slice() {
                    b"http" => connect_proxy(&mut io, a, p, &target, deadline).await?,
                    b"https" => {
                        io = tls(io, &phost, &self.roots, deadline).await?;
                        connect_proxy(&mut io, a, p, &target, deadline).await?;
                    }
                    b"socks5" | b"socks5h" => {
                        connect_socks5(&mut io, a, p, &target, deadline).await?
                    }
                    s => {
                        return Err(DialError::new(format!(
                            "proxy: unknown scheme: {}",
                            String::from_utf8_lossy(s)
                        )));
                    }
                }
                (io, a)
            }
        };
        if u.scheme == b"https" {
            io = tls(io, &target_host, &self.roots, deadline).await?;
        }

        // Request.Write: the request line, Host, User-Agent, then the
        // header sorted by name.
        let host =
            crate::gohttp::idna::punycode_host_port(&u.host).unwrap_or_else(|_| u.host.clone());
        let head = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Go-http-client/1.1\r\nAuthorization: Bearer {token}\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUpgrade: websocket\r\n\r\n",
            String::from_utf8_lossy(&u.request_uri()),
            String::from_utf8_lossy(&host),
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
        let (raw, mut rest) = read_head(&mut io, addrs, deadline).await?;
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
        let (r, w) = tokio::io::split(io);
        let (closed_tx, closed_rx) = watch::channel(false);
        let writer = Writer(Arc::new(WriterInner {
            io: Mutex::new(Some(w)),
            close_sent: Mutex::new(false),
            closed: closed_tx,
        }));
        rest.reserve(4096);
        Ok(Conn {
            reader: Reader {
                io: r,
                buf: rest,
                pos: 0,
                addrs,
                writer: writer.clone(),
                closed: closed_rx,
                err: None,
                read_final: true,
            },
            writer,
        })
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

struct WriterInner {
    io: Mutex<Option<WriteHalf<BoxIo>>>,
    close_sent: Mutex<bool>,
    closed: watch::Sender<bool>,
}

/// The writing side: whole frames under one lock, as gorilla's write
/// mutex does.
#[derive(Clone)]
pub struct Writer(Arc<WriterInner>);

fn mask_key() -> [u8; 4] {
    let mut k = [0u8; 4];
    getrandom::fill(&mut k).expect("random");
    k
}

/// One client frame, masked.
fn frame(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(op | if fin { 0x80 } else { 0 });
    let n = payload.len();
    if n >= 65536 {
        out.push(0x80 | 127);
        out.extend((n as u64).to_be_bytes());
    } else if n > 125 {
        out.push(0x80 | 126);
        out.extend((n as u16).to_be_bytes());
    } else {
        out.push(0x80 | n as u8);
    }
    let key = mask_key();
    out.extend(key);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    out
}

impl Writer {
    async fn write_frame(&self, bytes: &[u8]) -> Result<(), String> {
        let mut io = self.0.io.lock().await;
        let Some(w) = io.as_mut() else {
            return Err("use of closed network connection".into());
        };
        w.write_all(bytes).await.map_err(|e| e.to_string())?;
        w.flush().await.map_err(|e| e.to_string())
    }

    /// Conn.WriteMessage(BinaryMessage, data): frames of up to 4096 bytes,
    /// the first with the binary opcode, the rest continuations.
    pub async fn write_binary(&self, data: &[u8]) -> Result<(), String> {
        self.write_message(BINARY, data).await
    }

    pub async fn write_message(&self, op: u8, data: &[u8]) -> Result<(), String> {
        if *self.0.close_sent.lock().await {
            return Err(ERR_CLOSE_SENT.into());
        }
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[]]
        } else {
            data.chunks(WRITE_CHUNK).collect()
        };
        let last = chunks.len() - 1;
        for (i, c) in chunks.into_iter().enumerate() {
            let op = if i == 0 { op } else { 0 };
            self.write_frame(&frame(i == last, op, c)).await?;
        }
        Ok(())
    }

    /// WriteControl: errors are the caller's to ignore. A close marks the
    /// connection so that later messages fail with "websocket: close sent".
    async fn write_control(&self, op: u8, payload: &[u8]) -> Result<(), String> {
        if *self.0.close_sent.lock().await {
            return Err(ERR_CLOSE_SENT.into());
        }
        if op == CLOSE {
            *self.0.close_sent.lock().await = true;
        }
        let f = frame(true, op, payload);
        let w = tokio::time::timeout(Duration::from_secs(1), self.write_frame(&f));
        w.await.unwrap_or_else(|_| Err("i/o timeout".into()))
    }

    /// Conn.Close: no close frame; TLS sends close_notify, then the
    /// connection is shut and the reader stops.
    pub async fn close(&self) {
        let mut io = self.0.io.lock().await;
        if let Some(mut w) = io.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), w.shutdown()).await;
        }
        let _ = self.0.closed.send(true);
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
}

impl Reader {
    /// Makes `n` bytes available at `pos`.
    async fn fill(&mut self, n: usize) -> Result<(), ReadError> {
        while self.buf.len() - self.pos < n {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let mut chunk = vec![0u8; (n - self.buf.len()).max(4096)];
            let read = tokio::select! {
                r = self.io.read(&mut chunk) => r,
                _ = self.closed.wait_for(|c| *c) => {
                    return Err(ReadError::Other(self.addrs.op("read", "use of closed network connection")));
                }
            };
            match read {
                Ok(0) => return Err(unexpected_eof()),
                Ok(k) => self.buf.extend_from_slice(&chunk[..k]),
                Err(e) => return Err(ReadError::Other(self.addrs.op("read", &io_text(&e)))),
            }
        }
        Ok(())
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

    /// advanceFrame: the next data frame's (opcode, fin, payload), control
    /// frames answered on the way.
    async fn next_frame(&mut self) -> Result<(u8, bool, Vec<u8>), ReadError> {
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
            if masked {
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
            let payload = self.take(len as usize).await?;
            match op {
                PONG => continue,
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
                _ => return Ok((op, fin, payload)),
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
        let (op, mut fin, mut data) = loop {
            let (op, fin, p) = self.next_frame().await?;
            if op == TEXT || op == BINARY {
                break (op, fin, p);
            }
        };
        while !fin {
            let (op, f, p) = self.next_frame().await?;
            if op != 0 {
                return Err(ReadError::Other(
                    "websocket: internal error, unexpected text or binary in Reader".into(),
                ));
            }
            data.extend(p);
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
        assert_eq!(all.len(), 19);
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
}
