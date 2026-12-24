//! The link preview's HTTP client: Go's `http.Client` as NewLinkPreviewService
//! builds it, on the net/http port in `crate::gohttp` (blocking; run it
//! inside `spawn_blocking`).
//!
//! - The dialer allows ports 80 and 443 only, resolves the host and refuses
//!   the target when any address is private or reserved (isPrivateIP), then
//!   dials the first address with a 5-second timeout. The address it checked
//!   is the address it dials: there is no second lookup to rebind.
//! - Two redirects at most (301, 302, 303, 307, 308 with a Location): Go's
//!   CheckRedirect refuses once `via` holds maxRedirects (3) requests; each
//!   target's host is resolved and checked before the request is made, and
//!   checked again by the dialer.
//! - 8 seconds for the whole exchange, body included; TLS 1.2 or later.
//! - `Accept-Encoding: gzip`, inflated transparently; the `Host` header in
//!   punycode, the dialled name and the TLS server name in IDNA lookup form.
//! - No keep-alive (`Connection: close`), no proxy, and HTTP/1.1 without
//!   ALPN: Go leaves HTTP/2 off for a transport with its own DialContext and
//!   TLSClientConfig unless ForceAttemptHTTP2 is set, and the service sets
//!   it to false (net/http transport.go, Transport.protocols).
use crate::logx::err_text;

use super::gourl::{self, Url};
use crate::gohttp::{self, Cause, Ctx};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchErr {
    /// errPreviewBlocked: a policy refusal, never cached.
    Blocked(String),
    /// A net.Error that timed out, or a deadline: 504.
    Timeout,
    /// context.Canceled: the flight was cancelled; nothing is cached.
    Canceled,
    /// Anything else: 502, cached as a failed fetch. The text is the cause
    /// as classifyPreviewFetch keeps it (a url.Error's inner error).
    Upstream(String),
}

pub type FetchResult<T> = Result<T, FetchErr>;

fn upstream(e: impl std::fmt::Display + 'static) -> FetchErr {
    FetchErr::Upstream(err_text(&e))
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

/// errPreviewBlocked in an error chain.
const BLOCKED: &str = "preview target blocked";

fn blocked(what: &str) -> Cause {
    Cause::tagged(BLOCKED, format!("{BLOCKED}: {what}"))
}

/// net.DefaultResolver.LookupIPAddr(ctx, host), replaceable in tests.
pub type Resolver = dyn Fn(&str, &Ctx) -> Result<Vec<IpAddr>, Cause> + Send + Sync;

fn system_resolver() -> Arc<Resolver> {
    Arc::new(gohttp::net::lookup_ip)
}

/// The transport's DialContext: the port policy, the lookup under the
/// dial's context (its deadline is the client's 8 seconds, or the flight's
/// earlier one), the private-address refusal, then safeDialer (5 seconds,
/// 15-second keep-alive) on the first address.
fn safe_dial(resolve: &Resolver, host: &[u8], port: &[u8], ctx: &Ctx) -> Result<TcpStream, Cause> {
    let port = String::from_utf8_lossy(port).into_owned();
    // Only standard web ports.
    if port != "80" && port != "443" {
        return Err(blocked(&format!("port {port} not allowed")));
    }
    let host = String::from_utf8_lossy(host).into_owned();
    let ips = resolve(&host, ctx).map_err(|c| Cause {
        text: format!("DNS lookup failed: {}", c.text),
        ..c
    })?;
    if ips.iter().any(|ip| is_private_ip(*ip)) {
        return Err(blocked("private target"));
    }
    let port_n: u16 = if port == "80" { 80 } else { 443 };
    let addr = SocketAddr::new(ips[0], port_n);
    let mut end = std::time::Instant::now() + Duration::from_secs(5);
    if let Some(d) = ctx.deadline {
        end = end.min(d);
    }
    let s = gohttp::net::dial_serial(&[addr], end, ctx, None)?;
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(15));
    let _ = socket2::SockRef::from(&s).set_tcp_keepalive(&probes);
    Ok(s)
}

/// CheckRedirect: three requests at most, then the SSRF check on the
/// target's host as written, looked up under the request's context (the
/// caller's: the flight's deadline and cancellation).
fn check_redirect(
    resolve: &Resolver,
    policy: bool,
    req: &gohttp::Request,
    via: usize,
    ctx: &Ctx,
) -> Result<(), Cause> {
    if via >= MAX_REDIRECTS {
        return Err(Cause::new(format!(
            "too many redirects (max {MAX_REDIRECTS})"
        )));
    }
    if !policy {
        return Ok(());
    }
    let host = String::from_utf8_lossy(&req.url.hostname()).into_owned();
    let ips = resolve(&host, ctx).map_err(|c| Cause {
        text: format!("redirect DNS lookup failed: {}", c.text),
        ..c
    })?;
    if ips.into_iter().any(is_private_ip) {
        return Err(blocked("private redirect target"));
    }
    Ok(())
}

