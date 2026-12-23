//! Sockets, TLS and the dial of the Klipy client: net.Dialer, crypto/tls
//! and Transport.dialConn as http.DefaultTransport runs them, on the async
//! runtime. No call holds a thread: every wait is a timer or a socket
//! becoming ready, and every one of them ends at its deadline.
//!
//! - `Wire` is a net.Conn under a deadline. `Tcp` is the socket; `Tls<U>`
//!   is a TLS session over any wire, so the tunnel through an `https://`
//!   proxy is `Tls<Tls<Tcp>>`.
//! - `Dialer::dial` is dialConn for `https://api.klipy.com`: the proxy
//!   http.ProxyFromEnvironment names (httpproxy.rs), the TCP connection
//!   (30 seconds, the resolver included, IPv6 and IPv4 raced as
//!   net.Dialer.dialParallel races them), then for a proxy its own
//!   handshake: TLS for `https://`, SOCKS5 for `socks5://` and
//!   `socks5h://`, CONNECT otherwise (one minute), and last the TLS
//!   handshake with Klipy (10 seconds, TLSHandshakeTimeout).
//! - Lookups of one name run one at a time and share the answer, as the
//!   resolver's singleflight group does.

use super::{HOST, MAX_HEAD, PORT, Stop, USER_AGENT, left, parse_head, transfer};
use crate::msgextras::gourl::{self, Url};
use crate::uploads::httpproxy;
use std::collections::HashMap;
use std::future::Future;
use std::io::{BufRead, ErrorKind, Write};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::watch;

/// net.Dialer.Timeout of http.DefaultTransport.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);
/// net.Dialer.KeepAlive of http.DefaultTransport and net's default probe
/// interval and count (defaultTCPKeepAliveInterval, defaultTCPKeepAliveCount).
const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_COUNT: u32 = 9;
/// net.Dialer.FallbackDelay's default.
const FALLBACK_DELAY: Duration = Duration::from_millis(300);
/// http.DefaultTransport.TLSHandshakeTimeout.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// dialConn's limit on the CONNECT exchange.
const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// What one read from below asks for: bufio's default buffer.
const RAW: usize = 4096;

fn until(deadline: Instant) -> tokio::time::Instant {
    tokio::time::Instant::from_std(deadline)
}

/// No deadline. dialConn gives the SOCKS5 handshake none: a proxy that
/// never answers keeps its dial, and the connection to it, for as long as
/// it likes, in Go and here.
fn never() -> Instant {
    Instant::now() + Duration::from_secs(30 * 365 * 86_400)
}

fn failed(e: std::io::Error) -> Stop {
    Stop::Failed(e.to_string())
}

/// Bytes both ways under a deadline (a net.Conn with SetDeadline).
pub(super) trait Wire: Send {
    /// Waits for bytes: at most `buf.len()` of them; 0 is the peer's end.
    fn read(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
    ) -> impl Future<Output = Result<usize, Stop>> + Send;

    fn write_all(
        &mut self,
        bytes: &[u8],
        deadline: Instant,
    ) -> impl Future<Output = Result<(), Stop>> + Send;

    /// A read that does not wait: WouldBlock when nothing has arrived.
    fn try_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;

    /// Writes what the socket takes at once.
    fn try_write(&mut self, bytes: &[u8]);

    /// Ends the layer: a TLS session says close_notify if the socket takes
    /// it at once (tls.Conn.Close).
    fn close(&mut self);
}

/// A TCP connection. The socket is shared with the task that watches an
/// idle connection (klipy.rs), which only waits for it to become readable.
pub(super) struct Tcp(pub(super) Arc<TcpStream>);

