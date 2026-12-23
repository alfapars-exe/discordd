//! http.Transport over HTTP/1.1: the connect method (direct, HTTP or HTTPS
//! proxy, SOCKS5), the dial and its TLS layers, the idle pool, the request
//! bytes and the response framing.

use super::net::os_text;
use super::proxy::{self, canonical_addr};
use super::{Cancel, Cause, Ctx, Header, Request, Response, header_get, idna};
use crate::gojson::go_lossy;
use crate::msgextras::gourl::Url;
use crate::social::go_quote;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// DialContext: the TCP connection for `host` and `port` as the transport
/// names them (the host already IDNA-converted).
pub type DialFn = dyn Fn(&[u8], &[u8], &Ctx) -> Result<TcpStream, Cause> + Send + Sync;

/// Transport.Proxy.
#[derive(Clone)]
pub enum ProxySource {
    /// No proxy function: always direct.
    None,
    /// http.ProxyFromEnvironment.
    Environment,
    /// A fixed configuration (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed(Arc<proxy::Config>),
}

const DEFAULT_USER_AGENT: &str = "Go-http-client/1.1";
/// DefaultMaxIdleConnsPerHost.
const MAX_IDLE_PER_HOST: usize = 2;
/// DefaultTransport's MaxIdleConns and IdleConnTimeout.
const MAX_IDLE: usize = 100;
/// DefaultTransport's IdleConnTimeout.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Transport's read buffer (bufio.NewReaderSize(pconn, 4096)).
const READ_BUFFER: usize = 4096;
/// The limit of a response head (Transport.maxHeaderResponseSize, 10 MiB).
const MAX_HEAD: usize = 10 << 20;

pub struct Transport {
    pub dial: Arc<DialFn>,
    pub proxy: ProxySource,
    /// DisableKeepAlives: `Connection: close` on every request.
    pub disable_keep_alives: bool,
    /// TLSHandshakeTimeout.
    pub tls_handshake_timeout: Option<Duration>,
    /// IdleConnTimeout: how long a kept connection may wait for its next
    /// request (None: no limit, a zero http.Transport's).
    pub idle_timeout: Option<Duration>,
    /// The origin's TLS configuration, and the one for the hop to an HTTPS
    /// proxy (Go clears NextProtos there).
    tls: Arc<rustls::ClientConfig>,
    tls_proxy: Arc<rustls::ClientConfig>,
    idle: Mutex<Idle>,
}

#[derive(Default)]
struct Idle {
    /// Oldest first.
    conns: Vec<Conn>,
    reaper: bool,
}

/// ring, the provider sqlx already links; it has no post-quantum key
/// exchange, which rustls marks deprecated.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// x509.Certificate.Verify's order over webpki's: a certificate that is
/// both untrusted and issued for other names is refused for its names, as
/// Go checks the validity period and the host name before it builds a
/// chain (webpki builds the chain first and reports the unknown issuer).
#[derive(Debug)]
struct GoOrder(Arc<rustls::client::WebPkiServerVerifier>);

impl rustls::client::danger::ServerCertVerifier for GoOrder {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)) => {
                let parsed = rustls::server::ParsedCertificate::try_from(end_entity)?;
                rustls::client::verify_server_name(&parsed, server_name)?;
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::UnknownIssuer,
                ))
            }
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn tls_config(roots: &Arc<rustls::RootCertStore>, alpn: bool) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(ring_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3");
    let mut config =
        match rustls::client::WebPkiServerVerifier::builder_with_provider(roots.clone(), provider)
            .build()
        {
            Ok(v) => builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(GoOrder(v)))
                .with_no_client_auth(),
            // An empty root store: webpki's own verifier refuses everything.
            Err(_) => builder
                .with_root_certificates(roots.clone())
                .with_no_client_auth(),
        };
    // crypto/tls resumes only with a ClientSessionCache, which net/http
    // never sets: every connection is a full handshake.
    config.resumption = rustls::client::Resumption::disabled();
    if alpn {
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    Arc::new(config)
}

impl Transport {
    /// `alpn` offers "http/1.1" to an origin (a transport whose Go
    /// counterpart negotiates protocols); without it no ALPN is sent, as a
    /// Go transport with a custom dialer and TLS configuration does.
    pub fn new(
        dial: Arc<DialFn>,
        proxy: ProxySource,
        roots: Arc<rustls::RootCertStore>,
        alpn: bool,
    ) -> Transport {
        Transport {
            dial,
            proxy,
            disable_keep_alives: false,
            tls_handshake_timeout: None,
            idle_timeout: Some(IDLE_TIMEOUT),
            tls: tls_config(&roots, alpn),
            tls_proxy: tls_config(&roots, false),
            idle: Mutex::new(Idle::default()),
        }
    }
}

