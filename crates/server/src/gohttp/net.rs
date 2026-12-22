//! The parts of Go's `net` package the outbound clients dial through:
//! `Resolver.LookupIPAddr` under a context, and `net.Dialer` (serial dial
//! with partial deadlines, Happy Eyeballs between the address families, the
//! first error kept), each bounded by the request's deadline and ended at
//! once by its cancellation.
//!
//! The system resolver (getaddrinfo) cannot be interrupted, so it runs on a
//! helper thread that the caller stops waiting for when the context ends,
//! as Go's lookup goroutine is left to finish on its own. A connect runs the
//! same way.

use super::{Cause, Ctx};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often a wait looks at the context's cancellation.
const POLL: Duration = Duration::from_millis(5);

/// An errno as Go prints it: on Linux the text of Go's own table
/// (`errno::errno_text`); elsewhere the system's text without Rust's
/// " (os error N)", its first letter lower-cased on Unix.
pub fn os_text(e: &io::Error) -> String {
    #[cfg(target_os = "linux")]
    if let Some(n) = e.raw_os_error() {
        return super::errno::errno_text(n);
    }
    os_text_for(&e.to_string(), cfg!(unix))
}

pub fn os_text_for(text: &str, unix: bool) -> String {
    let mut text = text.to_string();
    if let Some(i) = text.rfind(" (os error ") {
        text.truncate(i);
    }
    if unix && let Some(first) = text.get(..1) {
        let lower = first.to_ascii_lowercase();
        text.replace_range(..1, &lower);
    }
    text
}

/// Why a wait ended without a result.
enum Ended {
    Canceled,
    Deadline,
}

/// Runs `job` on a helper thread and waits for it until the context is
/// cancelled or `deadline` passes. A job left behind finishes on its own
/// and its result is dropped.
fn bounded<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    deadline: Option<Instant>,
    ctx: &Ctx,
    stop: Option<&AtomicBool>,
) -> Result<T, Ended> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(job());
    });
    loop {
        if ctx.cancel.is_canceled() || stop.is_some_and(|s| s.load(Ordering::SeqCst)) {
            return Err(Ended::Canceled);
        }
        let mut wait = POLL;
        if let Some(d) = deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Ended::Deadline);
            }
            wait = wait.min(left);
        }
        match rx.recv_timeout(wait) {
            Ok(v) => return Ok(v),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Ended::Canceled),
        }
    }
}

/// The first name server of /etc/resolv.conf as Go's pure resolver names
/// it in an error (`127.0.0.1:53` when the file names none).
#[cfg(unix)]
fn first_name_server() -> String {
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    name_server_of(&conf)
}

/// dnsReadConfig's first `nameserver` that is an IP address, joined with
/// port 53; defaultNS[0] otherwise.
#[cfg_attr(not(unix), allow(dead_code))]
fn name_server_of(conf: &str) -> String {
    for line in conf.lines() {
        if line.starts_with(['#', ';']) {
            continue;
        }
        let f: Vec<&str> = line
            .split([' ', '\t', '\r'])
            .filter(|s| !s.is_empty())
            .collect();
        if f.len() > 1 && f[0] == "nameserver" {
            let host = f[1].split('%').next().unwrap_or("");
            if host.parse::<IpAddr>().is_ok() {
                return if f[1].contains(':') {
                    format!("[{}]:53", f[1])
                } else {
                    format!("{}:53", f[1])
                };
            }
        }
    }
    "127.0.0.1:53".to_string()
}