impl Wire for Tcp {
    async fn read(&mut self, buf: &mut [u8], deadline: Instant) -> Result<usize, Stop> {
        loop {
            left(deadline)?;
            match tokio::time::timeout_at(until(deadline), self.0.readable()).await {
                Err(_) => return Err(Stop::Timeout),
                Ok(Err(e)) => return Err(failed(e)),
                Ok(Ok(())) => {}
            }
            match self.0.try_read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(failed(e)),
            }
        }
    }

    async fn write_all(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<(), Stop> {
        while !bytes.is_empty() {
            left(deadline)?;
            match tokio::time::timeout_at(until(deadline), self.0.writable()).await {
                Err(_) => return Err(Stop::Timeout),
                Ok(Err(e)) => return Err(failed(e)),
                Ok(Ok(())) => {}
            }
            match self.0.try_write(bytes) {
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(())
    }

    fn try_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.try_read(buf)
    }

    fn try_write(&mut self, bytes: &[u8]) {
        let _ = self.0.try_write(bytes);
    }

    fn close(&mut self) {}
}

/// A TLS client session over a wire (tls.Client).
pub(super) struct Tls<U> {
    session: rustls::ClientConnection,
    under: U,
    /// Read from below and not yet given to the session: `raw[pos..len]`.
    raw: Box<[u8; RAW]>,
    pos: usize,
    len: usize,
    /// The wire below has ended.
    eof: bool,
    /// The first three bytes the peer sent: a record's type and version.
    start: Vec<u8>,
}

impl<U: Wire> Tls<U> {
    fn new(session: rustls::ClientConnection, under: U) -> Self {
        Tls {
            session,
            under,
            raw: Box::new([0; RAW]),
            pos: 0,
            len: 0,
            eof: false,
            start: Vec::with_capacity(3),
        }
    }

    /// Plaintext that is already here: at most what is left of one record,
    /// as tls.Conn.Read hands it out. None: the session needs more bytes.
    fn take(&mut self, buf: &mut [u8]) -> Option<Result<usize, Stop>> {
        let mut reader = self.session.reader();
        match reader.fill_buf() {
            // Empty: the peer said close_notify.
            Ok(chunk) => {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                reader.consume(n);
                Some(Ok(n))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => None,
            // The wire ended without close_notify: crypto/tls reports that
            // as io.EOF at a record boundary.
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Some(Ok(0)),
            Err(e) => Some(Err(failed(e))),
        }
    }

    /// What the session has to send, as bytes for the wire below.
    fn outgoing(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while self.session.wants_write() {
            if self.session.write_tls(&mut out).is_err() {
                break;
            }
        }
        out
    }

    async fn flush(&mut self, deadline: Instant) -> Result<(), Stop> {
        if !self.session.wants_write() {
            return Ok(());
        }
        let out = self.outgoing();
        self.under.write_all(&out, deadline).await
    }

    /// Gives the session the next bytes read from below.
    fn give(&mut self) -> Result<(), Stop> {
        let mut rest = &self.raw[self.pos..self.len];
        if self.start.len() < 3 {
            let more = rest.len().min(3 - self.start.len());
            self.start.extend_from_slice(&rest[..more]);
        }
        let n = self.session.read_tls(&mut rest).map_err(failed)?;
        self.pos += n;
        if let Err(e) = self.session.process_new_packets() {
            // The alert goes out if the socket takes it at once. A first
            // record of type 0x80 (an SSLv2 hello) gets crypto/tls's
            // protocol_version alert, in a TLS 1.0 record as nothing was
            // negotiated yet (conn.go:645-648, :1014-1018). Any other peer
            // whose first bytes are not a TLS record gets none: crypto/tls
            // only closes on "first record does not look like a TLS
            // handshake" (:664-670).
            let first = self.session.protocol_version().is_none();
            let sslv2 = first && self.start.first() == Some(&0x80);
            let stranger = first
                && matches!(self.start[..], [kind, major, _] if !matches!(kind, 0x15 | 0x16) || major >= 0x10);
            let out = self.outgoing();
            if sslv2 {
                self.under.try_write(&SSLV2_ALERT);
            } else if !stranger {
                self.under.try_write(&out);
            }
            return Err(Stop::Failed(e.to_string()));
        }
        Ok(())
    }

    /// The wire below has ended: the session learns it.
    fn ended(&mut self) {
        self.eof = true;
        let _ = self.session.read_tls(&mut std::io::empty());
    }

    /// Waits for more from below and gives it to the session.
    async fn feed(&mut self, deadline: Instant) -> Result<(), Stop> {
        if self.pos == self.len {
            if self.eof {
                return Err(Stop::Eof);
            }
            let n = self.under.read(&mut self.raw[..], deadline).await?;
            (self.pos, self.len) = (0, n);
            if n == 0 {
                self.ended();
                return Ok(());
            }
        }
        self.give()
    }

    /// tls.Conn.HandshakeContext.
    async fn handshake(&mut self, deadline: Instant) -> Result<(), Stop> {
        while self.session.is_handshaking() {
            self.flush(deadline).await?;
            if !self.session.is_handshaking() {
                break;
            }
            if self.eof {
                return Err(Stop::Eof);
            }
            self.feed(deadline).await?;
        }
        self.flush(deadline).await
    }

    #[cfg(test)]
    pub(super) fn session(&self) -> &rustls::ClientConnection {
        &self.session
    }
}

impl<U: Wire> Wire for Tls<U> {
    async fn read(&mut self, buf: &mut [u8], deadline: Instant) -> Result<usize, Stop> {
        loop {
            if let Some(taken) = self.take(buf) {
                return taken;
            }
            // A key update or an alert the session owes the peer.
            self.flush(deadline).await?;
            self.feed(deadline).await?;
        }
    }

    async fn write_all(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<(), Stop> {
        while !bytes.is_empty() {
            let n = self.session.writer().write(bytes).map_err(failed)?;
            bytes = &bytes[n..];
            self.flush(deadline).await?;
        }
        Ok(())
    }

    fn try_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.take(buf) {
                Some(Ok(n)) => return Ok(n),
                Some(Err(stop)) => return Err(std::io::Error::other(stop.text())),
                None => {}
            }
            if self.pos == self.len {
                let n = self.under.try_read(&mut self.raw[..])?;
                (self.pos, self.len) = (0, n);
                if n == 0 {
                    self.ended();
                    continue;
                }
            }
            self.give()
                .map_err(|stop| std::io::Error::other(stop.text()))?;
        }
    }

    fn try_write(&mut self, bytes: &[u8]) {
        if self.session.writer().write_all(bytes).is_ok() {
            let out = self.outgoing();
            self.under.try_write(&out);
        }
    }

    fn close(&mut self) {
        self.session.send_close_notify();
        let out = self.outgoing();
        self.under.try_write(&out);
        self.under.close();
    }
}

/// The connection to Klipy as the HTTP layer uses it: TLS over the socket
/// or over the tunnel a proxy opened, or over TLS to an `https://` proxy.
pub(super) enum Link {
    Direct(Box<Tls<Tcp>>),
    Nested(Box<Tls<Tls<Tcp>>>),
}

impl Link {
    pub(super) async fn read(&mut self, buf: &mut [u8], deadline: Instant) -> Result<usize, Stop> {
        match self {
            Link::Direct(tls) => tls.read(buf, deadline).await,
            Link::Nested(tls) => tls.read(buf, deadline).await,
        }
    }

    pub(super) async fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), Stop> {
        match self {
            Link::Direct(tls) => tls.write_all(bytes, deadline).await,
            Link::Nested(tls) => tls.write_all(bytes, deadline).await,
        }
    }

    pub(super) fn try_read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Link::Direct(tls) => tls.try_read(buf),
            Link::Nested(tls) => tls.try_read(buf),
        }
    }

    pub(super) fn close(&mut self) {
        match self {
            Link::Direct(tls) => tls.close(),
            Link::Nested(tls) => tls.close(),
        }
    }

    /// The socket underneath, for the task that watches an idle connection.
    pub(super) fn socket(&self) -> Arc<TcpStream> {
        match self {
            Link::Direct(tls) => tls.under.0.clone(),
            Link::Nested(tls) => tls.under.under.0.clone(),
        }
    }

    /// Whether the handshake with Klipy resumed an earlier session.
    #[cfg(test)]
    pub(super) fn resumed(&self) -> bool {
        let kind = match self {
            Link::Direct(tls) => tls.session().handshake_kind(),
            Link::Nested(tls) => tls.session().handshake_kind(),
        };
        matches!(kind, Some(rustls::HandshakeKind::Resumed))
    }
}