/// bufio.Writer.Write for each part in turn, then Flush: the writes that
/// reach the connection through a 4 KiB buffer. A part that does not fit
/// fills the buffer, which is written out; with the buffer empty, a part of
/// the buffer's size or more is written as it is.
fn bufio_writes(parts: &[&[u8]]) -> Vec<Vec<u8>> {
    const SIZE: usize = 4096;
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut buf: Vec<u8> = Vec::with_capacity(SIZE);
    for part in parts {
        let mut p: &[u8] = part;
        while p.len() > SIZE - buf.len() {
            if buf.is_empty() {
                out.push(p.to_vec());
                p = &[];
            } else {
                let n = SIZE - buf.len();
                buf.extend_from_slice(&p[..n]);
                p = &p[n..];
                out.push(std::mem::replace(&mut buf, Vec::with_capacity(SIZE)));
            }
        }
        buf.extend_from_slice(p);
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

/// The writes of a request with a declared length: the head into pc.bw
/// (bufio.Writer), then io.Copy of an io.LimitReader over the body into
/// it. bufio.Writer.ReadFrom fills what is left of its buffer, writes it
/// out when full, and once empty hands the rest to the connection's own
/// io.Copy, whose buffer is 32 KiB (or the body's length, if smaller).
fn known_length_writes(head: &[u8], body: &[u8]) -> Vec<Vec<u8>> {
    const SIZE: usize = 4096;
    let mut out = bufio_writes(&[head]);
    // What bufio_writes left in the buffer is the last piece, if it is
    // not full.
    let mut buf = match out.last() {
        Some(last) if last.len() < SIZE => out.pop().unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut rest = body;
    while !rest.is_empty() {
        if buf.len() == SIZE {
            out.push(std::mem::take(&mut buf));
        }
        if buf.is_empty() {
            let chunk = (32 << 10).min(rest.len());
            out.extend(rest.chunks(chunk).map(<[u8]>::to_vec));
            break;
        }
        let n = (SIZE - buf.len()).min(rest.len());
        buf.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

/// net.Resolver.LookupIPAddr for a name that is not an IP literal (the
/// caller has tried that), as `port`'s socket addresses. The error is the
/// text of Go's net.DNSError.
///
/// - An empty name is refused on every platform before any lookup
///   (net/lookup.go:313-315).
/// - On Unix Go's own resolver refuses a name that is not a domain name
///   (`is_domain_name`) without asking a server, so its error names none:
///   `lookup a..b: no such host` (net/dnsclient_unix.go:657-660). glibc's
///   getaddrinfo is not asked either: it would take `2130706433` or `127.1`
///   as an IPv4 address (inet_aton) where Go finds no such host. An IPv6
///   literal with a zone is an address to Go (netip.ParseAddr,
///   net/lookup.go:316) and stays with getaddrinfo, which parses it.
/// - On Windows Go asks GetAddrInfoW for any name (net/lookup_windows.go:93-
///   118, hostLookupCgo unless netdns=go), as Rust does.
///
/// Not followed: a non-domain name listed in /etc/hosts, which Go's
/// resolver finds before the check, and an nsswitch.conf of `hosts: files`
/// alone, where Go asks no server for any name (dnsclient_unix.go:639-655).
pub(crate) fn lookup_host(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    if host.is_empty() || (cfg!(unix) && refused_before_dns(host)) {
        return Err(format!("lookup {host}: no such host"));
    }
    match resolve(host, port) {
        Ok(addrs) if !addrs.is_empty() => Ok(addrs),
        // An answer without addresses: not found on either system.
        Ok(_) => Err(no_such_host(host)),
        Err(e) if cfg!(unix) && lookup_failed(&e) => Err(server_misbehaving(host)),
        // Not found, or on Windows whatever winError makes of the code
        // (net::dns_error_text).
        Err(e) => {
            let servers = if cfg!(unix) {
                system_nameservers()
            } else {
                Vec::new()
            };
            Err(super::net::dns_error_text(
                host,
                &e.to_string(),
                e.raw_os_error(),
                cfg!(unix),
                servers.first().map(String::as_str),
            ))
        }
    }
}

/// The system's lookup, which blocks. On Windows Go asks once more when the
/// answer is WSATRY_AGAIN, "failed for the moment", unless more than 5 s went
/// by (net/lookup_windows.go:127-133, dnsconfig_windows.go:16-17).
pub(crate) fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let started = Instant::now();
    ask_again(
        cfg!(windows),
        || started.elapsed() > Duration::from_secs(5),
        || Ok((host, port).to_socket_addrs()?.collect()),
    )
}

fn ask_again<T>(
    windows: bool,
    late: impl Fn() -> bool,
    mut ask: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    const WSATRY_AGAIN: i32 = 11002;
    match ask() {
        Err(e) if windows && e.raw_os_error() == Some(WSATRY_AGAIN) && !late() => ask(),
        r => r,
    }
}

/// Whether getaddrinfo says that the lookup failed, not that the name does
/// not exist: EAI_AGAIN (the servers answered SERVFAIL, NOTIMP or REFUSED,
/// or not at all) or EAI_FAIL. std keeps only gai_strerror's text; the
/// server never calls setlocale, so glibc's is the English one. EAI_NONAME
/// (NXDOMAIN) and EAI_NODATA (no address) are "no such host" to Go too.
/// glibc also gives EAI_NONAME for a FORMERR answer, which Go calls
/// "server misbehaving": that one cannot be told from NXDOMAIN here.
fn lookup_failed(e: &io::Error) -> bool {
    let text = e.to_string();
    text.ends_with("Temporary failure in name resolution")
        || text.ends_with("Non-recoverable failure in name resolution")
}

/// Whether Go's Unix resolver refuses `host` without asking a server: not a
/// domain name, and not an IPv6 address with a zone (the only literal that
/// reaches a lookup here; Rust's IpAddr parser does not take zones).
fn refused_before_dns(host: &str) -> bool {
    if let Some((ip, zone)) = host.split_once('%')
        && !zone.is_empty()
        && ip.parse::<std::net::Ipv6Addr>().is_ok()
    {
        return false;
    }
    !is_domain_name(host.as_bytes())
}

/// Go's isDomainName (net/dnsclient.go:89-146), byte for byte: RFC 1035
/// labels of letters, digits, '_' and '-' (no '-' after a dot or before
/// one), no empty label, labels of 63 bytes at most, 253 bytes in all (254
/// with a final dot), and not all digits. "." is the root and valid. Any
/// byte outside ASCII refuses the name.
fn is_domain_name(s: &[u8]) -> bool {
    if s == b"." {
        return true;
    }
    let l = s.len();
    if l == 0 || l > 254 || (l == 254 && s[l - 1] != b'.') {
        return false;
    }
    let mut last = b'.';
    let mut non_numeric = false;
    let mut partlen = 0usize;
    for &c in s {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                non_numeric = true;
                partlen += 1;
            }
            b'0'..=b'9' => partlen += 1,
            b'-' => {
                if last == b'.' {
                    return false;
                }
                partlen += 1;
                non_numeric = true;
            }
            b'.' => {
                if last == b'.' || last == b'-' || partlen > 63 || partlen == 0 {
                    return false;
                }
                partlen = 0;
            }
            _ => return false,
        }
        last = c;
    }
    if last == b'-' || partlen > 63 {
        return false;
    }
    non_numeric
}

/// The text of Go's net.DNSError for a name the resolver says does not
/// exist: `lookup HOST: no such host`. On Linux Go's own resolver also
/// names the server that said so (DNSError.Error, net.go): the first
/// nameserver of /etc/resolv.conf, as host:53. Without a usable one it is
/// defaultNS's first, 127.0.0.1:53 (dnsconfig_unix.go dnsReadConfig,
/// dnsconfig.go defaultNS). With
/// `options rotate` Go moves through the servers from query to query; that
/// is not followed. Go uses its own resolver there with or without cgo for
/// the usual `hosts: files dns` and resolv.conf (net/conf.go
/// hostLookupOrder); the image's cgo build prints the same text
/// (parity-notes/w13-linux-run.md).
///
/// Only for a name Go sends to a server: `lookup_host` answers the others.
fn no_such_host(host: &str) -> String {
    if cfg!(unix)
        && let Some(server) = system_nameservers().first()
    {
        return format!("lookup {host} on {server}: no such host");
    }
    format!("lookup {host}: no such host")
}

/// The text of Go's net.DNSError when every server answered with a code
/// that is neither success nor NXDOMAIN (checkHeader, dnsclient_unix.go:
/// 222-252). tryOneName (:297-352) goes on to the next server after such an
/// answer and keeps the last error, so the server named is the last one,
/// where an NXDOMAIN ends the lookup at the server that sent it.
///
/// A resolver that does not answer at all ends here too: getaddrinfo gives
/// the same EAI_AGAIN for it, while Go prints the socket's error.
fn server_misbehaving(host: &str) -> String {
    let servers = system_nameservers();
    let server = servers.last().map_or("", String::as_str);
    format!("lookup {host} on {server}: server misbehaving")
}

/// The servers Go's resolver asks, in order: those of /etc/resolv.conf, or
/// defaultNS without a usable one (dnsconfig_unix.go:138-140,
/// dnsconfig.go). Never empty.
fn system_nameservers() -> Vec<String> {
    let servers = nameservers(&std::fs::read("/etc/resolv.conf").unwrap_or_default());
    if servers.is_empty() {
        return vec!["127.0.0.1:53".to_string(), "[::1]:53".to_string()];
    }
    servers
}

/// dnsReadConfig's servers: the first three `nameserver` lines whose address
/// netip.ParseAddr takes, joined with port 53 (JoinHostPort brackets an
/// IPv6 address). Lines starting with ';' or '#' are comments; fields are
/// split on space, tab, CR and LF (getFields).
fn nameservers(text: &[u8]) -> Vec<String> {
    let mut servers = Vec::new();
    for line in text.split(|b| *b == b'\n') {
        if matches!(line.first(), Some(b';' | b'#')) {
            continue;
        }
        let mut fields = line
            .split(|b| matches!(b, b' ' | b'\r' | b'\t'))
            .filter(|f| !f.is_empty());
        if fields.next() != Some(b"nameserver".as_slice()) {
            continue;
        }
        let Some(addr) = fields.next().and_then(|f| std::str::from_utf8(f).ok()) else {
            continue;
        };
        // netip.ParseAddr: an IPv6 address may carry a non-empty zone, an
        // IPv4 address may not.
        let valid = match addr.split_once('%') {
            Some((ip, zone)) => !zone.is_empty() && ip.parse::<std::net::Ipv6Addr>().is_ok(),
            None => addr.parse::<IpAddr>().is_ok(),
        };
        if valid && servers.len() < 3 {
            servers.push(if addr.contains(':') {
                format!("[{addr}]:53")
            } else {
                format!("{addr}:53")
            });
        }
    }
    servers
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// On Windows a connect to a closed port is retried by the TCP stack for
/// about two seconds. Go's dialer turns the retries off for a loopback
/// address (net/fd_windows.go:131-165, SIO_TCP_INITIAL_RTO), so that a
/// refused local port fails at once; so does this. Nothing elsewhere, and
/// a failure is ignored: as in Go it only costs the time.
#[cfg(windows)]
pub fn fail_fast_on_loopback(s: &impl std::os::windows::io::AsRawSocket, addr: &SocketAddr) {
    let loopback = match addr.ip() {
        IpAddr::V4(ip) => ip.octets()[0] == 127,
        IpAddr::V6(ip) => ip.is_loopback(),
    };
    if !loopback {
        return;
    }
    #[repr(C)]
    struct TcpInitialRtoParameters {
        rtt: u16,
        max_syn_retransmissions: u8,
    }
    const SIO_TCP_INITIAL_RTO: u32 = 0x9800_0011;
    const UNSPECIFIED_RTT: u16 = 0xFFFF;
    const NO_SYN_RETRANSMISSIONS: u8 = 0xFE;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAIoctl(
            s: usize,
            code: u32,
            input: *const TcpInitialRtoParameters,
            input_len: u32,
            output: *mut std::ffi::c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
            completion: *mut std::ffi::c_void,
        ) -> i32;
    }
    let params = TcpInitialRtoParameters {
        rtt: UNSPECIFIED_RTT,
        max_syn_retransmissions: NO_SYN_RETRANSMISSIONS,
    };
    let mut returned = 0u32;
    // SAFETY: the socket is open for the borrow of `s`; the input has the
    // layout of TCP_INITIAL_RTO_PARAMETERS and outlives the call, which is
    // synchronous (no OVERLAPPED).
    unsafe {
        WSAIoctl(
            s.as_raw_socket() as usize,
            SIO_TCP_INITIAL_RTO,
            &params,
            std::mem::size_of::<TcpInitialRtoParameters>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

/// net.Dialer{Timeout, KeepAlive}: the name resolved under the dial's
/// deadline, the addresses dialled as dialParallel does (Happy Eyeballs
/// between the families, each family in turn with partial deadlines, the
/// first error kept); the connection gets TCP keep-alive probes after
/// `keep_alive` idle, fifteen seconds apart (Go's default interval).
pub fn default_dial(timeout: Duration, keep_alive: Duration) -> Arc<DialFn> {
    Arc::new(move |host: &[u8], port: &[u8], ctx: &Ctx| {
        let host = String::from_utf8_lossy(host).into_owned();
        let port_text = String::from_utf8_lossy(port).into_owned();
        let Ok(port) = port_text.parse::<u16>() else {
            return Err(Cause::new(format!(
                "dial tcp: lookup tcp/{port_text}: unknown port"
            )));
        };
        // Dialer.deadline: its Timeout, or the context's earlier deadline.
        let mut end = Instant::now() + timeout;
        if let Some(d) = ctx.deadline {
            end = end.min(d);
        }
        let dial_ctx = Ctx {
            deadline: Some(end),
            cancel: ctx.cancel.clone(),
        };
        let ips = super::net::lookup_ip(&host, &dial_ctx).map_err(|c| Cause {
            text: format!("dial tcp: {}", c.text),
            ..c
        })?;
        let addrs: Vec<SocketAddr> = ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        let s = super::net::dial_parallel(&addrs, end, &dial_ctx)?;
        let probes = socket2::TcpKeepalive::new()
            .with_time(keep_alive)
            .with_interval(Duration::from_secs(15));
        let _ = socket2::SockRef::from(&s).set_tcp_keepalive(&probes);
        Ok(s)
    })
}

/// What a connection's reads and writes obey: the request's deadline, its
/// cancellation, and the liveness probe's non-blocking mode.
#[derive(Default)]
struct Ctl {
    deadline: Mutex<Option<Instant>>,
    cancel: Mutex<Option<Cancel>>,
    probing: AtomicBool,
}

impl Ctl {
    fn set_deadline(&self, deadline: Option<Instant>) {
        *self.deadline.lock().unwrap_or_else(|e| e.into_inner()) = deadline;
    }

    fn left(&self) -> io::Result<Option<Duration>> {
        let deadline = *self.deadline.lock().unwrap_or_else(|e| e.into_inner());
        match deadline {
            None => Ok(None),
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"));
                }
                Ok(Some(left))
            }
        }
    }

    fn canceled(&self) -> bool {
        self.cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(Cancel::is_canceled)
    }
}

struct Timed {
    sock: TcpStream,
    ctl: Arc<Ctl>,
}

/// How long one wait for incoming bytes lasts while a cancel can come: the
/// shutdown a cancel sends does not end a blocked receive on Windows (it
/// does only once the peer answers it), so the wait is cut into slices and
/// the cancel is looked at between them. Writes keep one timeout, the
/// deadline: a send that timed out part way is not tried again.
const CANCEL_POLL: Duration = Duration::from_millis(50);

impl Timed {
    /// One read under the deadline and the cancel.
    fn wait<T>(
        &mut self,
        set: fn(&TcpStream, Option<Duration>) -> io::Result<()>,
        mut op: impl FnMut(&mut TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        let polled = self
            .ctl
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        loop {
            if self.ctl.canceled() {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "canceled"));
            }
            let left = self.ctl.left()?;
            let slice = if polled {
                Some(left.map_or(CANCEL_POLL, |l| l.min(CANCEL_POLL)))
            } else {
                left
            };
            set(&self.sock, slice)?;
            match op(&mut self.sock) {
                Err(e) if is_timeout(&e) => {
                    if slice == left {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"));
                    }
                }
                r => return r,
            }
        }
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ctl.probing.load(Ordering::SeqCst) {
            return self.sock.read(buf);
        }
        self.wait(TcpStream::set_read_timeout, |s| s.read(buf))
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sock.set_write_timeout(self.ctl.left()?)?;
        match self.sock.write(buf) {
            Err(e) if is_timeout(&e) => Err(io::Error::new(io::ErrorKind::TimedOut, "deadline")),
            r => r,
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sock.flush()
    }
}

/// A connection's byte stream: TCP, TLS over it, or TLS inside the TLS
/// tunnel of an HTTPS proxy.
enum Stream {
    Plain(Timed),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, Stream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => match s.read(buf) {
                // A peer that closes without close_notify: the end of input.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// bufio.Reader over the connection.
struct Br {
    stream: Stream,
    buf: Vec<u8>,
    pos: usize,
}

impl Br {
    fn new(stream: Stream) -> Br {
        Br {
            stream,
            buf: Vec::new(),
            pos: 0,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// One read from the connection into the empty buffer.
    fn fill(&mut self) -> io::Result<usize> {
        if self.pos < self.buf.len() {
            return Ok(self.buf.len() - self.pos);
        }
        self.buf.resize(READ_BUFFER, 0);
        self.pos = 0;
        let n = match self.stream.read(&mut self.buf) {
            Ok(n) => n,
            Err(e) => {
                self.buf.clear();
                return Err(e);
            }
        };
        self.buf.truncate(n);
        Ok(n)
    }

    /// bufio.Reader.Read: buffered bytes first, else one read.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos == self.buf.len() {
            if out.len() >= READ_BUFFER {
                return self.stream.read(out);
            }
            if self.fill()? == 0 {
                return Ok(0);
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    /// A line without its end ("\r\n" or "\n"). Ok(None) at a clean end of
    /// input before any byte; UnexpectedEof inside a line.
    fn read_line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        loop {
            if self.pos == self.buf.len() && self.fill()? == 0 {
                if line.is_empty() {
                    return Ok(None);
                }
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let rest = &self.buf[self.pos..];
            match rest.iter().position(|&c| c == b'\n') {
                Some(i) => {
                    line.extend(&rest[..i]);
                    self.pos += i + 1;
                    if line.ends_with(b"\r") {
                        line.pop();
                    }
                    return Ok(Some(line));
                }
                None => {
                    line.extend(rest);
                    self.pos = self.buf.len();
                }
            }
            if line.len() > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "header line too long",
                ));
            }
        }
    }
}

struct Conn {
    br: Br,
    sock: TcpStream,
    ctl: Arc<Ctl>,
    key: String,
    /// A plain-http request through an HTTP proxy: absolute request target
    /// and Proxy-Authorization on every request.
    is_proxy: bool,
    proxy_auth: Option<String>,
    reused: bool,
    idle_at: Instant,
    registration: Option<(Cancel, u64)>,
    /// The local and remote address as the dial left them (netFD's laddr
    /// and raddr): on Linux a socket the peer reset no longer has a peer
    /// name (getpeername gives ENOTCONN), but Go prints the one it kept.
    addrs: Option<(SocketAddr, SocketAddr)>,
}

impl Conn {
    fn attach(&mut self, ctx: &Ctx) {
        self.ctl.set_deadline(ctx.deadline);
        *self.ctl.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.cancel.clone());
        if let Some(id) = ctx.cancel.register(&self.sock) {
            self.registration = Some((ctx.cancel.clone(), id));
        }
    }

    fn detach(&mut self) {
        self.ctl.set_deadline(None);
        *self.ctl.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some((cancel, id)) = self.registration.take() {
            cancel.release(id);
        }
    }

    /// The idle read loop's verdict: a connection the peer closed, or one
    /// that sent bytes nobody asked for, is not used again.
    fn alive(&mut self) -> bool {
        if !self.br.buffered().is_empty() {
            return false;
        }
        if self.sock.set_nonblocking(true).is_err() {
            return false;
        }
        self.ctl.probing.store(true, Ordering::SeqCst);
        let mut byte = [0u8; 1];
        let alive = matches!(self.br.stream.read(&mut byte), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        self.ctl.probing.store(false, Ordering::SeqCst);
        self.sock.set_nonblocking(false).is_ok() && alive
    }

    /// The error of a failed read or write as Go's transport reports it.
    fn cause(&self, op: &str, e: &io::Error) -> Cause {
        if self.ctl.canceled() {
            return Cause::canceled();
        }
        if e.kind() == io::ErrorKind::TimedOut {
            return Cause::deadline();
        }
        if e.kind() == io::ErrorKind::UnexpectedEof {
            return Cause::new("unexpected EOF");
        }
        let Some((local, peer)) = self.addrs else {
            return Cause::new(format!("{op}: {}", os_text(e)));
        };
        let call = match (cfg!(windows), op) {
            (true, "read") => "wsarecv",
            (true, _) => "wsasend",
            (false, _) => op,
        };
        Cause::new(format!("{op} tcp {local}->{peer}: {call}: {}", os_text(e)))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.detach();
    }
}

/// connectMethod.
struct ConnectMethod {
    proxy: Option<Url>,
    target_scheme: Vec<u8>,
    target_addr: Vec<u8>,
}

impl ConnectMethod {
    /// connectMethod.key: plain-http requests through one HTTP(S) proxy
    /// share its connections.
    fn key(&self) -> String {
        let mut target = self.target_addr.clone();
        let mut proxy = Vec::new();
        if let Some(p) = &self.proxy {
            proxy = p.string();
            if (p.scheme == b"http" || p.scheme == b"https") && self.target_scheme == b"http" {
                target.clear();
            }
        }
        format!(
            "{}|{}|{}",
            String::from_utf8_lossy(&proxy),
            String::from_utf8_lossy(&self.target_scheme),
            String::from_utf8_lossy(&target)
        )
    }

    fn scheme(&self) -> &[u8] {
        match &self.proxy {
            Some(p) => &p.scheme,
            None => &self.target_scheme,
        }
    }

    fn addr(&self) -> Vec<u8> {
        match &self.proxy {
            Some(p) => canonical_addr(p),
            None => self.target_addr.clone(),
        }
    }

    /// The host of the target address: its TLS server name.
    fn tls_host(&self) -> Vec<u8> {
        idna::split_host_port(&self.target_addr)
            .map(|(h, _)| h)
            .unwrap_or_default()
    }

    /// proxyAuth.
    fn proxy_auth(&self) -> Option<String> {
        use base64::Engine;
        let user = self.proxy.as_ref()?.user.as_ref()?;
        let mut pair = user.username.clone();
        pair.push(b':');
        pair.extend(user.password.clone().unwrap_or_default());
        Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        ))
    }
}

/// httpguts.ValidHostHeader's byte table.
fn valid_host_header(h: &[u8]) -> bool {
    h.iter().all(|&c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'!' | b'$'
                    | b'%'
                    | b'&'
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'-'
                    | b'.'
                    | b':'
                    | b';'
                    | b'='
                    | b'['
                    | b'\''
                    | b']'
                    | b'_'
                    | b'~'
            )
    })
}

/// removeZone: "[fe80::1%en0]:8080" to "[fe80::1]:8080".
fn remove_zone(host: &[u8]) -> Vec<u8> {
    if !host.starts_with(b"[") {
        return host.to_vec();
    }
    let Some(i) = host.iter().rposition(|&c| c == b']') else {
        return host.to_vec();
    };
    let Some(j) = host[..i].iter().rposition(|&c| c == b'%') else {
        return host.to_vec();
    };
    let mut out = host[..j].to_vec();
    out.extend(&host[i..]);
    out
}

/// textproto.TrimString after headerNewlineToSpace.
fn header_value(v: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = v
        .iter()
        .map(|&c| if c == b'\n' || c == b'\r' { b' ' } else { c })
        .collect();
    while out.last().is_some_and(|c| *c == b' ' || *c == b'\t') {
        out.pop();
    }
    let start = out
        .iter()
        .position(|c| *c != b' ' && *c != b'\t')
        .unwrap_or(out.len());
    out.drain(..start);
    out
}

/// CanonicalMIMEHeaderKey for a valid token; anything else is kept.
fn canonical_key(k: &[u8]) -> String {
    let token = |c: u8| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c);
    if k.is_empty() || !k.iter().all(|&c| token(c)) {
        return String::from_utf8_lossy(k).into_owned();
    }
    let mut out = String::with_capacity(k.len());
    let mut upper = true;
    for &c in k {
        out.push(if upper {
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        } as char);
        upper = c == b'-';
    }
    out
}