/// The `Err` of a *DNSError for a getaddrinfo failure. On Linux (Go's
/// pure resolver) not found is "no such host", a temporary failure
/// (SERVFAIL; glibc's EAI_AGAIN) "server misbehaving", anything else the
/// resolver's own words; glibc's getaddrinfo errors carry no errno, and the
/// server runs in the C locale, so its words decide. On Windows Go decides
/// by the error code (lookup_windows.go:31-36 winError: WSAHOST_NOT_FOUND
/// 11001, DNS_ERROR_RCODE_NAME_ERROR 9003 and DNS_INFO_NO_RECORDS 9501 are
/// errNoSuchHost; anything else, WSANO_DATA 11004 included, is
/// `getaddrinfow: <text>`), whatever language the system's text is in.
/// `server` is the name server Go's pure resolver (Linux) names; Windows
/// resolves through the system and names none.
pub fn dns_error_text(
    host: &str,
    raw: &str,
    code: Option<i32>,
    unix: bool,
    server: Option<&str>,
) -> String {
    let text = os_text_for(raw, false);
    let text = text
        .strip_prefix("failed to lookup address information: ")
        .unwrap_or(&text)
        .to_string();
    let not_found = [
        "Name or service not known",
        "No address associated with hostname",
        "nodename nor servname provided, or not known",
    ];
    let err = if !unix {
        match code {
            Some(11001 | 9003 | 9501) => "no such host".to_string(),
            // lookup_windows.go: os.NewSyscallError("getaddrinfow", err).
            _ => format!("getaddrinfow: {text}"),
        }
    } else if not_found.contains(&text.as_str()) {
        "no such host".to_string()
    } else if text == "Temporary failure in name resolution" {
        "server misbehaving".to_string()
    } else {
        os_text_for(&text, true)
    };
    match server {
        Some(s) if unix => format!("lookup {host} on {s}: {err}"),
        _ => format!("lookup {host}: {err}"),
    }
}

/// A lookup's failure as Go's *DNSError prints it.
fn dns_cause(host: &str, raw: &str, code: Option<i32>) -> Cause {
    #[cfg(unix)]
    let server = Some(first_name_server());
    #[cfg(not(unix))]
    let server: Option<String> = None;
    Cause::new(dns_error_text(
        host,
        raw,
        code,
        cfg!(unix),
        server.as_deref(),
    ))
}

/// Resolver.LookupIPAddr(ctx, host): an IP literal is itself; a name is
/// resolved by the system until the context ends (`lookup H: i/o timeout`
/// at its deadline, `lookup H: operation was canceled` when cancelled).
pub fn lookup_ip(host: &str, ctx: &Ctx) -> Result<Vec<IpAddr>, Cause> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    if host.is_empty() {
        return Err(Cause::new("lookup : no such host"));
    }
    if let Some(c) = ended(host, ctx) {
        return Err(c);
    }
    let name = host.to_string();
    let found = bounded(
        move || {
            (name.as_str(), 0)
                .to_socket_addrs()
                .map(|a| a.map(|a| a.ip()).collect::<Vec<IpAddr>>())
                .map_err(|e| (e.to_string(), e.raw_os_error()))
        },
        ctx.deadline,
        ctx,
        None,
    );
    match found {
        Ok(Ok(ips)) if !ips.is_empty() => Ok(ips),
        // An answer without addresses: not found on either system.
        Ok(Ok(_)) => Err(dns_cause(
            host,
            "Name or service not known",
            cfg!(windows).then_some(11001),
        )),
        Ok(Err((raw, code))) => Err(dns_cause(host, &raw, code)),
        Err(Ended::Canceled) => Err(Cause {
            canceled: true,
            ..Cause::new(format!("lookup {host}: operation was canceled"))
        }),
        Err(Ended::Deadline) => Err(Cause::timeout(format!("lookup {host}: i/o timeout"))),
    }
}

/// The DNSError of a lookup whose context has already ended.
fn ended(host: &str, ctx: &Ctx) -> Option<Cause> {
    let e = ctx.err()?;
    Some(if e.canceled {
        Cause {
            canceled: true,
            ..Cause::new(format!("lookup {host}: operation was canceled"))
        }
    } else {
        Cause::timeout(format!("lookup {host}: i/o timeout"))
    })
}