// ---------------------------------------------------------------- resolver

type Found = Result<Vec<SocketAddr>, String>;

/// The lookups in flight, by name and port (the resolver's lookupGroup):
/// each is waited for through its receiver.
type Flights = HashMap<(String, u16), watch::Receiver<Option<Found>>>;

static LOOKUPS: LazyLock<Mutex<Flights>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many lookups were handed to the system resolver.
#[cfg(test)]
pub(super) static LOOKUPS_STARTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The addresses of a host. The system resolver has no deadline and cannot
/// be stopped, so it runs aside, once per name however many callers wait,
/// and a caller stops waiting at its own deadline.
pub(super) async fn lookup(host: &str, port: u16, deadline: Instant) -> Found {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let key = (host.to_string(), port);
    let mut waiting = {
        let mut flights = LOOKUPS.lock().expect("lookups");
        match flights.get(&key) {
            Some(rx) => rx.clone(),
            None => {
                let (tx, rx) = watch::channel(None);
                flights.insert(key.clone(), rx.clone());
                #[cfg(test)]
                LOOKUPS_STARTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let name = key.clone();
                    let found = tokio::task::spawn_blocking(move || {
                        (name.0.as_str(), name.1)
                            .to_socket_addrs()
                            .map(|a| a.collect::<Vec<SocketAddr>>())
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                    // Forgotten before it is announced: the next caller
                    // asks the resolver again.
                    LOOKUPS.lock().expect("lookups").remove(&key);
                    let _ = tx.send(Some(found));
                });
                rx
            }
        }
    };
    match tokio::time::timeout_at(until(deadline), waiting.wait_for(|v| v.is_some())).await {
        Ok(Ok(found)) => match found.as_ref() {
            Some(Ok(addrs)) if addrs.is_empty() => Err(format!("lookup {host}: no such host")),
            Some(Ok(addrs)) => Ok(addrs.clone()),
            Some(Err(e)) => Err(format!("lookup {host}: {e}")),
            None => Err(format!("lookup {host}: no answer")),
        },
        Ok(Err(_)) => Err(format!("lookup {host}: resolver stopped")),
        Err(_) => Err(format!("lookup {host}: i/o timeout")),
    }
}