pub type Response = gohttp::Response;

/// The client: the SSRF policy can be left out for tests against a local
/// server, as Go's newLinkPreviewServiceForTest swaps the client.
#[derive(Clone)]
pub struct Client {
    http: gohttp::Client,
}

const MAX_REDIRECTS: usize = 3;
/// Client.Timeout.
const TIMEOUT: Duration = Duration::from_secs(8);

impl Client {
    fn build(policy: bool, resolve: Arc<Resolver>) -> Client {
        let dial: Arc<gohttp::DialFn> = if policy {
            let resolve = resolve.clone();
            Arc::new(move |host: &[u8], port: &[u8], ctx: &Ctx| {
                safe_dial(&*resolve, host, port, ctx)
            })
        } else {
            gohttp::default_dial(Duration::from_secs(5), Duration::from_secs(15))
        };
        let mut transport = gohttp::Transport::new(
            dial,
            gohttp::ProxySource::None,
            gohttp::roots::system(),
            false,
        );
        transport.disable_keep_alives = true;
        let check: Arc<gohttp::CheckRedirect> =
            Arc::new(move |req, via, ctx| check_redirect(&*resolve, policy, req, via, ctx));
        Client {
            http: gohttp::Client {
                transport: Arc::new(transport),
                timeout: Some(TIMEOUT),
                check_redirect: Some(check),
                wrapped_transport: false,
            },
        }
    }

    /// NewLinkPreviewService's client.
    pub fn new() -> Client {
        Client::build(true, system_resolver())
    }

    /// A client without the address policy, for tests against 127.0.0.1.
    #[cfg(test)]
    pub fn for_test() -> Client {
        Client::build(false, system_resolver())
    }

    /// The same transport settings over another dialer and timeout, for
    /// tests that send any host name to a local fake.
    #[cfg(test)]
    pub(crate) fn with_dial(dial: Arc<gohttp::DialFn>, timeout: Duration) -> Client {
        let mut client = Client::build(false, system_resolver());
        let mut transport = gohttp::Transport::new(
            dial,
            gohttp::ProxySource::None,
            gohttp::roots::system(),
            false,
        );
        transport.disable_keep_alives = true;
        client.http.transport = Arc::new(transport);
        client.http.timeout = Some(timeout);
        client
    }

    /// The client's own limit on one call (http.Client.Timeout).
    pub fn timeout(&self) -> Duration {
        self.http.timeout.unwrap_or(TIMEOUT)
    }

    /// client.Do(GET url) under the flight's context, called at `start`:
    /// the client's timeout counts from there, not from when the blocking
    /// pool ran the call (gohttp::Client::do_at).
    pub fn get(
        &self,
        url: &Url,
        headers: &[(&str, &[u8])],
        ctx: &Ctx,
        start: std::time::Instant,
    ) -> FetchResult<Response> {
        self.http
            .do_at(gohttp::Request::get(url.clone(), headers), ctx, start)
            .map_err(|e| classify(&e.cause))
    }
}

/// classifyPreviewFetch's order: cancellation, the policy refusal, a
/// timeout, then the cause under the url.Error.
fn classify(cause: &Cause) -> FetchErr {
    if cause.canceled {
        FetchErr::Canceled
    } else if cause.tag == Some(BLOCKED) {
        FetchErr::Blocked(cause.text.clone())
    } else if cause.timeout {
        FetchErr::Timeout
    } else {
        FetchErr::Upstream(cause.text.clone())
    }
}