/// Request.write: the head of the request, and whether gzip was asked for.
fn request_head(req: &Request, conn: &Conn, close: bool) -> Result<(Vec<u8>, bool), Cause> {
    let Ok(mut host) = idna::punycode_host_port(&req.url.host) else {
        return Err(Cause::new(format!(
            "idna: invalid label {}",
            go_quote(&go_lossy(&req.url.hostname()))
        )));
    };
    if !valid_host_header(&host) {
        if conn.is_proxy {
            return Err(Cause::new("http: invalid Host header"));
        }
        host.clear();
    }
    let host = remove_zone(&host);
    let mut ruri = req.url.request_uri();
    if conn.is_proxy && !req.url.scheme.is_empty() && req.url.opaque.is_empty() {
        let mut abs = req.url.scheme.clone();
        abs.extend(b"://");
        abs.extend(&host);
        abs.extend(ruri);
        ruri = abs;
    }
    if ruri.iter().any(|&c| c < b' ' || c == 0x7f) {
        return Err(Cause::new(
            "net/http: can't write control character in Request.URL",
        ));
    }
    let mut out = Vec::with_capacity(512);
    out.extend(req.method.as_bytes());
    out.push(b' ');
    out.extend(ruri);
    out.extend(b" HTTP/1.1\r\nHost: ");
    out.extend(&host);
    out.extend(b"\r\n");
    let ua = match header_get(&req.header, "User-Agent") {
        Some(v) => header_value(v),
        None => DEFAULT_USER_AGENT.as_bytes().to_vec(),
    };
    if !ua.is_empty() {
        out.extend(b"User-Agent: ");
        out.extend(ua);
        out.extend(b"\r\n");
    }
    // The transfer writer's header.
    match &req.body {
        Some(body) if req.known_length && !body.is_empty() => {
            out.extend(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        Some(_) if !req.known_length => out.extend(b"Transfer-Encoding: chunked\r\n"),
        _ if matches!(req.method, "POST" | "PUT" | "PATCH") => {
            out.extend(b"Content-Length: 0\r\n");
        }
        _ => {}
    }
    let mut fields: Vec<(String, Vec<u8>)> = req
        .header
        .iter()
        .map(|(k, v)| (canonical_key(k.as_bytes()), header_value(v)))
        .filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "Host" | "User-Agent" | "Content-Length" | "Transfer-Encoding" | "Trailer"
            )
        })
        .collect();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    // The transport's extra headers, sorted the same way.
    let gzip = header_get(&req.header, "Accept-Encoding").is_none_or(<[u8]>::is_empty)
        && header_get(&req.header, "Range").is_none_or(<[u8]>::is_empty)
        && req.method != "HEAD";
    let mut extra: Vec<(String, Vec<u8>)> = Vec::new();
    if gzip {
        extra.push(("Accept-Encoding".into(), b"gzip".to_vec()));
    }
    if close {
        extra.push(("Connection".into(), b"close".to_vec()));
    }
    if conn.is_proxy
        && let Some(pa) = &conn.proxy_auth
    {
        extra.push(("Proxy-Authorization".into(), pa.as_bytes().to_vec()));
    }
    for (k, v) in fields.iter().chain(extra.iter()) {
        out.extend(k.as_bytes());
        out.extend(b": ");
        out.extend(v);
        out.extend(b"\r\n");
    }
    out.extend(b"\r\n");
    Ok((out, gzip))
}

/// What ReadResponse made of the status line and the header block.
struct Head {
    status: u16,
    status_text: String,
    minor: u8,
    header: Header,
}