// ---------------------------------------------------------------- dialling

/// The keep-alive probes net.Dialer turns on (KeepAlive 30 s on the default
/// transport; the interval and count are net's defaults).
fn set_keepalive(tcp: &TcpStream) {
    let probes = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_COUNT);
    let _ = socket2::SockRef::from(tcp).set_tcp_keepalive(&probes);
}

async fn connect(addr: SocketAddr, deadline: Instant) -> Result<TcpStream, String> {
    left(deadline).map_err(|s| s.text())?;
    match tokio::time::timeout_at(until(deadline), TcpStream::connect(addr)).await {
        Err(_) => Err(format!("dial tcp {addr}: i/o timeout")),
        Ok(Err(e)) => Err(format!("dial tcp {addr}: {e}")),
        Ok(Ok(tcp)) => {
            let _ = tcp.set_nodelay(true);
            set_keepalive(&tcp);
            Ok(tcp)
        }
    }
}

/// net's partialDeadline: an equal share of the time left for each address
/// still to try, but not under two seconds while that much is left.
fn partial_deadline(now: Instant, deadline: Instant, remaining: usize) -> Option<Instant> {
    let left = deadline.saturating_duration_since(now);
    if left.is_zero() {
        return None;
    }
    let minimum = Duration::from_secs(2);
    let mut share = left / remaining as u32;
    if share < minimum {
        share = left.min(minimum);
    }
    Some(now + share)
}