/// TcpStream::connect_timeout, with Go's loopback rule on Windows
/// (transport::fail_fast_on_loopback).
fn connect_socket(addr: &SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    #[cfg(windows)]
    {
        let s = socket2::Socket::new(
            socket2::Domain::for_address(*addr),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?;
        super::transport::fail_fast_on_loopback(&s, addr);
        s.connect_timeout(&(*addr).into(), timeout)?;
        Ok(s.into())
    }
    #[cfg(not(windows))]
    TcpStream::connect_timeout(addr, timeout)
}

/// A connect to one address that the context's cancellation and `deadline`
/// end at once; the error is the OpError's inner text.
pub fn connect(
    addr: SocketAddr,
    deadline: Instant,
    ctx: &Ctx,
    stop: Option<&AtomicBool>,
) -> Result<TcpStream, Cause> {
    let op = |text: &str| format!("dial tcp {addr}: {text}");
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Cause::timeout(op("i/o timeout")));
    }
    match bounded(
        move || connect_socket(&addr, left),
        Some(deadline),
        ctx,
        stop,
    ) {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e))
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(Cause::timeout(op("i/o timeout")))
        }
        Ok(Err(e)) => {
            let call = if cfg!(windows) {
                "connectex"
            } else {
                "connect"
            };
            Err(Cause::new(op(&format!("{call}: {}", os_text(&e)))))
        }
        Err(Ended::Canceled) if ctx.cancel.is_canceled() => Err(Cause {
            canceled: true,
            ..Cause::new(op("operation was canceled"))
        }),
        // The other racer won.
        Err(Ended::Canceled) => Err(Cause::new(op("operation was canceled"))),
        Err(Ended::Deadline) => Err(Cause::timeout(op("i/o timeout"))),
    }
}

/// partialDeadline: the time left shared among the addresses still to
/// try, two seconds at least (or all that is left).
fn partial_deadline(now: Instant, end: Instant, remaining: usize) -> Option<Instant> {
    let left = end.saturating_duration_since(now);
    if left.is_zero() {
        return None;
    }
    let share = left / u32::try_from(remaining.max(1)).unwrap_or(u32::MAX);
    let sane = Duration::from_secs(2);
    let timeout = if share < sane { sane.min(left) } else { share };
    Some(now + timeout)
}