fn bad_data(text: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

/// http.ReadResponse's status line and textproto.ReadMIMEHeader. Ok(None)
/// when the peer closed before the first byte.
fn read_head(br: &mut Br) -> io::Result<Option<Head>> {
    let Some(line) = br.read_line(MAX_HEAD)? else {
        return Ok(None);
    };
    let text = go_lossy(&line);
    let Some((proto, status)) = text.split_once(' ') else {
        return Err(bad_data(format!(
            "malformed HTTP response {}",
            go_quote(&text)
        )));
    };
    let status_text = status.trim_start_matches(' ').to_string();
    let code = status_text.split(' ').next().unwrap_or("");
    let status = match code.parse::<u16>() {
        Ok(n) if code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => {
            return Err(bad_data(format!(
                "malformed HTTP status code {}",
                go_quote(code)
            )));
        }
    };
    let minor = match proto {
        "HTTP/1.1" => 1,
        "HTTP/1.0" => 0,
        _ => {
            return Err(bad_data(format!(
                "malformed HTTP version {}",
                go_quote(proto)
            )));
        }
    };
    let mut header: Header = Vec::new();
    let mut size = line.len();
    loop {
        let Some(l) = br.read_line(MAX_HEAD)? else {
            return Err(io::ErrorKind::UnexpectedEof.into());
        };
        if l.is_empty() {
            break;
        }
        size += l.len();
        if size > MAX_HEAD {
            return Err(bad_data(format!(
                "net/http: server response headers exceeded {MAX_HEAD} bytes; aborted"
            )));
        }
        if matches!(l[0], b' ' | b'\t') {
            // A continuation line joins the previous value with one space.
            if let Some((_, v)) = header.last_mut() {
                v.push(b' ');
                v.extend(header_value(&l));
                continue;
            }
            return Err(bad_data(format!(
                "malformed MIME header initial line: {}",
                go_lossy(&l)
            )));
        }
        let colon = l.iter().position(|&c| c == b':');
        let key = colon.map(|i| &l[..i]).unwrap_or(&[]);
        if key.is_empty() || key.iter().any(|&c| c == b' ' || c == b'\t') {
            return Err(bad_data(format!(
                "malformed MIME header line: {}",
                go_lossy(&l)
            )));
        }
        header.push((
            canonical_key(key),
            header_value(&l[colon.unwrap_or(0) + 1..]),
        ));
    }
    Ok(Some(Head {
        status,
        status_text,
        minor,
        header,
    }))
}

/// How the response body ends (transfer.go's readTransfer).
enum Framing {
    None,
    Length(u64),
    Chunked {
        left: u64,
        /// The CRLF after a chunk's data is still to be read.
        check_end: bool,
    },
    Close,
}

/// The body as the connection delivers it. Reaching its end hands the
/// connection back to the idle pool; dropping it earlier closes it.
struct RawBody {
    conn: Option<Conn>,
    framing: Framing,
    keep: bool,
    /// A body closed early is read to its end, within limits, so that its
    /// connection can serve again (resp.ContentLength is small enough).
    drain: bool,
    transport: Arc<Transport>,
}

/// maxPostCloseReadBytes and maxPostCloseReadTime.
const DRAIN_BYTES: usize = 256 << 10;
const DRAIN_TIME: Duration = Duration::from_millis(50);

impl Drop for RawBody {
    /// Close before the end of the body (errClosedEarly): up to 256 KiB and
    /// 50 ms are spent looking for the end; a body that does not end within
    /// them costs its connection.
    fn drop(&mut self) {
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        if !self.keep || !self.drain || conn.ctl.canceled() {
            return;
        }
        conn.ctl.set_deadline(Some(Instant::now() + DRAIN_TIME));
        let mut sink = [0u8; 8192];
        let mut left = DRAIN_BYTES + 1;
        while left > 0 && self.conn.is_some() {
            let want = left.min(sink.len());
            match self.read(&mut sink[..want]) {
                Ok(0) | Err(_) => break,
                Ok(n) => left -= n,
            }
        }
        // Reaching the end handed the connection back; anything else
        // leaves it here to be closed.
    }
}

impl RawBody {
    /// The end of the body was seen.
    fn finish(&mut self) {
        if let Some(mut conn) = self.conn.take()
            && self.keep
        {
            conn.detach();
            self.transport.put_idle(conn);
        }
    }

    fn fail(&mut self, kind: io::ErrorKind, text: &str) -> io::Error {
        self.conn = None;
        io::Error::new(kind, text.to_string())
    }

    /// internal.chunkedReader.Read and the trailer read that follows the
    /// last chunk.
    fn read_chunked(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0usize;
        loop {
            let Some(conn) = self.conn.as_mut() else {
                return Ok(n);
            };
            let br = &mut conn.br;
            let Framing::Chunked { left, check_end } = &mut self.framing else {
                return Ok(n);
            };
            if *check_end {
                if n > 0 && br.buffered().len() < 2 {
                    return Ok(n);
                }
                let mut crlf = [0u8; 2];
                let mut got = 0;
                while got < 2 {
                    match br.read(&mut crlf[got..]) {
                        Ok(0) => {
                            return Err(self.fail(io::ErrorKind::UnexpectedEof, "unexpected EOF"));
                        }
                        Ok(k) => got += k,
                        Err(e) => {
                            self.conn = None;
                            return Err(e);
                        }
                    }
                }
                if &crlf != b"\r\n" {
                    return Err(self.fail(io::ErrorKind::InvalidData, "malformed chunked encoding"));
                }
                *check_end = false;
            }
            if *left == 0 {
                if n > 0 && !br.buffered().contains(&b'\n') {
                    return Ok(n);
                }
                // beginChunk.
                let mut line = match br.read_line(READ_BUFFER) {
                    Ok(Some(l)) => l,
                    Ok(None) => {
                        return Err(self.fail(io::ErrorKind::UnexpectedEof, "unexpected EOF"));
                    }
                    Err(e) => {
                        self.conn = None;
                        return Err(e);
                    }
                };
                while line.last().is_some_and(|c| *c == b' ' || *c == b'\t') {
                    line.pop();
                }
                let size = line.split(|&c| c == b';').next().unwrap_or(&[]);
                let parsed = std::str::from_utf8(size)
                    .ok()
                    .filter(|s| !s.is_empty() && s.len() <= 16)
                    .and_then(|s| u64::from_str_radix(s, 16).ok());
                let Some(size) = parsed else {
                    return Err(
                        self.fail(io::ErrorKind::InvalidData, "invalid byte in chunk length")
                    );
                };
                if size == 0 {
                    // The trailer: lines up to the empty one.
                    loop {
                        match br.read_line(MAX_HEAD) {
                            Ok(Some(l)) if l.is_empty() => break,
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                return Err(
                                    self.fail(io::ErrorKind::UnexpectedEof, "unexpected EOF")
                                );
                            }
                            Err(e) => {
                                self.conn = None;
                                return Err(e);
                            }
                        }
                    }
                    self.finish();
                    return Ok(n);
                }
                *left = size;
                continue;
            }
            if n == out.len() {
                return Ok(n);
            }
            let want = (out.len() - n).min(usize::try_from(*left).unwrap_or(usize::MAX));
            match br.read(&mut out[n..n + want]) {
                Ok(0) => return Err(self.fail(io::ErrorKind::UnexpectedEof, "unexpected EOF")),
                Ok(k) => {
                    n += k;
                    *left -= k as u64;
                    if *left == 0 {
                        *check_end = true;
                    }
                }
                Err(e) => {
                    self.conn = None;
                    return Err(e);
                }
            }
        }
    }
}

impl Read for RawBody {
    /// A failed read as Go's body returns it: the request's cancellation
    /// (`context canceled`, also for a connection that ended because it was
    /// shut down), the `read tcp local->peer: …` of the socket, `unexpected
    /// EOF` for a body cut short; a deadline is left to `Body`.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Some(conn) = self.conn.as_ref() else {
            return self.read_inner(out);
        };
        let ctl = conn.ctl.clone();
        let addrs = (conn.sock.local_addr().ok(), conn.sock.peer_addr().ok());
        let canceled = || io::Error::other("context canceled");
        match self.read_inner(out) {
            Ok(0) if !out.is_empty() && ctl.canceled() => Err(canceled()),
            Ok(n) => Ok(n),
            Err(_) if ctl.canceled() => Err(canceled()),
            Err(e) => Err(match e.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::InvalidData => e,
                io::ErrorKind::UnexpectedEof => {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF")
                }
                kind => {
                    let text = match addrs {
                        (Some(local), Some(peer)) => {
                            let call = if cfg!(windows) { "wsarecv" } else { "read" };
                            format!("read tcp {local}->{peer}: {call}: {}", os_text(&e))
                        }
                        _ => format!("read: {}", os_text(&e)),
                    };
                    io::Error::new(kind, text)
                }
            }),
        }
    }
}

impl RawBody {
    fn read_inner(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if matches!(self.framing, Framing::Chunked { .. }) {
            return self.read_chunked(out);
        }
        let Some(conn) = self.conn.as_mut() else {
            return Ok(0);
        };
        let br = &mut conn.br;
        match &mut self.framing {
            Framing::None | Framing::Chunked { .. } => {
                self.finish();
                Ok(0)
            }
            Framing::Close => match br.read(out) {
                Ok(0) => {
                    self.conn = None;
                    Ok(0)
                }
                Ok(n) => Ok(n),
                Err(e) => {
                    self.conn = None;
                    Err(e)
                }
            },
            Framing::Length(left) => {
                if *left == 0 {
                    self.finish();
                    return Ok(0);
                }
                let want = out.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                match br.read(&mut out[..want]) {
                    Ok(0) => Err(self.fail(io::ErrorKind::UnexpectedEof, "unexpected EOF")),
                    Ok(n) => {
                        *left -= n as u64;
                        // The read that takes the last byte also reports the
                        // end, so the connection is free at once.
                        if *left == 0 {
                            self.finish();
                        }
                        Ok(n)
                    }
                    Err(e) => {
                        self.conn = None;
                        Err(e)
                    }
                }
            }
        }
    }
}

type Gunzip = flate2::read::MultiGzDecoder<io::Chain<io::Cursor<[u8; 1]>, RawBody>>;

enum Inner {
    Raw(RawBody),
    /// `Content-Encoding: gzip` on a response whose request the transport
    /// added `Accept-Encoding: gzip` to; the reader starts at the first read.
    GzipPending(RawBody),
    Gzip(Box<Gunzip>),
    Done,
}

/// resp.Body.
pub struct Body {
    inner: Inner,
    pub(super) client_deadline: Option<Instant>,
}

impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if matches!(self.inner, Inner::GzipPending(_)) {
            let Inner::GzipPending(mut raw) = std::mem::replace(&mut self.inner, Inner::Done)
            else {
                return Ok(0);
            };
            // gzip.NewReader on an empty body is io.EOF.
            let mut first = [0u8; 1];
            if raw.read(&mut first)? == 0 {
                return Ok(0);
            }
            self.inner = Inner::Gzip(Box::new(flate2::read::MultiGzDecoder::new(
                io::Cursor::new(first).chain(raw),
            )));
        }
        let r = match &mut self.inner {
            Inner::Raw(raw) => raw.read(out),
            Inner::Gzip(gz) => gz.read(out),
            Inner::GzipPending(_) | Inner::Done => Ok(0),
        };
        match r {
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                // cancelTimerBody's text when the client's own timer fired.
                let text = if self.client_deadline.is_some_and(|d| Instant::now() >= d) {
                    "context deadline exceeded (Client.Timeout or context cancellation while reading body)"
                } else {
                    "context deadline exceeded"
                };
                Err(io::Error::new(io::ErrorKind::TimedOut, text))
            }
            r => r,
        }
    }
}

impl Transport {
    fn proxy_for(&self, url: &Url) -> Result<Option<Url>, Cause> {
        let config = match &self.proxy {
            ProxySource::None => return Ok(None),
            ProxySource::Environment => proxy::Config::from_environment(),
            ProxySource::Fixed(c) => c.as_ref(),
        };
        config
            .proxy_for(url)
            .map(|p| p.cloned())
            .map_err(Cause::new)
    }

    fn put_idle(self: &Arc<Self>, mut conn: Conn) {
        if self.disable_keep_alives {
            return;
        }
        conn.idle_at = Instant::now();
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.conns.iter().filter(|c| c.key == conn.key).count() >= MAX_IDLE_PER_HOST {
            return;
        }
        if idle.conns.len() >= MAX_IDLE {
            idle.conns.remove(0);
        }
        idle.conns.push(conn);
        if !idle.reaper {
            idle.reaper = true;
            let weak: Weak<Transport> = Arc::downgrade(self);
            std::thread::spawn(move || reap(weak));
        }
    }

    /// The most recently used idle connection for the key that is still
    /// alive.
    fn take_idle(&self, key: &str) -> Option<Conn> {
        loop {
            let mut conn = {
                let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
                let i = idle.conns.iter().rposition(|c| c.key == key)?;
                idle.conns.remove(i)
            };
            if self
                .idle_timeout
                .is_some_and(|d| conn.idle_at.elapsed() >= d)
                || !conn.alive()
            {
                continue;
            }
            conn.reused = true;
            return Some(conn);
        }
    }

    /// Transport.roundTrip.
    pub(super) fn round_trip(
        self: &Arc<Self>,
        req: &Request,
        ctx: &Ctx,
    ) -> Result<Response, Cause> {
        let scheme = req.url.scheme.as_slice();
        if scheme != b"http" && scheme != b"https" {
            return Err(Cause::new(format!(
                "unsupported protocol scheme {}",
                go_quote(&go_lossy(scheme))
            )));
        }
        if req.url.host.is_empty() {
            return Err(Cause::new("http: no Host in request URL"));
        }
        loop {
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            let cm = ConnectMethod {
                target_scheme: req.url.scheme.clone(),
                target_addr: canonical_addr(&req.url),
                proxy: self.proxy_for(&req.url)?,
            };
            let key = cm.key();
            let idle = if self.disable_keep_alives {
                None
            } else {
                self.take_idle(&key)
            };
            let mut conn = match idle {
                Some(c) => c,
                // getConn (transport.go:1634-1655): when the request's
                // context is done, its error is the answer, bare (no
                // proxyconnect prefix), whatever the dial itself says; the
                // dial's own text only while the context is live.
                None => self.dial_conn(&cm, key, ctx).map_err(|e| match ctx.err() {
                    Some(done) => Cause {
                        at_ctx_end: true,
                        ..done
                    },
                    None => e,
                })?,
            };
            conn.attach(ctx);
            let reused = conn.reused;
            match self.exchange(conn, req) {
                Ok(resp) => return Ok(resp),
                Err((cause, nothing_read)) => {
                    // shouldRetryRequest: only on a connection that served a
                    // request before, for a request that can be sent again,
                    // and only when the failure came before any answer.
                    let replayable = (req.body.is_none() || req.known_length)
                        && (matches!(req.method, "GET" | "HEAD" | "OPTIONS" | "TRACE")
                            || header_get(&req.header, "Idempotency-Key").is_some()
                            || header_get(&req.header, "X-Idempotency-Key").is_some());
                    if reused && nothing_read && replayable && !cause.timeout && !cause.canceled {
                        continue;
                    }
                    return Err(cause);
                }
            }
        }
    }