/// sysDialer.dialSerial: the addresses one after another; the first
/// connection, or the first error.
async fn dial_serial(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    let mut first: Option<String> = None;
    for (i, addr) in addrs.iter().enumerate() {
        let Some(share) = partial_deadline(Instant::now(), deadline, addrs.len() - i) else {
            first.get_or_insert_with(|| format!("dial tcp {addr}: i/o timeout"));
            break;
        };
        match connect(*addr, share).await {
            Ok(tcp) => return Ok(tcp),
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    Err(first.unwrap_or_else(|| "dial tcp: missing address".into()))
}

/// sysDialer.dialParallel (RFC 6555): the addresses of the first one's
/// family are tried at once, the others after `FALLBACK_DELAY` or as soon
/// as the first family has failed; the first connection wins.
async fn dial_parallel(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    let label = addrs.first().is_some_and(SocketAddr::is_ipv4);
    let (primaries, fallbacks): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| a.is_ipv4() == label);
    if fallbacks.is_empty() {
        return dial_serial(&primaries, deadline).await;
    }
    let primary = dial_serial(&primaries, deadline);
    let fallback = dial_serial(&fallbacks, deadline);
    let timer = tokio::time::sleep(FALLBACK_DELAY);
    tokio::pin!(primary, fallback, timer);
    let (mut primary_error, mut fallback_error) = (None::<String>, None::<String>);
    let mut fallback_started = false;
    loop {
        tokio::select! {
            r = &mut primary, if primary_error.is_none() => match r {
                Ok(tcp) => return Ok(tcp),
                Err(e) => {
                    if fallback_error.is_some() {
                        return Err(e);
                    }
                    primary_error = Some(e);
                    fallback_started = true;
                }
            },
            () = &mut timer, if !fallback_started => fallback_started = true,
            r = &mut fallback, if fallback_started && fallback_error.is_none() => match r {
                Ok(tcp) => return Ok(tcp),
                Err(e) => {
                    if let Some(first) = primary_error {
                        return Err(first);
                    }
                    fallback_error = Some(e);
                }
            },
        }
    }
}

async fn read_exact<W: Wire>(
    wire: &mut W,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<(), String> {
    let mut at = 0;
    while at < buf.len() {
        match wire.read(&mut buf[at..], deadline).await {
            Ok(0) => return Err("unexpected EOF".into()),
            Ok(n) => at += n,
            Err(stop) => return Err(stop.text()),
        }
    }
    Ok(())
}

/// The CONNECT request of Transport.dialConn for an https target behind an
/// http proxy, as Request.Write writes it.
pub(super) fn connect_request(auth: Option<&str>) -> String {
    let mut request = format!(
        "CONNECT {HOST}:{PORT} HTTP/1.1\r\nHost: {HOST}:{PORT}\r\nUser-Agent: {USER_AGENT}\r\n"
    );
    if let Some(auth) = auth {
        request.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    request.push_str("\r\n");
    request
}

/// connectMethod.proxyAuth: `Basic` credentials from the proxy URL.
fn proxy_auth(proxy: &Url) -> Option<String> {
    use base64::Engine;
    let user = proxy.user.as_ref()?;
    let mut pair = user.username.clone();
    pair.push(b':');
    pair.extend_from_slice(user.password.as_deref().unwrap_or_default());
    Some(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(pair)
    ))
}

/// The CONNECT exchange: Go's request, and only a 200 opens the tunnel.
/// The reply is read through a 4096-byte buffer and what that buffer holds
/// past the reply's head is thrown away with it, as dialConn does.
async fn connect_tunnel<W: Wire>(
    wire: &mut W,
    auth: Option<&str>,
    deadline: Instant,
) -> Result<(), String> {
    wire.write_all(connect_request(auth).as_bytes(), deadline)
        .await
        .map_err(|s| s.text())?;
    let mut buffered: Vec<u8> = Vec::with_capacity(RAW);
    let mut chunk = [0u8; RAW];
    let mut head: Vec<u8> = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    let mut budget = MAX_HEAD;
    loop {
        // bufio.Reader.ReadLine: up to the next LF, or the whole buffer
        // when it is full without one.
        let whole = match buffered.iter().position(|&b| b == b'\n') {
            Some(lf) => {
                line.extend_from_slice(&buffered[..lf]);
                buffered.drain(..=lf);
                true
            }
            None if buffered.len() == RAW => {
                line.append(&mut buffered);
                false
            }
            None => {
                if budget == 0 {
                    return Err("unexpected EOF".into());
                }
                let room = (RAW - buffered.len()).min(budget);
                match wire.read(&mut chunk[..room], deadline).await {
                    Ok(0) => return Err("unexpected EOF".into()),
                    Ok(n) => {
                        budget -= n;
                        buffered.extend_from_slice(&chunk[..n]);
                    }
                    Err(stop) => return Err(stop.text()),
                }
                continue;
            }
        };
        if !whole {
            continue;
        }
        if line.ends_with(b"\r") {
            line.pop();
        }
        if line.is_empty() {
            if head.is_empty() {
                return Err("malformed HTTP response \"\"".into());
            }
            break;
        }
        if !head.is_empty() {
            head.push(b'\n');
        }
        head.append(&mut line);
    }
    let parsed = parse_head(&head, false)?;
    transfer(&parsed)?;
    if parsed.status != 200 {
        return Err(format!("proxy refused CONNECT: {}", parsed.status));
    }
    Ok(())
}

/// The SOCKS5 handshake of net/http's socksDialer.connect for
/// `api.klipy.com:443`: no authentication, or user name and password when
/// the proxy URL has them; the target goes as a name, not an address.
async fn socks5<W: Wire>(
    wire: &mut W,
    user: Option<(&[u8], &[u8])>,
    deadline: Instant,
) -> Result<(), String> {
    let send = |s: Stop| s.text();
    let hello: &[u8] = if user.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    };
    wire.write_all(hello, deadline).await.map_err(send)?;
    let mut answer = [0u8; 2];
    read_exact(wire, &mut answer, deadline).await?;
    if answer[0] != 5 {
        return Err(format!("unexpected protocol version {}", answer[0]));
    }
    if answer[1] == 0xff {
        return Err("no acceptable authentication methods".into());
    }
    if let Some((name, password)) = user {
        match answer[1] {
            0 => {}
            2 => {
                if name.is_empty() || name.len() > 255 || password.len() > 255 {
                    return Err("invalid username/password".into());
                }
                let mut login = vec![1, name.len() as u8];
                login.extend_from_slice(name);
                login.push(password.len() as u8);
                login.extend_from_slice(password);
                wire.write_all(&login, deadline).await.map_err(send)?;
                read_exact(wire, &mut answer, deadline).await?;
                if answer[0] != 1 {
                    return Err("invalid username/password version".into());
                }
                if answer[1] != 0 {
                    return Err("username/password authentication failed".into());
                }
            }
            other => return Err(format!("unsupported authentication method {other}")),
        }
    }
    let mut request = vec![5, 1, 0, 3, HOST.len() as u8];
    request.extend_from_slice(HOST.as_bytes());
    request.extend_from_slice(&PORT.to_be_bytes());
    wire.write_all(&request, deadline).await.map_err(send)?;
    let mut reply = [0u8; 4];
    read_exact(wire, &mut reply, deadline).await?;
    if reply[0] != 5 {
        return Err(format!("unexpected protocol version {}", reply[0]));
    }
    if reply[1] != 0 {
        return Err(format!("unknown error {}", reply[1]));
    }
    if reply[2] != 0 {
        return Err("non-zero reserved field".into());
    }
    let bound = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut length = [0u8; 1];
            read_exact(wire, &mut length, deadline).await?;
            usize::from(length[0])
        }
        other => return Err(format!("unknown address type {other}")),
    };
    let mut rest = vec![0u8; bound + 2];
    read_exact(wire, &mut rest, deadline).await
}