/// dialSerial: each address in turn, the first error kept.
pub fn dial_serial(
    addrs: &[SocketAddr],
    end: Instant,
    ctx: &Ctx,
    stop: Option<&AtomicBool>,
) -> Result<TcpStream, Cause> {
    let mut first: Option<Cause> = None;
    for (i, addr) in addrs.iter().enumerate() {
        if let Some(e) = ctx.err() {
            let text = if e.canceled {
                "operation was canceled"
            } else {
                "i/o timeout"
            };
            return Err(Cause {
                text: format!("dial tcp {addr}: {text}"),
                ..e
            });
        }
        let Some(partial) = partial_deadline(Instant::now(), end, addrs.len() - i) else {
            first.get_or_insert(Cause::timeout(format!("dial tcp {addr}: i/o timeout")));
            break;
        };
        match connect(*addr, partial, ctx, stop) {
            Ok(s) => return Ok(s),
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    Err(first.unwrap_or_else(|| Cause::new("dial tcp: missing address")))
}

/// dialParallel: the addresses of the first one's family first; the other
/// family joins the race 300 ms later, or at once when the first family
/// has failed. The first connection wins; with both failed the first
/// family's error is the answer.
pub fn dial_parallel(addrs: &[SocketAddr], end: Instant, ctx: &Ctx) -> Result<TcpStream, Cause> {
    let Some(first) = addrs.first() else {
        return Err(Cause::new("dial tcp: missing address"));
    };
    let v4 = first.is_ipv4();
    let primaries: Vec<SocketAddr> = addrs
        .iter()
        .filter(|a| a.is_ipv4() == v4)
        .copied()
        .collect();
    let fallbacks: Vec<SocketAddr> = addrs
        .iter()
        .filter(|a| a.is_ipv4() != v4)
        .copied()
        .collect();
    if fallbacks.is_empty() {
        return dial_serial(&primaries, end, ctx, None);
    }
    let returned = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<(bool, Result<TcpStream, Cause>)>();
    let racer = |primary: bool, list: Vec<SocketAddr>| {
        let (tx, ctx, returned) = (tx.clone(), ctx.clone(), returned.clone());
        std::thread::spawn(move || {
            let r = dial_serial(&list, end, &ctx, Some(&returned));
            // A connection nobody waits for any more is closed here.
            let _ = tx.send((primary, r));
        });
    };
    racer(true, primaries);
    let mut fallback_at = Some(Instant::now() + Duration::from_millis(300));
    let mut fallbacks = Some(fallbacks);
    let (mut primary_err, mut fallback_err): (Option<Cause>, Option<Cause>) = (None, None);
    let finish = |r: Result<TcpStream, Cause>| {
        returned.store(true, Ordering::SeqCst);
        r
    };
    loop {
        if let Some(at) = fallback_at
            && Instant::now() >= at
        {
            fallback_at = None;
            if let Some(list) = fallbacks.take() {
                racer(false, list);
            }
        }
        let wait = fallback_at.map_or(Duration::from_secs(3600), |at| {
            at.saturating_duration_since(Instant::now())
        });
        let (primary, res) = match rx.recv_timeout(wait) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return finish(Err(Cause::new("dial tcp: missing address")));
            }
        };
        match res {
            Ok(s) => return finish(Ok(s)),
            Err(e) if primary => {
                primary_err = Some(e);
                // The fallback starts at once.
                if fallback_at.is_some() {
                    fallback_at = Some(Instant::now());
                }
            }
            Err(e) => fallback_err = Some(e),
        }
        if let (Some(p), Some(_)) = (&primary_err, &fallback_err) {
            return finish(Err(p.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gohttp::Cancel;
    use std::net::TcpListener;

    #[test]
    fn dns_error_texts() {
        let s = Some("10.0.0.2:53");
        // Linux: the pure resolver names its server.
        for raw in [
            "failed to lookup address information: Name or service not known",
            "failed to lookup address information: No address associated with hostname",
        ] {
            assert_eq!(
                dns_error_text("x.invalid", raw, None, true, s),
                "lookup x.invalid on 10.0.0.2:53: no such host"
            );
        }
        assert_eq!(
            dns_error_text(
                "x.test",
                "failed to lookup address information: Temporary failure in name resolution",
                None,
                true,
                s
            ),
            "lookup x.test on 10.0.0.2:53: server misbehaving"
        );
        assert_eq!(
            dns_error_text(
                "x.test",
                "failed to lookup address information: System error",
                None,
                true,
                s
            ),
            "lookup x.test on 10.0.0.2:53: system error"
        );
        // Windows: the system resolver, no server; the code decides, in
        // any language (lookup_windows.go:31-36).
        for (code, raw) in [
            (11001, "No such host is known. (os error 11001)"),
            (
                11001,
                "B\u{f6}yle bir ana bilgisayar bilinmiyor. (os error 11001)",
            ),
            (9003, "DNS name does not exist. (os error 9003)"),
            (
                9501,
                "No records found for given DNS query. (os error 9501)",
            ),
        ] {
            assert_eq!(
                dns_error_text("x.invalid", raw, Some(code), false, None),
                "lookup x.invalid: no such host",
                "{code}"
            );
        }
        // WSANO_DATA is not errNoSuchHost in Go.
        assert_eq!(
            dns_error_text(
                "x.test",
                "The requested name is valid, but no data of the requested type was found. (os error 11004)",
                Some(11004),
                false,
                None
            ),
            "lookup x.test: getaddrinfow: The requested name is valid, but no data of the requested type was found."
        );
        assert_eq!(
            dns_error_text(
                "x.test",
                "This is usually a temporary error during hostname resolution and means that the local server did not receive a response from an authoritative server. (os error 11002)",
                Some(11002),
                false,
                None
            ),
            "lookup x.test: getaddrinfow: This is usually a temporary error during hostname resolution and means that the local server did not receive a response from an authoritative server."
        );
    }

    #[test]
    fn name_servers() {
        assert_eq!(name_server_of(""), "127.0.0.1:53");
        assert_eq!(
            name_server_of(
                "# x\nsearch a\nnameserver bogus\nnameserver 10.0.0.2\nnameserver 10.0.0.3\n"
            ),
            "10.0.0.2:53"
        );
        assert_eq!(
            name_server_of("nameserver fe80::1%eth0\n"),
            "[fe80::1%eth0]:53"
        );
    }

    #[test]
    fn os_texts() {
        let refused = "Connection refused (os error 111)";
        assert_eq!(os_text_for(refused, true), "connection refused");
        assert_eq!(os_text_for(refused, false), "Connection refused");
    }

    #[test]
    fn lookups_end_with_their_context() {
        let ctx = Ctx::default();
        assert_eq!(
            lookup_ip("127.0.0.1", &ctx).unwrap(),
            vec![IpAddr::from([127, 0, 0, 1])]
        );
        assert_eq!(
            lookup_ip("", &ctx).unwrap_err().text,
            "lookup : no such host"
        );
        let gone = Ctx {
            deadline: Some(Instant::now()),
            cancel: Cancel::new(),
        };
        let e = lookup_ip("example.test", &gone).unwrap_err();
        assert_eq!(
            (e.text.as_str(), e.timeout),
            ("lookup example.test: i/o timeout", true)
        );
        let canceled = Ctx::default();
        canceled.cancel.cancel();
        let e = lookup_ip("example.test", &canceled).unwrap_err();
        assert_eq!(
            (e.text.as_str(), e.canceled),
            ("lookup example.test: operation was canceled", true)
        );
    }

    /// A connect that cannot finish (the backlog of a listener nobody
    /// accepts on is full, or the address does not answer) ends with the
    /// cancellation, not with its own timeout.
    #[test]
    fn connect_ends_with_cancellation() {
        // 192.0.2.1 (TEST-NET-1) is never routed: the connect hangs or
        // fails at once; either way it must not outlive the cancellation.
        let ctx = Ctx::default();
        let c = ctx.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.cancel();
        });
        let started = Instant::now();
        let r = connect(
            "192.0.2.1:443".parse().unwrap(),
            Instant::now() + Duration::from_secs(20),
            &ctx,
            None,
        );
        assert!(r.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn serial_keeps_the_first_error_and_races_families() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        // A closed port on another loopback address, then the listener.
        let closed: SocketAddr = {
            let t = TcpListener::bind("127.0.0.1:0").unwrap();
            t.local_addr().unwrap()
        };
        let ok: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        // A refused connect takes about two seconds on Windows loopback.
        let end = || Instant::now() + Duration::from_secs(10);
        let ctx = Ctx::default();
        assert!(dial_serial(&[closed, ok], end(), &ctx, None).is_ok());
        let e = dial_serial(&[closed, closed], end(), &ctx, None).unwrap_err();
        assert!(
            e.text.starts_with(&format!("dial tcp {closed}: ")),
            "{}",
            e.text
        );
        // An IPv6 address that refuses first, the IPv4 listener after it:
        // the fallback starts as soon as the first family failed.
        let v6: SocketAddr = format!("[::1]:{}", closed.port()).parse().unwrap();
        let started = Instant::now();
        assert!(dial_parallel(&[v6, ok], end(), &ctx).is_ok());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