    /// persistConn.roundTrip: one request and its response head. The flag
    /// of an error says that no byte of an answer was read.
    fn exchange(
        self: &Arc<Self>,
        mut conn: Conn,
        req: &Request,
    ) -> Result<Response, (Cause, bool)> {
        let (head, gzip) =
            request_head(req, &conn, self.disable_keep_alives).map_err(|c| (c, false))?;
        // The request goes through pc.bw, a 4 KiB bufio.Writer: the head,
        // then one chunk for the whole body and the last chunk.
        let size_line;
        let mut parts: Vec<&[u8]> = vec![&head];
        let writes = match &req.body {
            Some(body) if req.known_length => known_length_writes(&head, body),
            Some(body) => {
                if !body.is_empty() {
                    size_line = format!("{:x}\r\n", body.len());
                    parts.extend([size_line.as_bytes(), body.as_slice(), b"\r\n"]);
                }
                parts.push(b"0\r\n\r\n");
                bufio_writes(&parts)
            }
            None => bufio_writes(&parts),
        };
        let mut wrote = Ok(());
        let mut wrote_any = false;
        for piece in writes {
            wrote = conn.br.stream.write_all(&piece);
            if wrote.is_err() {
                break;
            }
            wrote_any = true;
        }
        if wrote.is_ok() {
            wrote = conn.br.stream.flush();
        }
        let write_err = wrote.err().map(|e| {
            let cause = conn.cause("write", &e);
            if wrote_any && !cause.timeout && !cause.canceled {
                // mapRoundTripError on a connection that took part of it.
                Cause::new(format!(
                    "net/http: HTTP/1.x transport connection broken: {}",
                    cause.text
                ))
            } else {
                cause
            }
        });
        if let Some(e) = &write_err
            && (e.timeout || e.canceled)
        {
            return Err((e.clone(), false));
        }
        // A server may answer and close before the request is fully
        // written, so the answer is read even after a failed write.
        let mut informational = 0;
        let head = loop {
            // readLoop's Peek(1): the connection failing before an answer
            // starts is reported as it is, and is what a retry may follow.
            let peeked = if conn.br.buffered().is_empty() {
                conn.br.fill()
            } else {
                Ok(1)
            };
            match peeked {
                Ok(0) => {
                    if conn.ctl.canceled() {
                        return Err((Cause::canceled(), true));
                    }
                    if let Some(e) = write_err {
                        return Err((e, true));
                    }
                    // transportReadFromServerError, unwrapped: the read's
                    // io.EOF, on a new connection and on a kept one.
                    return Err((Cause::new("EOF"), true));
                }
                Err(e) => {
                    let cause = conn.cause("read", &e);
                    return Err((write_err.unwrap_or(cause), true));
                }
                Ok(_) => {}
            }
            match read_head(&mut conn.br) {
                Ok(Some(h)) if (100..200).contains(&h.status) && h.status != 101 => {
                    informational += 1;
                    if informational > 5 {
                        return Err((
                            Cause::new("net/http: too many 1xx informational responses"),
                            false,
                        ));
                    }
                }
                Ok(Some(h)) => break h,
                // A failure inside the answer breaks the connection.
                other => {
                    let cause = match other {
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                            Cause::new(e.to_string())
                        }
                        Err(e) => conn.cause("read", &e),
                        _ => Cause::new("unexpected EOF"),
                    };
                    if cause.timeout || cause.canceled {
                        return Err((cause, false));
                    }
                    return Err((
                        Cause::new(format!(
                            "net/http: HTTP/1.x transport connection broken: {}",
                            cause.text
                        )),
                        false,
                    ));
                }
            }
        };
        // readTransfer: the framing, and whether the connection survives.
        let h = &head.header;
        let has = |name: &str, token: &str| {
            h.iter().filter(|(k, _)| k == name).any(|(_, v)| {
                v.split(|&c| c == b',')
                    .any(|t| header_value(t).eq_ignore_ascii_case(token.as_bytes()))
            })
        };
        let te = header_get(h, "Transfer-Encoding").filter(|_| head.minor >= 1);
        if let Some(te) = te
            && !te.eq_ignore_ascii_case(b"chunked")
        {
            return Err((
                Cause::new(format!(
                    "net/http: HTTP/1.x transport connection broken: unsupported transfer encoding: {}",
                    go_quote(&go_lossy(te))
                )),
                false,
            ));
        }
        let no_body = req.method == "HEAD" || head.status == 204 || head.status == 304;
        let mut content_length: i64 = -1;
        let framing = if no_body {
            content_length = 0;
            Framing::None
        } else if te.is_some() {
            Framing::Chunked {
                left: 0,
                check_end: false,
            }
        } else if let Some(cl) = header_get(h, "Content-Length") {
            let text = String::from_utf8_lossy(cl).into_owned();
            let parsed = (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .then(|| text.parse::<u64>().ok())
                .flatten()
                .filter(|n| *n <= i64::MAX as u64);
            let Some(n) = parsed else {
                return Err((
                    Cause::new(format!(
                        "net/http: HTTP/1.x transport connection broken: bad Content-Length {}",
                        go_quote(&text)
                    )),
                    false,
                ));
            };
            content_length = n as i64;
            if n == 0 {
                Framing::None
            } else {
                Framing::Length(n)
            }
        } else {
            Framing::Close
        };
        let close = has("Connection", "close")
            || (head.minor == 0 && !has("Connection", "keep-alive"))
            || matches!(framing, Framing::Close);
        let mut header = head.header;
        let gunzip = gzip
            && !matches!(framing, Framing::None)
            && header_get(&header, "Content-Encoding")
                .is_some_and(|v| v.eq_ignore_ascii_case(b"gzip"));
        if gunzip {
            header.retain(|(k, _)| k != "Content-Encoding" && k != "Content-Length");
            content_length = -1;
        }
        let mut raw = RawBody {
            conn: Some(conn),
            framing,
            keep: !close && !self.disable_keep_alives,
            drain: content_length <= DRAIN_BYTES as i64,
            transport: self.clone(),
        };
        if matches!(raw.framing, Framing::None) {
            // No body: the connection is free as soon as the head is read.
            raw.finish();
        }
        Ok(Response {
            status: head.status,
            status_text: head.status_text,
            header,
            body: Body {
                inner: if gunzip {
                    Inner::GzipPending(raw)
                } else {
                    Inner::Raw(raw)
                },
                client_deadline: None,
            },
            url: req.url.clone(),
            content_length,
        })
    }

    /// One TLS layer over `stream`, handshake included. `origin` is the
    /// target's own TLS; the hop to an HTTPS proxy offers no ALPN.
    fn add_tls(
        &self,
        stream: Stream,
        ctl: &Arc<Ctl>,
        name: &[u8],
        origin: bool,
        ctx: &Ctx,
    ) -> Result<Stream, Cause> {
        let name = String::from_utf8_lossy(name).into_owned();
        let server = rustls::pki_types::ServerName::try_from(name.clone())
            .map_err(|_| Cause::new(format!("tls: invalid server name {}", go_quote(&name))))?;
        let config = if origin { &self.tls } else { &self.tls_proxy };
        let conn = rustls::ClientConnection::new(config.clone(), server)
            .map_err(|e| Cause::new(format!("tls: {e}")))?;
        let mut tls = rustls::StreamOwned::new(conn, stream);
        let handshake_end = self.tls_handshake_timeout.map(|t| Instant::now() + t);
        let end = match (ctx.deadline, handshake_end) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        ctl.set_deadline(end);
        let mut result = Ok(());
        while tls.conn.is_handshaking() {
            if let Err(e) = tls.conn.complete_io(&mut tls.sock) {
                result = Err(e);
                break;
            }
        }
        ctl.set_deadline(ctx.deadline);
        match result {
            Ok(()) => Ok(Stream::Tls(Box::new(tls))),
            Err(_) if ctx.cancel.is_canceled() => Err(Cause::canceled()),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                if ctx.deadline.is_some_and(|d| Instant::now() >= d) {
                    Err(Cause::deadline())
                } else {
                    Err(Cause::timeout("net/http: TLS handshake timeout"))
                }
            }
            Err(e) => Err(Cause::new(tls_error_text(&e))),
        }
    }

    /// Transport.dialConn.
    fn dial_conn(&self, cm: &ConnectMethod, key: String, ctx: &Ctx) -> Result<Conn, Cause> {
        let wrap = |c: Cause| {
            if cm.proxy.is_some() {
                c.wrap("proxyconnect tcp: ")
            } else {
                c
            }
        };
        let addr = cm.addr();
        let Some((host, port)) = idna::split_host_port(&addr) else {
            return Err(wrap(Cause::new(format!(
                "dial tcp: address {}: missing port in address",
                String::from_utf8_lossy(&addr)
            ))));
        };
        let sock = (self.dial)(&host, &port, ctx).map_err(wrap)?;
        let _ = sock.set_nodelay(true);
        let addrs = sock.local_addr().ok().zip(sock.peer_addr().ok());
        let ctl = Arc::new(Ctl::default());
        ctl.set_deadline(ctx.deadline);
        *ctl.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.cancel.clone());
        let clone = sock
            .try_clone()
            .map_err(|e| Cause::new(format!("dial tcp: {}", os_text(&e))))?;
        // The steps below are cancellable through the socket too.
        let dialing = ctx.cancel.register(&sock);
        let built = self.build_stream(cm, clone, &ctl, &host, ctx);
        if let Some(id) = dialing {
            ctx.cancel.release(id);
        }
        let (stream, is_proxy) = built?;
        Ok(Conn {
            br: Br::new(stream),
            sock,
            ctl,
            key,
            is_proxy,
            proxy_auth: cm.proxy_auth(),
            reused: false,
            idle_at: Instant::now(),
            registration: None,
            addrs,
        })
    }

    /// The layers over the dialled socket: TLS to the first hop, the proxy
    /// handshake, TLS to the origin inside a tunnel.
    fn build_stream(
        &self,
        cm: &ConnectMethod,
        sock: TcpStream,
        ctl: &Arc<Ctl>,
        first_host: &[u8],
        ctx: &Ctx,
    ) -> Result<(Stream, bool), Cause> {
        let wrap = |c: Cause| {
            if cm.proxy.is_some() {
                c.wrap("proxyconnect tcp: ")
            } else {
                c
            }
        };
        let peer = sock.peer_addr().ok();
        let mut stream = Stream::Plain(Timed {
            sock,
            ctl: ctl.clone(),
        });
        if cm.scheme() == b"https" {
            stream = self
                .add_tls(stream, ctl, first_host, cm.proxy.is_none(), ctx)
                .map_err(wrap)?;
        }
        let Some(proxy) = &cm.proxy else {
            return Ok((stream, false));
        };
        let io_cause = |op: &str, e: &io::Error| {
            if ctx.cancel.is_canceled() {
                Cause::canceled()
            } else if e.kind() == io::ErrorKind::TimedOut {
                Cause::deadline()
            } else if e.kind() == io::ErrorKind::UnexpectedEof {
                Cause::new("unexpected EOF")
            } else {
                Cause::new(format!("{op}: {}", os_text(e)))
            }
        };
        if proxy.scheme == b"socks5" || proxy.scheme == b"socks5h" {
            let via = peer.map(|p| p.to_string()).unwrap_or_default();
            socks5(&mut stream, proxy, &cm.target_addr).map_err(|e| match e {
                SocksErr::Io(e) => io_cause("read", &e),
                SocksErr::Text(t) => Cause::new(format!(
                    "socks connect tcp {via}->{}: {t}",
                    String::from_utf8_lossy(&cm.target_addr)
                )),
            })?;
            if cm.target_scheme == b"https" {
                stream = self.add_tls(stream, ctl, &cm.tls_host(), true, ctx)?;
            }
            return Ok((stream, false));
        }
        if cm.target_scheme == b"http" {
            return Ok((stream, true));
        }
        // CONNECT, bounded to a minute as Go bounds it.
        let mut connect = b"CONNECT ".to_vec();
        connect.extend(&cm.target_addr);
        connect.extend(b" HTTP/1.1\r\nHost: ");
        connect.extend(&cm.target_addr);
        connect.extend(format!("\r\nUser-Agent: {DEFAULT_USER_AGENT}\r\n").as_bytes());
        if let Some(pa) = cm.proxy_auth() {
            connect.extend(format!("Proxy-Authorization: {pa}\r\n").as_bytes());
        }
        connect.extend(b"\r\n");
        let minute = Instant::now() + Duration::from_secs(60);
        ctl.set_deadline(Some(ctx.deadline.map_or(minute, |d| d.min(minute))));
        let mut br = Br::new(stream);
        let answer = br
            .stream
            .write_all(&connect)
            .and_then(|()| br.stream.flush())
            .map_err(|e| io_cause("write", &e))
            .and_then(|()| match read_head(&mut br) {
                Ok(Some(h)) => Ok(h),
                Ok(None) => Err(Cause::new("EOF")),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(Cause::new(e.to_string())),
                Err(e) => Err(io_cause("read", &e)),
            });
        ctl.set_deadline(ctx.deadline);
        let head = answer?;
        if head.status != 200 {
            // The status text alone is the error ("Forbidden").
            return match head.status_text.split_once(' ') {
                Some((_, text)) => Err(Cause::new(text)),
                None => Err(Cause::new("unknown status code")),
            };
        }
        let stream = self.add_tls(br.stream, ctl, &cm.tls_host(), true, ctx)?;
        Ok((stream, false))
    }
}