/// crypto/tls's sendAlert(alertProtocolVersion) before any version was
/// agreed: an alert record (21) of version 3.1, fatal (2), protocol_version
/// (70).
const SSLV2_ALERT: [u8; 7] = [0x15, 0x03, 0x01, 0x00, 0x02, 0x02, 0x46];

// ---------------------------------------------------------------- trust

/// crypto/x509's certFiles and certDirectories for Linux.
const CERT_FILES: [&str; 6] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];
const CERT_DIRECTORIES: [&str; 2] = ["/etc/ssl/certs", "/etc/pki/tls/certs"];

/// crypto/x509's loadSystemRoots for Unix: the certificates of the first
/// file that can be read, and of every file in the directories.
pub(super) fn pem_roots(files: &[String], directories: &[String]) -> rustls::RootCertStore {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    let mut add = |data: &[u8]| {
        let certs = CertificateDer::pem_slice_iter(data).filter_map(Result::ok);
        roots.add_parsable_certificates(certs);
    };
    for file in files {
        if let Ok(data) = std::fs::read(file) {
            add(&data);
            break;
        }
    }
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        let mut names: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        names.sort();
        for name in names {
            if let Ok(data) = std::fs::read(&name) {
                add(&data);
            }
        }
    }
    roots
}

/// The roots the client trusts. On Linux, where the server runs, they are
/// the system's, found the way Go finds them (SSL_CERT_FILE, SSL_CERT_DIR,
/// else the usual places). Elsewhere Go asks the platform's verifier; this
/// uses webpki-roots there, as the server's other outbound clients do.
pub(super) fn system_roots() -> rustls::RootCertStore {
    if cfg!(target_os = "linux") {
        let env = |name: &str| std::env::var(name).ok();
        linux_roots(env("SSL_CERT_FILE"), env("SSL_CERT_DIR"))
    } else {
        rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned())
    }
}

/// root_unix.go loadSystemRoots for the values of SSL_CERT_FILE and
/// SSL_CERT_DIR: a file that is set replaces the list of usual files, a
/// directory list that is set (":"-separated) replaces the usual
/// directories; an empty value counts as unset.
pub(super) fn linux_roots(file: Option<String>, dirs: Option<String>) -> rustls::RootCertStore {
    let files: Vec<String> = match file.filter(|v| !v.is_empty()) {
        Some(file) => vec![file],
        None => CERT_FILES.iter().map(|f| f.to_string()).collect(),
    };
    let directories: Vec<String> = match dirs.filter(|v| !v.is_empty()) {
        Some(list) => list.split(':').map(str::to_string).collect(),
        None => CERT_DIRECTORIES.iter().map(|d| d.to_string()).collect(),
    };
    pem_roots(&files, &directories)
}

// ---------------------------------------------------------------- dialConn

/// Where connections go.
pub(super) enum Route {
    /// The resolver and the proxy environment, as http.DefaultTransport.
    System,
    /// Tests: every TCP connection goes to `addr`, whatever the name, and
    /// `proxy` stands in for HTTPS_PROXY.
    #[cfg(test)]
    Fixed {
        addr: SocketAddr,
        proxy: Option<String>,
    },
}

/// The proxy environment, read once (net/http's envProxyFunc).
fn environment() -> &'static httpproxy::ProxyFunc {
    static ENV: LazyLock<httpproxy::ProxyFunc> =
        LazyLock::new(|| httpproxy::Config::from_environment().proxy_func());
    &ENV
}