/// A body read's failure: the client's or the flight's deadline is a
/// timeout, anything else its own text.
pub fn read_err(e: &io::Error) -> FetchErr {
    if e.kind() == io::ErrorKind::TimedOut {
        FetchErr::Timeout
    } else {
        upstream(e.to_string())
    }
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
    use crate::gohttp::testwire;
    use std::sync::Mutex;

    /// A refused dial reads as Go's: the errno text, not Rust's
    /// "(os error N)" form (ECONNREFUSED; WSAECONNREFUSED on Windows).
    #[test]
    fn a_refused_dial_reads_like_go() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let err =
            gohttp::net::dial_serial(&[addr], end, &Ctx::default(), None).expect_err("refused");
        if cfg!(windows) {
            let text = gohttp::net::os_text(&io::Error::from_raw_os_error(10061));
            assert_eq!(err.text, format!("dial tcp {addr}: connectex: {text}"));
        } else {
            assert_eq!(
                err.text,
                format!("dial tcp {addr}: connect: connection refused")
            );
        }
        assert!(!err.timeout);
    }

    /// One scenario of tools/outbound-vectors.go as its runPreview runs it:
    /// the service's client over a dialer that goes to 127.0.0.1 whatever
    /// the host, the three request headers, 512 KiB of the body.
    fn run_preview(sc: &testwire::Scenario, fakes: &testwire::Fakes) -> String {
        let dialled: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = dialled.clone();
        let dial: Arc<gohttp::DialFn> = Arc::new(move |host: &[u8], port: &[u8], _ctx: &Ctx| {
            let addr = gohttp::idna::join_host_port(host, port);
            record
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&addr).into_owned());
            let port: u16 = String::from_utf8_lossy(port).parse().expect("port");
            TcpStream::connect_timeout(
                &SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                Duration::from_secs(5),
            )
            .map_err(|e| Cause::new(err_text(&e)))
        });
        let client = Client::with_dial(dial, Duration::from_millis(sc.timeout_ms));
        let url = request_url(fakes.sub(&sc.url).as_bytes()).expect("url");
        let headers: [(&str, &[u8]); 3] = [
            (
                "User-Agent",
                b"Mozilla/5.0 (compatible; MqviBot/1.0; +https://mqvi.net)",
            ),
            ("Accept", b"text/html,application/xhtml+xml"),
            ("Accept-Language", b"en-US,en;q=0.9"),
        ];
        let res = client
            .http
            .do_(gohttp::Request::get(url, &headers), &Ctx::default());
        let dial = format!(" dial={}", fakes.norm(&dialled.lock().unwrap().join(",")));
        match res {
            Err(e) => format!(
                "err {} timeout={}{dial}",
                fakes.norm(&e.text()),
                e.cause.timeout
            ),
            Ok(mut resp) => {
                let mut body = Vec::new();
                let read = Limit {
                    inner: &mut resp.body,
                    left: 512 * 1024,
                }
                .read_to_end(&mut body);
                let head: String = body.iter().take(48).map(|b| format!("{b:02x}")).collect();
                let lossy = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();
                format!(
                    "ok {} url={} ct={} enc={} cl={} body={}:{:016x}:{head} readerr={} readtimeout={}{dial}",
                    resp.status,
                    fakes.norm(&lossy(resp.url.string())),
                    lossy(resp.get("Content-Type")),
                    lossy(resp.get("Content-Encoding")),
                    resp.content_length,
                    body.len(),
                    testwire::fnv64(&body),
                    read.is_err(),
                    read.as_ref()
                        .is_err_and(|e| e.kind() == io::ErrorKind::TimedOut),
                )
            }
        }
    }

    /// The link preview client against Go's: every scenario's requests,
    /// byte for byte, and what the client returned.
    #[test]
    fn preview_wire_matches_go() {
        let all = testwire::scenarios("preview");
        assert!(all.len() >= 36, "{} preview scenarios", all.len());
        let mut failed = Vec::new();
        for sc in &all {
            let fakes = sc.start();
            let got = run_preview(sc, &fakes);
            let wire = fakes.finish();
            let show = |v: &[(usize, usize, Vec<u8>)]| -> Vec<String> {
                v.iter()
                    .map(|(l, c, b)| format!("{l}/{c} {:?}", String::from_utf8_lossy(b)))
                    .collect()
            };
            if got != sc.results[0] {
                failed.push(format!(
                    "{}: result\n  rust {got}\n  go   {}",
                    sc.name, sc.results[0]
                ));
            }
            if wire != sc.expect {
                failed.push(format!(
                    "{}: wire\n  rust {:#?}\n  go   {:#?}",
                    sc.name,
                    show(&wire),
                    show(&sc.expect)
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// The production client's CheckRedirect: the redirect target's host is
    /// looked up under the request's context and refused when any address
    /// is private (an IPv4-mapped address counts as IPv4); a failed lookup
    /// keeps the resolver's words; the fourth request is refused first.
    #[test]
    fn policy_redirect_check() {
        let looked: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = looked.clone();
        let resolve: Arc<Resolver> = Arc::new(move |host: &str, ctx: &Ctx| {
            seen.lock().unwrap().push(host.to_string());
            match host {
                "private.test" => Ok(vec![
                    "93.184.216.34".parse().unwrap(),
                    "10.0.0.5".parse().unwrap(),
                ]),
                "mapped.test" => Ok(vec!["::ffff:192.168.1.1".parse().unwrap()]),
                "public.test" => Ok(vec!["93.184.216.34".parse().unwrap()]),
                "slow.test" => gohttp::net::lookup_ip("example.test", ctx),
                h if h.parse::<IpAddr>().is_ok() => gohttp::net::lookup_ip(h, ctx),
                h => Err(Cause::new(format!(
                    "lookup {h} on 10.0.0.2:53: no such host"
                ))),
            }
        });
        let client = Client::build(true, resolve);
        let check = client.http.check_redirect.clone().expect("CheckRedirect");
        let ctx = Ctx::default();
        let run = |url: &str, via: usize, ctx: &Ctx| {
            let req = gohttp::Request::get(request_url(url.as_bytes()).unwrap(), &[]);
            check(&req, via, ctx).map_err(|c| (classify(&c), c.text))
        };
        assert_eq!(run("https://public.test/a", 1, &ctx), Ok(()));
        let refused = |what: &str| {
            Err((
                FetchErr::Blocked(format!("{BLOCKED}: {what}")),
                format!("{BLOCKED}: {what}"),
            ))
        };
        assert_eq!(
            run("https://private.test/", 1, &ctx),
            refused("private redirect target")
        );
        assert_eq!(
            run("http://127.0.0.1/", 2, &ctx),
            refused("private redirect target")
        );
        assert_eq!(
            run("http://[::ffff:10.0.0.1]/", 1, &ctx),
            refused("private redirect target")
        );
        assert_eq!(
            run("https://mapped.test/", 1, &ctx),
            refused("private redirect target")
        );
        let gone = "redirect DNS lookup failed: lookup gone.test on 10.0.0.2:53: no such host";
        assert_eq!(
            run("https://gone.test/", 1, &ctx),
            Err((FetchErr::Upstream(gone.into()), gone.into()))
        );
        // The redirect limit comes before any lookup.
        let before = looked.lock().unwrap().len();
        let too_many = "too many redirects (max 3)";
        assert_eq!(
            run("https://private.test/", 3, &ctx),
            Err((FetchErr::Upstream(too_many.into()), too_many.into()))
        );
        assert_eq!(looked.lock().unwrap().len(), before);
        // A lookup under a cancelled flight is the flight's cancellation; past
        // its deadline, a timeout (504).
        let canceled = Ctx::default();
        canceled.cancel.cancel();
        assert_eq!(
            run("https://slow.test/", 1, &canceled).unwrap_err().0,
            FetchErr::Canceled
        );
        let late = Ctx {
            deadline: Some(std::time::Instant::now()),
            cancel: gohttp::Cancel::new(),
        };
        let (kind, text) = run("https://slow.test/", 1, &late).unwrap_err();
        assert_eq!(kind, FetchErr::Timeout);
        assert_eq!(
            text,
            "redirect DNS lookup failed: lookup example.test: i/o timeout"
        );
    }

    /// The production dialer refuses other ports and private targets before
    /// it dials, and a refused connection reads as Go prints it.
    #[test]
    fn policy_dial() {
        let resolve: Arc<Resolver> = Arc::new(|host: &str, ctx: &Ctx| match host {
            "public.test" => Ok(vec!["93.184.216.34".parse().unwrap()]),
            h => gohttp::net::lookup_ip(h, ctx),
        });
        let ctx = Ctx::default();
        let err = |host: &str, port: &str| {
            safe_dial(&*resolve, host.as_bytes(), port.as_bytes(), &ctx).unwrap_err()
        };
        assert_eq!(
            err("public.test", "8080").text,
            format!("{BLOCKED}: port 8080 not allowed")
        );
        assert_eq!(
            err("127.0.0.1", "443").text,
            format!("{BLOCKED}: private target")
        );
        assert_eq!(
            err("::ffff:127.0.0.1", "80").text,
            format!("{BLOCKED}: private target")
        );
        // Cancelled before the dial: no packet leaves.
        let canceled = Ctx::default();
        canceled.cancel.cancel();
        let e = safe_dial(&*resolve, b"public.test", b"443", &canceled).unwrap_err();
        assert_eq!(
            (e.text.as_str(), e.canceled),
            ("dial tcp 93.184.216.34:443: operation was canceled", true)
        );
        assert_eq!(classify(&e), FetchErr::Canceled);
    }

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