/// crypto/tls's text for a failed handshake: a certificate the verifier
/// refused is `tls: failed to verify certificate: ` and x509's own words
/// (unknown authority, validity period, names), an alert from the peer is
/// `remote error: tls: ` and Go's name for it; anything else keeps the TLS
/// library's words.
fn tls_error_text(e: &io::Error) -> String {
    let inner = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>());
    match inner {
        Some(rustls::Error::InvalidCertificate(c)) => match x509_text(c) {
            Some(t) => format!("tls: failed to verify certificate: {t}"),
            None => format!("tls: {}", rustls::Error::InvalidCertificate(c.clone())),
        },
        Some(rustls::Error::AlertReceived(a)) => match alert_text(*a) {
            Some(t) => format!("remote error: tls: {t}"),
            None => format!("remote error: tls: alert({})", u8::from(*a)),
        },
        Some(other) => format!("tls: {other}"),
        None if e.kind() == io::ErrorKind::UnexpectedEof => "EOF".into(),
        None => os_text(e),
    }
}

/// time.Time.Format(time.RFC3339) of a Unix time: in the local zone for
/// the verifier's current time, in UTC for a certificate's bound.
fn rfc3339(secs: u64, local: bool) -> String {
    let nanos = i128::from(secs) * 1_000_000_000;
    if local {
        crate::localtime::rfc3339_nano(nanos)
    } else {
        crate::gotime::rfc3339_nanos(nanos)
    }
}

/// x509's error text for a certificate rustls refused, where Go has one.
fn x509_text(c: &rustls::CertificateError) -> Option<String> {
    use rustls::CertificateError as E;
    Some(match c {
        E::UnknownIssuer => "x509: certificate signed by unknown authority".into(),
        E::ExpiredContext { time, not_after } => format!(
            "x509: certificate has expired or is not yet valid: current time {} is after {}",
            rfc3339(time.as_secs(), true),
            rfc3339(not_after.as_secs(), false)
        ),
        E::NotValidYetContext { time, not_before } => format!(
            "x509: certificate has expired or is not yet valid: current time {} is before {}",
            rfc3339(time.as_secs(), true),
            rfc3339(not_before.as_secs(), false)
        ),
        E::NotValidForNameContext {
            expected,
            presented,
        } => hostname_error(&expected.to_str(), presented),
        _ => return None,
    })
}

/// x509.HostnameError.Error() from the names the certificate presented
/// (webpki lists them as `DnsName("…")` and `IpAddress(…)`).
fn hostname_error(host: &str, presented: &[String]) -> String {
    let (mut dns, mut ips): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for p in presented {
        if let Some(n) = p
            .strip_prefix("DnsName(\"")
            .and_then(|r| r.strip_suffix("\")"))
        {
            dns.push(n.to_string());
        } else if let Some(n) = p
            .strip_prefix("IpAddress(")
            .and_then(|r| r.strip_suffix(')'))
        {
            ips.push(
                n.parse::<IpAddr>()
                    .map_or_else(|_| n.to_string(), |ip| ip.to_string()),
            );
        }
    }
    let valid = if host.parse::<IpAddr>().is_ok() {
        if ips.is_empty() {
            return format!(
                "x509: cannot validate certificate for {host} because it doesn't contain any IP SANs"
            );
        }
        ips.join(", ")
    } else {
        dns.join(", ")
    };
    if valid.is_empty() {
        return format!("x509: certificate is not valid for any names, but wanted to match {host}");
    }
    format!("x509: certificate is valid for {valid}, not {host}")
}

/// crypto/tls's alertText.
fn alert_text(a: rustls::AlertDescription) -> Option<&'static str> {
    use rustls::AlertDescription as A;
    Some(match a {
        A::CloseNotify => "close notify",
        A::UnexpectedMessage => "unexpected message",
        A::BadRecordMac => "bad record MAC",
        A::DecryptionFailed => "decryption failed",
        A::RecordOverflow => "record overflow",
        A::DecompressionFailure => "decompression failure",
        A::HandshakeFailure => "handshake failure",
        A::BadCertificate => "bad certificate",
        A::UnsupportedCertificate => "unsupported certificate",
        A::CertificateRevoked => "revoked certificate",
        A::CertificateExpired => "expired certificate",
        A::CertificateUnknown => "unknown certificate",
        A::IllegalParameter => "illegal parameter",
        A::UnknownCA => "unknown certificate authority",
        A::AccessDenied => "access denied",
        A::DecodeError => "error decoding message",
        A::DecryptError => "error decrypting message",
        A::ExportRestriction => "export restriction",
        A::ProtocolVersion => "protocol version not supported",
        A::InsufficientSecurity => "insufficient security level",
        A::InternalError => "internal error",
        A::InappropriateFallback => "inappropriate fallback",
        A::UserCanceled => "user canceled",
        A::NoRenegotiation => "no renegotiation",
        A::MissingExtension => "missing extension",
        A::UnsupportedExtension => "unsupported extension",
        A::CertificateUnobtainable => "certificate unobtainable",
        A::UnrecognisedName => "unrecognized name",
        A::BadCertificateStatusResponse => "bad certificate status response",
        A::BadCertificateHashValue => "bad certificate hash value",
        A::UnknownPSKIdentity => "unknown PSK identity",
        A::CertificateRequired => "certificate required",
        A::NoApplicationProtocol => "no application protocol",
        A::EncryptedClientHelloRequired => "encrypted client hello required",
        _ => return None,
    })
}

enum SocksErr {
    Io(io::Error),
    Text(String),
}

impl From<io::Error> for SocksErr {
    fn from(e: io::Error) -> SocksErr {
        SocksErr::Io(e)
    }
}

/// net/http's bundled SOCKS5 client (socks_bundle.go): the method
/// negotiation, username/password when the proxy URL has user info, and a
/// CONNECT to the target by IP address or by name.
fn socks5(stream: &mut Stream, proxy: &Url, target: &[u8]) -> Result<(), SocksErr> {
    let text = |t: &str| SocksErr::Text(t.to_string());
    let (host, port) =
        idna::split_host_port(target).ok_or_else(|| text("missing port in address"))?;
    let port: u16 = String::from_utf8_lossy(&port)
        .parse()
        .map_err(|_| text("port number out of range"))?;
    let mut hello = vec![5u8];
    match &proxy.user {
        Some(_) => hello.extend([2, 0, 2]),
        None => hello.extend([1, 0]),
    }
    stream.write_all(&hello)?;
    stream.flush()?;
    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply)?;
    if reply[0] != 5 {
        return Err(text(&format!("unexpected protocol version {}", reply[0])));
    }
    match reply[1] {
        0 => {}
        2 if proxy.user.is_some() => {
            let user = proxy
                .user
                .as_ref()
                .map(|u| u.username.clone())
                .unwrap_or_default();
            let pass = proxy
                .user
                .as_ref()
                .and_then(|u| u.password.clone())
                .unwrap_or_default();
            if user.is_empty() || user.len() > 255 || pass.len() > 255 {
                return Err(text("invalid username/password"));
            }
            let mut auth = vec![1u8, user.len() as u8];
            auth.extend(&user);
            auth.push(pass.len() as u8);
            auth.extend(&pass);
            stream.write_all(&auth)?;
            stream.flush()?;
            let mut ok = [0u8; 2];
            stream.read_exact(&mut ok)?;
            if ok[0] != 1 {
                return Err(text("invalid username/password version"));
            }
            if ok[1] != 0 {
                return Err(text("username/password authentication failed"));
            }
        }
        0xff => return Err(text("no acceptable authentication methods")),
        m => return Err(text(&format!("unsupported authentication method {m}"))),
    }
    let mut request = vec![5u8, 1, 0];
    match String::from_utf8_lossy(&host).parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            request.push(1);
            request.extend(v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            request.push(4);
            request.extend(v6.octets());
        }
        Err(_) => {
            if host.len() > 255 {
                return Err(text("FQDN too long"));
            }
            request.push(3);
            request.push(host.len() as u8);
            request.extend(&host);
        }
    }
    request.extend(port.to_be_bytes());
    stream.write_all(&request)?;
    stream.flush()?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    if head[0] != 5 {
        return Err(text(&format!("unexpected protocol version {}", head[0])));
    }
    if head[1] != 0 {
        let reason = match head[1] {
            1 => "general SOCKS server failure",
            2 => "connection not allowed by ruleset",
            3 => "network unreachable",
            4 => "host unreachable",
            5 => "connection refused",
            6 => "TTL expired",
            7 => "command not supported",
            8 => "address type not supported",
            _ => "",
        };
        if reason.is_empty() {
            return Err(text(&format!("unknown error unknown code: {}", head[1])));
        }
        return Err(text(&format!("unknown error {reason}")));
    }
    if head[2] != 0 {
        return Err(text("non-zero reserved field"));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            usize::from(len[0])
        }
        a => return Err(text(&format!("unknown address type {a}"))),
    };
    let mut rest = vec![0u8; skip + 2];
    stream.read_exact(&mut rest)?;
    Ok(())
}