fn tls_config(roots: rustls::RootCertStore, alpn: bool) -> Arc<rustls::ClientConfig> {
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    if alpn {
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    // tls.Config.ClientSessionCache is nil on the default transport: every
    // connection makes a full handshake.
    config.resumption = rustls::client::Resumption::disabled();
    Arc::new(config)
}

/// Transport.dialConn for this client.
pub(super) struct Dialer {
    /// For Klipy: HTTP/1.1 offered.
    klipy: Arc<rustls::ClientConfig>,
    /// For an `https://` proxy: no protocol offered (dialConn's onlyH1).
    proxy: Arc<rustls::ClientConfig>,
    route: Route,
}

fn session(
    config: &Arc<rustls::ClientConfig>,
    host: &str,
) -> Result<rustls::ClientConnection, String> {
    let name =
        rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    rustls::ClientConnection::new(config.clone(), name).map_err(|e| e.to_string())
}

impl Dialer {
    pub(super) fn new(roots: rustls::RootCertStore, route: Route) -> Self {
        Dialer {
            klipy: tls_config(roots.clone(), true),
            proxy: tls_config(roots, false),
            route,
        }
    }

    /// The proxy for `https://api.klipy.com`, if any.
    fn proxy(&self) -> Option<Url> {
        let target = gourl::parse(format!("https://{HOST}/").as_bytes())?;
        match &self.route {
            Route::System => environment().proxy_for(&target).ok()?.cloned(),
            #[cfg(test)]
            Route::Fixed { proxy, .. } => {
                let config = httpproxy::Config {
                    https_proxy: proxy.clone().unwrap_or_default(),
                    ..Default::default()
                };
                config.proxy_func().proxy_for(&target).ok()?.cloned()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn configs(&self) -> (&rustls::ClientConfig, &rustls::ClientConfig) {
        (&self.klipy, &self.proxy)
    }

    #[cfg(test)]
    pub(super) fn is_system(&self) -> bool {
        matches!(self.route, Route::System)
    }

    /// connectMethod.addr: the first hop, `host:port`.
    #[cfg(test)]
    pub(super) fn first_hop(&self) -> String {
        match self.proxy() {
            None => format!("{HOST}:{PORT}"),
            Some(proxy) => {
                let (host, port) = hop(&proxy);
                httpproxy::join_host_port(&host, &port)
            }
        }
    }

    /// Transport.dial: a TCP connection to `host:port` within 30 seconds.
    async fn tcp(&self, host: &str, port: &str) -> Result<Tcp, String> {
        let deadline = Instant::now() + DIAL_TIMEOUT;
        let tcp = match &self.route {
            Route::System => {
                let port: u16 = port
                    .parse()
                    .map_err(|_| format!("dial tcp: address {host}:{port}: invalid port"))?;
                let addrs = lookup(host, port, deadline).await?;
                dial_parallel(&addrs, deadline).await?
            }
            #[cfg(test)]
            Route::Fixed { addr, .. } => connect(*addr, deadline).await?,
        };
        Ok(Tcp(Arc::new(tcp)))
    }

    /// pconn.addTLS: the handshake with Klipy over `under`.
    async fn klipy_tls<U: Wire>(&self, under: U) -> Result<Tls<U>, String> {
        let mut tls = Tls::new(session(&self.klipy, HOST)?, under);
        tls.handshake(Instant::now() + TLS_HANDSHAKE_TIMEOUT)
            .await
            .map_err(handshake_error)?;
        Ok(tls)
    }

    /// Transport.dialConn. It runs under its own limits, not the
    /// request's: Go lets a dial finish after its request has gone, for
    /// the next one.
    pub(super) async fn dial(&self) -> Result<Link, String> {
        let Some(proxy) = self.proxy() else {
            let tcp = self.tcp(HOST, &PORT.to_string()).await?;
            return Ok(Link::Direct(Box::new(self.klipy_tls(tcp).await?)));
        };
        let wrap = |e: String| format!("proxyconnect tcp: {e}");
        let (host, port) = hop(&proxy);
        let mut tcp = self.tcp(&host, &port).await.map_err(wrap)?;
        let user = proxy.user.as_ref().map(|u| {
            (
                u.username.as_slice(),
                u.password.as_deref().unwrap_or_default(),
            )
        });
        let auth = proxy_auth(&proxy);
        match proxy.scheme.as_slice() {
            b"https" => {
                let mut outer = Tls::new(session(&self.proxy, &host).map_err(wrap)?, tcp);
                outer
                    .handshake(Instant::now() + TLS_HANDSHAKE_TIMEOUT)
                    .await
                    .map_err(|s| wrap(handshake_error(s)))?;
                let limit = Instant::now() + PROXY_CONNECT_TIMEOUT;
                connect_tunnel(&mut outer, auth.as_deref(), limit).await?;
                Ok(Link::Nested(Box::new(self.klipy_tls(outer).await?)))
            }
            b"socks5" | b"socks5h" => {
                socks5(&mut tcp, user, never()).await?;
                Ok(Link::Direct(Box::new(self.klipy_tls(tcp).await?)))
            }
            // Any other scheme is spoken to as an http proxy.
            _ => {
                let limit = Instant::now() + PROXY_CONNECT_TIMEOUT;
                connect_tunnel(&mut tcp, auth.as_deref(), limit).await?;
                Ok(Link::Direct(Box::new(self.klipy_tls(tcp).await?)))
            }
        }
    }
}

fn handshake_error(stop: Stop) -> String {
    match stop {
        Stop::Timeout => "net/http: TLS handshake timeout".into(),
        Stop::Eof => "EOF".into(),
        Stop::Failed(e) => e,
    }
}

/// net/http's canonicalAddr for a proxy URL: its host in its IDNA form
/// (idnaASCIIFromURL, transport.go:3215-3229), which is the name dialled and
/// the server name of an https proxy's handshake, and its port or the one
/// its scheme implies ("" for a scheme net/http does not know).
pub(super) fn hop(proxy: &Url) -> (String, String) {
    let host = httpproxy::idna_ascii(&String::from_utf8_lossy(&proxy.hostname()));
    let mut port = String::from_utf8_lossy(&proxy.port()).into_owned();
    if port.is_empty() {
        port = httpproxy::scheme_port(&proxy.scheme).to_string();
    }
    (host, port)
}

#[cfg(test)]
pub(super) mod probe {
    //! What the tests need of the private parts.
    use super::*;

    pub(crate) async fn parallel(addrs: &[SocketAddr], deadline: Instant) -> Result<(), String> {
        dial_parallel(addrs, deadline).await.map(|_| ())
    }

    pub(crate) fn share(left: Duration, remaining: usize) -> Option<Duration> {
        let now = Instant::now();
        partial_deadline(now, now + left, remaining).map(|d| d - now)
    }

    pub(crate) async fn tunnel(reply: &[u8]) -> Result<(), String> {
        let (mut wire, peer) = pair().await;
        let reply = reply.to_vec();
        let serving = tokio::spawn(async move {
            let mut peer = Tcp(Arc::new(peer));
            let mut buf = [0u8; 512];
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                match peer.read(&mut buf, deadline).await {
                    Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                    _ => return,
                }
            }
            let _ = peer.write_all(&reply, deadline).await;
        });
        let out = connect_tunnel(&mut wire, None, Instant::now() + Duration::from_secs(5)).await;
        let _ = serving.await;
        out
    }

    /// A connected pair of sockets on 127.0.0.1.
    pub(crate) async fn pair() -> (Tcp, TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (ours, theirs) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (
            Tcp(Arc::new(ours.expect("connect"))),
            theirs.expect("accept").0,
        )
    }

    /// The SOCKS5 handshake against a peer that answers with `replies`, one
    /// per message read; what the client sent, and how it ended.
    pub(crate) async fn socks(
        user: Option<(&[u8], &[u8])>,
        replies: Vec<Vec<u8>>,
    ) -> (Vec<Vec<u8>>, Result<(), String>) {
        let (mut wire, peer) = pair().await;
        let serving = tokio::spawn(async move {
            let mut peer = Tcp(Arc::new(peer));
            let mut sent = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            for reply in replies {
                let mut buf = [0u8; 600];
                match peer.read(&mut buf, deadline).await {
                    Ok(n) if n > 0 => sent.push(buf[..n].to_vec()),
                    _ => break,
                }
                if peer.write_all(&reply, deadline).await.is_err() {
                    break;
                }
            }
            sent
        });
        let out = socks5(&mut wire, user, Instant::now() + Duration::from_secs(5)).await;
        drop(wire);
        (serving.await.expect("peer"), out)
    }

    pub(crate) fn hop_of(proxy: &str) -> Option<String> {
        let d = Dialer::new(
            rustls::RootCertStore::empty(),
            Route::Fixed {
                addr: SocketAddr::from(([127, 0, 0, 1], 9)),
                proxy: Some(proxy.to_string()),
            },
        );
        d.proxy().map(|_| d.first_hop())
    }
}