/// The idle read loops and the idle timer in one thread: every 200 ms it
/// drops the idle connections the peer closed or that sat for ninety
/// seconds, and ends when none is left.
fn reap(transport: Weak<Transport>) {
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let Some(t) = transport.upgrade() else {
            return;
        };
        let mut idle = t.idle.lock().unwrap_or_else(|e| e.into_inner());
        let limit = t.idle_timeout;
        idle.conns
            .retain_mut(|c| limit.is_none_or(|d| c.idle_at.elapsed() < d) && c.alive());
        if idle.conns.is_empty() {
            idle.reaper = false;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TLS server on 127.0.0.1 for `cert`: each connection's handshake
    /// kind is recorded and every request gets an empty 200 that closes.
    fn tls_server(
        cert: rustls::pki_types::CertificateDer<'static>,
        key: rustls::pki_types::PrivateKeyDer<'static>,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        let server = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(ring_provider()))
                .with_safe_default_protocol_versions()
                .expect("versions")
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .expect("server config"),
        );
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = seen.clone();
        std::thread::spawn(move || {
            for tcp in l.incoming().flatten() {
                let (server, record) = (server.clone(), record.clone());
                std::thread::spawn(move || {
                    let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
                    let conn = rustls::ServerConnection::new(server).expect("conn");
                    let mut tls = rustls::StreamOwned::new(conn, tcp);
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match tls.read(&mut byte) {
                            Ok(1) => head.push(byte[0]),
                            _ => {
                                record.lock().unwrap().push("failed".into());
                                return;
                            }
                        }
                    }
                    record
                        .lock()
                        .unwrap()
                        .push(format!("{:?}", tls.conn.handshake_kind()));
                    let _ = tls.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                });
            }
        });
        (port, seen)
    }

    fn tls_client(roots: rustls::RootCertStore) -> crate::gohttp::Client {
        let dial: Arc<DialFn> = Arc::new(|_: &[u8], port: &[u8], _: &Ctx| {
            let port: u16 = String::from_utf8_lossy(port).parse().expect("port");
            TcpStream::connect(("127.0.0.1", port)).map_err(|e| Cause::new(e.to_string()))
        });
        crate::gohttp::Client {
            transport: Arc::new(Transport::new(
                dial,
                ProxySource::None,
                Arc::new(roots),
                true,
            )),
            timeout: Some(Duration::from_secs(10)),
            check_redirect: None,
            wrapped_transport: false,
        }
    }

    fn get(client: &crate::gohttp::Client, url: &str) -> Result<u16, String> {
        let url = crate::msgextras::gourl::parse(url.as_bytes()).expect("url");
        client
            .do_(crate::gohttp::Request::get(url, &[]), &Ctx::default())
            .map(|r| r.status)
            .map_err(|e| e.cause.text)
    }

    #[test]
    fn a_lookup_that_failed_for_the_moment_is_asked_once_more_on_windows() {
        let run = |windows: bool, late: bool, answers: &[Result<u8, i32>]| {
            let mut asked = 0;
            let r = ask_again(
                windows,
                || late,
                || {
                    asked += 1;
                    answers[asked - 1].map_err(io::Error::from_raw_os_error)
                },
            );
            (r.map_err(|e| e.raw_os_error()), asked)
        };
        assert_eq!(run(true, false, &[Err(11002), Ok(7)]), (Ok(7), 2));
        assert_eq!(
            run(true, false, &[Err(11002), Err(11002)]),
            (Err(Some(11002)), 2)
        );
        assert_eq!(run(true, false, &[Err(11001)]), (Err(Some(11001)), 1));
        assert_eq!(run(true, true, &[Err(11002)]), (Err(Some(11002)), 1));
        assert_eq!(run(false, false, &[Err(11002)]), (Err(Some(11002)), 1));
        assert_eq!(run(true, false, &[Ok(1)]), (Ok(1), 1));
    }

    /// net/http's TLS config has no ClientSessionCache: a second
    /// connection to the same server is a full handshake again, where
    /// rustls left to itself resumes the first one's session.
    #[test]
    fn tls_sessions_are_not_resumed() {
        let (cert, key) =
            crate::gohttp::testwire::identity(&["localhost"], "200101000000Z", "491231235959Z");
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).expect("root");
        let (port, seen) = tls_server(cert, key);
        let client = tls_client(roots);
        let url = format!("https://localhost:{port}/");
        for _ in 0..3 {
            assert_eq!(get(&client, &url), Ok(200));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*seen.lock().unwrap(), vec!["Some(Full)"; 3]);
    }

    /// crypto/x509's words for the certificates rustls refuses, in Go's
    /// order: the validity period, then the names, then the issuer.
    #[test]
    fn certificate_errors_read_as_go() {
        let prefix = "tls: failed to verify certificate: x509: ";
        // Trusted, but for other names.
        let (cert, key) = crate::gohttp::testwire::identity(
            &["a.test", "b.test"],
            "200101000000Z",
            "491231235959Z",
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).expect("root");
        let (port, _) = tls_server(cert, key);
        assert_eq!(
            get(&tls_client(roots), &format!("https://localhost:{port}/")),
            Err(format!(
                "{prefix}certificate is valid for a.test, b.test, not localhost"
            ))
        );
        // Untrusted and for other names: the names come first.
        let (cert, key) =
            crate::gohttp::testwire::identity(&["a.test"], "200101000000Z", "491231235959Z");
        let (port, _) = tls_server(cert, key);
        // Roots that do not include the server's certificate.
        let other =
            crate::gohttp::testwire::identity(&["other.test"], "200101000000Z", "491231235959Z").0;
        let empty = || {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(other.clone()).expect("root");
            roots
        };
        assert_eq!(
            get(&tls_client(empty()), &format!("https://localhost:{port}/")),
            Err(format!(
                "{prefix}certificate is valid for a.test, not localhost"
            ))
        );
        assert_eq!(
            get(&tls_client(empty()), &format!("https://127.0.0.1:{port}/")),
            Err(format!(
                "{prefix}cannot validate certificate for 127.0.0.1 because it doesn't contain any IP SANs"
            ))
        );
        // Untrusted, right name.
        let (cert, key) =
            crate::gohttp::testwire::identity(&["localhost"], "200101000000Z", "491231235959Z");
        let (port, _) = tls_server(cert, key);
        assert_eq!(
            get(&tls_client(empty()), &format!("https://localhost:{port}/")),
            Err(format!("{prefix}certificate signed by unknown authority"))
        );
        // Expired, whatever else is wrong with it.
        let (cert, key) =
            crate::gohttp::testwire::identity(&["a.test"], "000101000000Z", "011231235959Z");
        let (port, _) = tls_server(cert, key);
        let err = get(&tls_client(empty()), &format!("https://localhost:{port}/")).unwrap_err();
        let expired = format!("{prefix}certificate has expired or is not yet valid: current time ");
        let when = err
            .strip_prefix(&expired)
            .and_then(|r| r.strip_suffix(" is after 2001-12-31T23:59:59Z"))
            .unwrap_or_else(|| panic!("{err}"));
        // time.Now() in the local zone, as RFC 3339 prints it: whole seconds.
        assert!(!when.contains('.'), "{when}");
        let at = crate::gotime::parse_rfc3339(when).expect("rfc3339");
        assert!(
            (crate::gotime::now_nanos() - at).abs() < 60_000_000_000,
            "{when}"
        );
        let local = crate::localtime::rfc3339_nano(at);
        assert_eq!(local, when);
    }

    #[test]
    fn alert_names_are_go_names() {
        assert_eq!(
            alert_text(rustls::AlertDescription::HandshakeFailure),
            Some("handshake failure")
        );
        assert_eq!(
            alert_text(rustls::AlertDescription::UnrecognisedName),
            Some("unrecognized name")
        );
        assert_eq!(
            alert_text(rustls::AlertDescription::UnknownCA),
            Some("unknown certificate authority")
        );
        let e = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::AlertReceived(rustls::AlertDescription::ProtocolVersion),
        );
        assert_eq!(
            tls_error_text(&e),
            "remote error: tls: protocol version not supported"
        );
    }

    /// A body of declared length: in the buffer with the head while it
    /// fits, then 4 KiB, then the connection's own 32 KiB copies.
    #[test]
    fn known_length_write_pattern() {
        let lens = |h: usize, b: usize| -> Vec<usize> {
            known_length_writes(&vec![b'h'; h], &vec![b'b'; b])
                .iter()
                .map(Vec::len)
                .collect()
        };
        assert_eq!(lens(300, 0), vec![300]);
        assert_eq!(lens(300, 100), vec![400]);
        assert_eq!(lens(300, 3796), vec![4096]);
        assert_eq!(lens(300, 3797), vec![4096, 1]);
        assert_eq!(lens(300, 3796 + 70_000), vec![4096, 32768, 32768, 4464]);
        assert_eq!(lens(5000, 10), vec![5000, 10]);
    }

    /// bufio.Writer's writes for a request of each size class.
    #[test]
    fn bufio_write_pattern() {
        let lens =
            |parts: &[&[u8]]| -> Vec<usize> { bufio_writes(parts).iter().map(Vec::len).collect() };
        let head = [b'h'; 300];
        // Everything fits: one write at the flush.
        assert_eq!(
            lens(&[&head, b"9c\r\n", &[b'x'; 156], b"\r\n", b"0\r\n\r\n"]),
            [467]
        );
        // The body overflows the buffer: a full buffer, then the rest.
        assert_eq!(
            lens(&[&head, b"1388\r\n", &[b'x'; 5000], b"\r\n", b"0\r\n\r\n"]),
            [4096, 1217]
        );
        // What is left of the body is a buffer or more: written directly.
        assert_eq!(
            lens(&[&head, b"4e20\r\n", &[b'x'; 20000], b"\r\n", b"0\r\n\r\n"]),
            [4096, 16210, 7]
        );
        // A part of exactly the free space is buffered, not written.
        assert_eq!(lens(&[&[b'a'; 4096], b"b"]), [4096, 1]);
        assert_eq!(lens(&[&[b'a'; 4097]]), [4097]);
        assert_eq!(lens(&[]), Vec::<usize>::new());
    }

    /// isDomainName as Go 1.27.5 answers it (net.isDomainName through
    /// go:linkname; parity-notes/w13-linux-run.md says how the table was
    /// made). The long names are labels of 50 'b's joined by dots, cut to
    /// the length.
    #[test]
    fn is_domain_name_matches_go() {
        let long = |n: usize| {
            let mut s = String::new();
            while s.len() < n {
                if !s.is_empty() {
                    s.push('.');
                }
                let r = (n - s.len()).min(50);
                s.push_str(&"b".repeat(r));
            }
            s
        };
        let (n253, n254, n255) = (long(253), long(254), long(255));
        let l63 = "a".repeat(63);
        let l64 = "a".repeat(64);
        let owned: Vec<(String, bool)> = vec![
            (format!("{l63}.example"), true),
            (format!("{l64}.example"), false),
            (l63.clone(), true),
            (l64.clone(), false),
            (n253.clone(), true),
            (format!("{n253}."), true),
            (n254.clone(), false),
            (format!("{}.", &n254[..253]), true),
            (n255, false),
        ];
        let fixed: &[(&str, bool)] = &[
            (".", true),
            ("", false),
            ("a..b", false),
            ("foo-.example", false),
            ("-x.example", false),
            ("x-.y", false),
            ("x.-y", false),
            ("çiçek.example", false),
            ("1234567", false),
            ("127.1", false),
            ("2130706433", false),
            ("0x7f.1", true),
            ("x_y.example", true),
            ("_srv.example", true),
            ("nosuch.hichat.test", true),
            ("nosuch.hichat.test.", true),
            ("a.b..", false),
            ("..", false),
            (".a", false),
            ("a.", true),
            ("A-B.Example", true),
            ("1.2.3.4.5", false),
            ("123.example", true),
            ("example.123", true),
            ("a b.example", false),
            ("a%b", false),
            ("foo.onion", true),
            ("x:y", false),
            ("a\0b", false),
            ("a/b", false),
            ("xn--iek-nla.example", true),
            ("localhost", true),
            ("-", false),
            ("a-", false),
            ("0", false),
            ("0.", false),
        ];
        let all = fixed
            .iter()
            .map(|(n, w)| ((*n).to_string(), *w))
            .chain(owned);
        for (name, want) in all {
            assert_eq!(is_domain_name(name.as_bytes()), want, "{name:?}");
        }
        // An IPv6 literal with a zone is an address, not a refused name.
        assert!(!refused_before_dns("fe80::1%eth0"));
        assert!(refused_before_dns("fe80::1%"));
        assert!(refused_before_dns("a..b"));
    }

    /// An empty name: Go's text on every platform, no lookup.
    #[test]
    fn an_empty_name_is_no_such_host() {
        assert_eq!(
            lookup_host("", 80).expect_err("empty"),
            "lookup : no such host"
        );
    }

    /// The names Go's Unix resolver refuses before asking a server, with
    /// the texts Go 1.27.4 printed on Linux (net.DefaultResolver
    /// .LookupIPAddr, no network): no server in them. glibc would take the
    /// numeric ones as 127.0.0.1.
    #[cfg(unix)]
    #[test]
    fn names_go_refuses_name_no_server() {
        for name in [
            "a..b",
            "foo-.example",
            "-x.example",
            "çiçek.example",
            "1234567",
            "127.1",
            "2130706433",
            "1.2.3.4.5",
            "a%b",
            "0",
        ] {
            assert_eq!(
                lookup_host(name, 80).expect_err(name),
                format!("lookup {name}: no such host")
            );
        }
    }

    /// dnsReadConfig's first server, for the lines Go's parser treats
    /// specially (dnsconfig_unix.go): comments, an address ParseAddr
    /// refuses, IPv6 with and without a zone, a file without any. Go 1.27.4
    /// on Linux named these servers in its lookup error with each text as
    /// /etc/resolv.conf (`lookup x on S: dial udp S: ...`). For the three
    /// without a server Go tries defaultNS, 127.0.0.1:53 then [::1]:53;
    /// an NXDOMAIN from the first names 127.0.0.1:53, the fallback here.
    #[test]
    fn nameservers_follow_dns_read_config() {
        let cases: &[(&str, &[&str])] = &[
            (
                "nameserver 127.0.0.11\noptions ndots:0\n",
                &["127.0.0.11:53"],
            ),
            (
                "# nameserver 1.1.1.1\n; nameserver 2.2.2.2\nnameserver 10.0.0.2\n",
                &["10.0.0.2:53"],
            ),
            (
                "nameserver not-an-ip\nnameserver 01.2.3.4\nnameserver 192.168.65.7 # dns\r\n",
                &["192.168.65.7:53"],
            ),
            ("search x.test\n\tnameserver\tfd00::1\n", &["[fd00::1]:53"]),
            ("nameserver fe80::1%eth0\n", &["[fe80::1%eth0]:53"]),
            ("nameserver 10.0.0.1%eth0\nnameserver fe80::1%\n", &[]),
            ("nameserver\ndomain x.test\n", &[]),
            ("", &[]),
            // All that are usable, three at most.
            (
                "nameserver 10.0.0.1\nnameserver bad\nnameserver fd00::1\n",
                &["10.0.0.1:53", "[fd00::1]:53"],
            ),
            (
                "nameserver 10.0.0.1\nnameserver 10.0.0.2\nnameserver 10.0.0.3\nnameserver 10.0.0.4\n",
                &["10.0.0.1:53", "10.0.0.2:53", "10.0.0.3:53"],
            ),
        ];
        for (text, want) in cases {
            assert_eq!(nameservers(text.as_bytes()), *want, "{text:?}");
        }
    }

    /// std's error for each getaddrinfo code, with glibc's gai_strerror
    /// texts: a failed lookup is not a missing name.
    #[test]
    fn a_failed_lookup_is_not_a_missing_name() {
        for (detail, want) in [
            ("Temporary failure in name resolution", true),
            ("Non-recoverable failure in name resolution", true),
            ("Name or service not known", false),
            ("No address associated with hostname", false),
        ] {
            let e = io::Error::other(format!("failed to lookup address information: {detail}"));
            assert_eq!(lookup_failed(&e), want, "{detail}");
        }
    }

    /// A connection the peer resets: Go prints the addresses the dial
    /// left in the netFD (`read tcp L->R: read: ...`). On Linux the socket
    /// has no peer name any more after the reset, so they are taken at the
    /// dial.
    #[test]
    fn a_reset_names_both_ends() {
        use std::io::Read as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            // SO_LINGER 0: the close sends RST.
            socket2::SockRef::from(&sock)
                .set_linger(Some(Duration::ZERO))
                .expect("linger");
            drop(sock);
        });
        let transport = Arc::new(Transport::new(
            default_dial(Duration::from_secs(5), Duration::from_secs(30)),
            ProxySource::None,
            Arc::new(rustls::RootCertStore::empty()),
            false,
        ));
        let client = super::super::Client {
            transport,
            timeout: Some(Duration::from_secs(10)),
            check_redirect: None,
            wrapped_transport: false,
        };
        let url =
            crate::msgextras::gourl::parse(format!("http://{addr}/x").as_bytes()).expect("url");
        let err = client
            .do_(super::super::Request::get(url, &[]), &Ctx::default())
            .err()
            .expect("reset");
        server.join().expect("server");
        let text = err.text();
        let head = format!("Get \"http://{addr}/x\": read tcp 127.0.0.1:");
        assert!(text.starts_with(&head), "{text}");
        assert!(text.contains(&format!("->{addr}: ")), "{text}");
        #[cfg(target_os = "linux")]
        assert!(
            text.ends_with(&format!("->{addr}: read: connection reset by peer")),
            "{text}"
        );
    }

    /// The errno text Go prints: on Linux the C library's description with
    /// its first letter lower-cased (Go's table), never Rust's
    /// " (os error N)" tail.
    #[test]
    fn os_text_is_gos_errno_text() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let err = std::net::TcpStream::connect(addr).expect_err("refused");
        let text = os_text(&err);
        assert!(!text.contains("os error"), "{text}");
        #[cfg(target_os = "linux")]
        {
            assert_eq!(text, "connection refused");
            assert_eq!(
                os_text(&io::Error::from_raw_os_error(113)),
                "no route to host"
            );
        }
    }

    /// tools/outbound-vectors.go ctxVectors: a request whose context ends
    /// while its connection is being made (a lookup that stalls, and comes
    /// back with the resolver's own words only after the end) or while its
    /// body is read. Go answers the context's error (getConn), and adds the
    /// Client.Timeout suffix only when the client's own deadline is the one
    /// that ended it, even when the failure is looked at later.
    #[test]
    fn a_context_that_ends_first_is_the_answer() {
        // Go races itself in this case: both of its suffixed answers are
        // lines, the rare one without the suffix is not (the generator
        // says why).
        const HEAD: &str =
            "ctxend\thead outlives the context, the client a moment later, wrapped\t";
        let head: Vec<(String, bool)> = crate::gohttp::testwire::VECTORS
            .lines()
            .filter(|l| l.starts_with(HEAD))
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let text = crate::gohttp::testwire::unhex(f[2]);
                (String::from_utf8(text).expect("utf8"), f[3] == "true")
            })
            .collect();
        assert!(!head.is_empty());
        let want: std::collections::HashMap<String, (String, bool)> =
            crate::gohttp::testwire::VECTORS
                .lines()
                .filter(|l| l.starts_with("ctxend\t") && !l.starts_with(HEAD))
                .map(|l| {
                    let f: Vec<&str> = l.split('\t').collect();
                    let text = crate::gohttp::testwire::unhex(f[2]);
                    (
                        f[1].to_string(),
                        (String::from_utf8(text).expect("utf8"), f[3] == "true"),
                    )
                })
                .collect();
        assert_eq!(want.len(), 5);
        // The system lookup runs until the context ends, and its answer
        // (the resolver's text) arrives a little after that.
        let stall: Arc<DialFn> = Arc::new(|host: &[u8], _: &[u8], ctx: &Ctx| {
            let host = String::from_utf8_lossy(host).into_owned();
            while ctx.err().is_none() {
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(50));
            Err(if ctx.cancel.is_canceled() {
                Cause {
                    canceled: true,
                    ..Cause::new(format!("dial tcp: lookup {host}: operation was canceled"))
                }
            } else {
                Cause::timeout(format!("dial tcp: lookup {host}: i/o timeout"))
            })
        });
        let plain: Arc<DialFn> = Arc::new(|_: &[u8], port: &[u8], _: &Ctx| {
            let port: u16 = String::from_utf8_lossy(port).parse().expect("port");
            TcpStream::connect(("127.0.0.1", port)).map_err(|e| Cause::new(e.to_string()))
        });
        let client = |dial: &Arc<DialFn>, timeout: u64, wrapped: bool| {
            let mut t = Transport::new(
                dial.clone(),
                ProxySource::None,
                Arc::new(rustls::RootCertStore::empty()),
                false,
            );
            t.disable_keep_alives = true;
            crate::gohttp::Client {
                transport: Arc::new(t),
                timeout: Some(Duration::from_millis(timeout)),
                check_redirect: None,
                wrapped_transport: wrapped,
            }
        };
        let run = |c: &crate::gohttp::Client, ctx: Ctx, method: &'static str, url: &str| {
            let url = crate::msgextras::gourl::parse(url.as_bytes()).expect("url");
            let req = Request {
                method,
                url,
                header: Vec::new(),
                body: None,
                known_length: false,
            };
            match c.do_(req, &ctx) {
                Err(e) => (e.text(), e.cause.timeout),
                Ok(mut resp) => {
                    let mut out = Vec::new();
                    match resp.body.read_to_end(&mut out) {
                        Err(e) => (e.to_string(), e.kind() == io::ErrorKind::TimedOut),
                        Ok(_) => (String::new(), false),
                    }
                }
            }
        };
        let after = |ms: u64| Ctx::with_deadline(Instant::now() + Duration::from_millis(ms));
        let check = |name: &str, got: (String, bool)| {
            assert_eq!(Some(&got), want.get(name), "{name}");
        };
        check(
            "lookup outlives the client timeout",
            run(
                &client(&stall, 150, false),
                Ctx::default(),
                "GET",
                "http://stall.test/",
            ),
        );
        let cancelled = Ctx::default();
        let cancel = cancelled.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        check(
            "lookup outlives a cancel",
            run(
                &client(&stall, 5000, false),
                cancelled,
                "GET",
                "http://stall.test/",
            ),
        );
        check(
            "lookup outlives the context, wrapped",
            run(
                &client(&stall, 5000, true),
                after(150),
                "POST",
                "http://stall.test/emails",
            ),
        );
        check(
            "lookup outlives the context just before the client, wrapped",
            run(
                &client(&stall, 151, true),
                after(150),
                "POST",
                "http://stall.test/emails",
            ),
        );
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && c.read(&mut byte).is_ok_and(|n| n == 1) {
                        head.push(byte[0]);
                    }
                    let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{\"id\"");
                    std::thread::sleep(Duration::from_secs(1));
                });
            }
        });
        check(
            "body outlives the context just before the client, wrapped",
            run(
                &client(&plain, 301, true),
                after(300),
                "POST",
                &format!("http://127.0.0.1:{port}/emails"),
            ),
        );
        let h = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let hport = h.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut c in h.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && c.read(&mut byte).is_ok_and(|n| n == 1) {
                        head.push(byte[0]);
                    }
                    std::thread::sleep(Duration::from_secs(1));
                });
            }
        });
        // The context first, then Do's own timer of the same length.
        let ctx = after(300);
        let (text, timeout) = run(
            &client(&plain, 300, true),
            ctx,
            "POST",
            &format!("http://127.0.0.1:{hport}/emails"),
        );
        let got = (
            text.replace(&format!("127.0.0.1:{hport}"), "127.0.0.1:PORT"),
            timeout,
        );
        assert!(head.contains(&got), "{got:?} not in {head:?}");
        assert!(
            got.0
                .ends_with(" (Client.Timeout exceeded while awaiting headers)")
        );
    }
}
