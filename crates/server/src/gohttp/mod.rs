//! The parts of Go's net/http client (Go 1.27.5) that the server's outbound
//! requests rely on, so that an origin, a provider or a proxy sees the same
//! requests from this server as from the Go one:
//!
//! - the request as `Request.write` puts it on the wire (header order, the
//!   punycode `Host`, chunked bodies, `Accept-Encoding: gzip`);
//! - `Client.Do`'s redirect rules (301/302/303 become GET, 307/308 keep the
//!   method when the body can be replayed, the header copier, `Referer`, the
//!   ten-redirect default or the caller's CheckRedirect);
//! - `Transport`: proxies from the environment (`http://`, `https://` and
//!   `socks5://`, CONNECT tunnels, `Proxy-Authorization`), keep-alive with
//!   the idle pool (two per host, a hundred in all, ninety seconds), the
//!   retry of a replayable request on a dead idle connection, transparent
//!   gzip, and the error texts `url.Error` prints.
//!
//! HTTP/1.1 only: there is no HTTP/2 here (parity-notes/w9-outbound.md).
//! Everything is blocking; callers run it inside `spawn_blocking`.

pub mod errno;
pub mod idna;
pub mod net;
pub mod proxy;
pub mod roots;
#[cfg(test)]
pub mod testwire;
mod transport;

#[cfg(windows)]
pub use transport::fail_fast_on_loopback;
pub(crate) use transport::resolve;

/// `TcpStream::try_clone` for a handle no child process gets. On Windows
/// the copy std makes is inheritable: a child started meanwhile keeps the
/// connection open after it was closed here, and resets it when it exits.
pub(crate) fn dup(sock: &TcpStream) -> std::io::Result<TcpStream> {
    let copy = sock.try_clone()?;
    #[cfg(windows)]
    socket2::SockRef::from(&copy).set_no_inherit(true)?;
    Ok(copy)
}
pub use transport::{Body, DialFn, ProxySource, Transport, default_dial};

use crate::msgextras::gourl::Url;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A request context's cancellation: `cancel` makes every blocked read and
/// write of the request fail at once, by shutting its sockets down.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    next: AtomicU64,
    socks: Mutex<Vec<(u64, TcpStream)>>,
}

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
        let socks = self.0.socks.lock().unwrap_or_else(|e| e.into_inner());
        for (_, s) in socks.iter() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn is_canceled(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst)
    }

    fn register(&self, sock: &TcpStream) -> Option<u64> {
        let clone = dup(sock).ok()?;
        let id = self.0.next.fetch_add(1, Ordering::SeqCst);
        let mut socks = self.0.socks.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_canceled() {
            let _ = clone.shutdown(std::net::Shutdown::Both);
        }
        socks.push((id, clone));
        Some(id)
    }

    fn release(&self, id: u64) {
        let mut socks = self.0.socks.lock().unwrap_or_else(|e| e.into_inner());
        socks.retain(|(i, _)| *i != id);
    }
}

/// Cancels a request when the future that waits for it is dropped: the
/// caller that gave up is a cancelled context, and the blocking exchange
/// ends at once.
pub struct CancelOnDrop(pub Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// A request's context: its deadline and its cancellation.
#[derive(Clone, Default)]
pub struct Ctx {
    pub deadline: Option<Instant>,
    pub cancel: Cancel,
}

impl Ctx {
    #[cfg(test)]
    pub fn with_deadline(deadline: Instant) -> Ctx {
        Ctx {
            deadline: Some(deadline),
            cancel: Cancel::new(),
        }
    }

    /// ctx.Err(): cancellation first, then the deadline.
    fn err(&self) -> Option<Cause> {
        if self.cancel.is_canceled() {
            return Some(Cause::canceled());
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Some(Cause::deadline());
        }
        None
    }
}

/// The error under a `url.Error`: its text and what `errors.Is` /
/// `net.Error.Timeout` would say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cause {
    pub text: String,
    /// context.DeadlineExceeded, or a net.Error whose Timeout() is true.
    pub timeout: bool,
    /// context.Canceled.
    pub canceled: bool,
    /// A caller's sentinel in the chain (the dial or redirect hook's).
    pub tag: Option<&'static str>,
    /// The request's context ended while it waited for a connection:
    /// getConn returns the context's error the moment it is done
    /// (transport.go:1634-1655), however long the dial itself goes on.
    pub(crate) at_ctx_end: bool,
}

impl Cause {
    pub fn new(text: impl Into<String>) -> Cause {
        Cause {
            text: text.into(),
            timeout: false,
            canceled: false,
            tag: None,
            at_ctx_end: false,
        }
    }

    pub fn tagged(tag: &'static str, text: impl Into<String>) -> Cause {
        Cause {
            tag: Some(tag),
            ..Cause::new(text)
        }
    }

    pub fn timeout(text: impl Into<String>) -> Cause {
        Cause {
            timeout: true,
            ..Cause::new(text)
        }
    }

    pub fn deadline() -> Cause {
        Cause::timeout("context deadline exceeded")
    }

    pub fn canceled() -> Cause {
        Cause {
            canceled: true,
            ..Cause::new("context canceled")
        }
    }

    fn wrap(mut self, prefix: &str) -> Cause {
        self.text = format!("{prefix}{}", self.text);
        self
    }
}

/// `*url.Error`: `Op "URL": cause`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub op: String,
    pub url: Vec<u8>,
    pub cause: Cause,
}

impl Error {
    /// url.Error.Error(): `fmt.Sprintf("%s %q: %s", Op, URL, Err)`.
    pub fn text(&self) -> String {
        format!(
            "{} {}: {}",
            self.op,
            crate::social::go_quote(&crate::gojson::go_lossy(&self.url)),
            self.cause.text
        )
    }
}

/// Header fields with canonical names; one value per name is all the
/// server's requests use.
pub type Header = Vec<(String, Vec<u8>)>;

fn header_get<'a>(h: &'a Header, name: &str) -> Option<&'a [u8]> {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_slice())
}

/// An outgoing request. Without `known_length`, `body` is a body of
/// undeclared length that cannot be replayed (resend-go sets `req.Body`
/// after `http.NewRequest`, so ContentLength stays 0 and GetBody nil): it
/// goes out chunked and is not sent again on a 307/308 or after a failed
/// write. With it, the body is what http.NewRequest makes of a bytes
/// buffer: a declared Content-Length and a GetBody, so a 307/308 sends it
/// again.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: &'static str,
    pub url: Url,
    pub header: Header,
    pub body: Option<Vec<u8>>,
    pub known_length: bool,
}

impl Request {
    pub fn get(url: Url, header: &[(&str, &[u8])]) -> Request {
        Request {
            method: "GET",
            url,
            header: header
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_vec()))
                .collect(),
            body: None,
            known_length: false,
        }
    }

    /// http.NewRequest(method, url, bytes.NewReader(body)).
    pub fn with_body(method: &'static str, url: Url, header: Header, body: Vec<u8>) -> Request {
        Request {
            method,
            url,
            header,
            body: Some(body),
            known_length: true,
        }
    }
}

pub struct Response {
    pub status: u16,
    /// resp.Status: "200 OK".
    pub status_text: String,
    pub header: Header,
    pub body: Body,
    /// resp.Request.URL: the URL of the request this response answers.
    pub url: Url,
    /// resp.ContentLength: -1 when unknown.
    pub content_length: i64,
}

impl Response {
    /// Header.Get: the first value, empty when absent.
    pub fn get(&self, name: &str) -> Vec<u8> {
        header_get(&self.header, name)
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    }
}

/// The tag of http.ErrUseLastResponse: a CheckRedirect that returns a
/// Cause with it makes the redirect itself the answer, its body unread.
pub const USE_LAST_RESPONSE: &str = "net/http: use last response";

/// A CheckRedirect that never follows: Twirp's withoutRedirects.
pub fn use_last_response() -> Arc<CheckRedirect> {
    Arc::new(|_, _, _| Err(Cause::tagged(USE_LAST_RESPONSE, USE_LAST_RESPONSE)))
}

/// CheckRedirect: the upcoming request, how many requests were made, and
/// the request's context (the caller's: Go's redirect carries ireq.ctx).
pub type CheckRedirect = dyn Fn(&Request, usize, &Ctx) -> Result<(), Cause> + Send + Sync;

/// http.Client.
#[derive(Clone)]
pub struct Client {
    pub transport: Arc<Transport>,
    /// Client.Timeout: the whole exchange, body included.
    pub timeout: Option<Duration>,
    /// None is defaultCheckRedirect ("stopped after 10 redirects").
    pub check_redirect: Option<Arc<CheckRedirect>>,
    /// The client's RoundTripper is not an `*http.Transport` itself but a
    /// wrapper around one (the e-mail client's idempotencyTransport).
    /// setRequestCancel then always arms its own timer, so a failure that
    /// comes back after that timer fired is a Client.Timeout even when the
    /// request's context expired first.
    pub wrapped_transport: bool,
}

/// urlErrorOp.
fn url_error_op(method: &str) -> String {
    let mut op = method.to_ascii_lowercase();
    if let Some(first) = method.get(..1) {
        op.replace_range(..1, first);
    }
    op
}

/// A `url.Error` as Client.Do builds it for a failure on `url`.
pub fn url_error(method: &str, url: &Url, cause: Cause) -> Error {
    Error {
        op: url_error_op(method),
        url: strip_password(url),
        cause,
    }
}

/// stripPassword(u).
fn strip_password(u: &Url) -> Vec<u8> {
    match &u.user {
        Some(user) if user.password.is_some() => {
            let mut masked = u.clone();
            masked.user = Some(crate::msgextras::gourl::Userinfo {
                username: user.username.clone(),
                password: Some(b"***".to_vec()),
            });
            // Go replaces the escaped user info by `user:***`.
            masked.string()
        }
        _ => u.string(),
    }
}

/// isDomainOrSubdomain.
fn is_domain_or_subdomain(sub: &[u8], parent: &[u8]) -> bool {
    if sub == parent {
        return true;
    }
    if sub.contains(&b':') || sub.contains(&b'%') {
        return false;
    }
    if !sub.ends_with(parent) || sub.len() <= parent.len() {
        return false;
    }
    sub[sub.len() - parent.len() - 1] == b'.'
}

/// shouldCopyHeaderOnRedirect.
fn should_copy_header_on_redirect(initial: &Url, dest: &Url) -> bool {
    let (Ok(ihost), Ok(dhost)) = (
        idna::punycode_host_port(&initial.hostname()),
        idna::punycode_host_port(&dest.hostname()),
    ) else {
        return false;
    };
    is_domain_or_subdomain(&dhost.to_ascii_lowercase(), &ihost.to_ascii_lowercase())
}

/// refererForURL without an explicit Referer.
fn referer_for_url(last: &Url, new: &Url) -> Option<Vec<u8>> {
    if last.scheme == b"https" && new.scheme == b"http" {
        return None;
    }
    let mut r = last.clone();
    r.user = None;
    Some(r.string())
}

impl Client {
    /// Client.Do.
    pub fn do_(&self, req: Request, ctx: &Ctx) -> Result<Response, Error> {
        self.do_at(req, ctx, Instant::now())
    }

    /// Client.Do called at `start`: the moment its caller made the call,
    /// which may come before this thread runs it (a `spawn_blocking` hop).
    /// Go arms the client's deadline (c.deadline(), client.go:623) in the
    /// caller's own goroutine, microseconds after the caller made its
    /// context, and whether that timer has fired when a request on its
    /// connection fails is what decides the Client.Timeout suffix
    /// (client.go:405-421): the deadline is counted from `start`, not from
    /// when the blocking pool got to it.
    pub fn do_at(&self, req: Request, ctx: &Ctx, start: Instant) -> Result<Response, Error> {
        let client_deadline = self.timeout.map(|t| start + t);
        // setRequestCancel: the client's deadline replaces the context's
        // only when it comes first.
        let deadline = match (ctx.deadline, client_deadline) {
            (Some(c), Some(d)) => Some(c.min(d)),
            (c, d) => c.or(d),
        };
        let tctx = Ctx {
            deadline,
            cancel: ctx.cancel.clone(),
        };
        // With the transport itself as RoundTripper, a context that
        // expires first leaves the client's timer out of it.
        let client_deadline = match (ctx.deadline, client_deadline) {
            (Some(c), Some(d)) if c <= d && !self.wrapped_transport => None,
            (_, d) => d,
        };
        // didTimeout. With the transport itself as RoundTripper it is
        // time.Now().After(deadline) when asked (client.go:374). Around a
        // wrapper it is the timer goroutine's flag (client.go:405-421),
        // set when the client's own deadline arrives. A request that was
        // still waiting for its connection fails the moment its context is
        // done (getConn), so it is asked at the context's deadline: a
        // client timer due later has not fired. Once the request is on a
        // connection Go waits for the connection's reader to stop before
        // it answers, and a client deadline a moment after the context's
        // has nearly always fired by then (Go races itself: about one
        // answer in fifty had no suffix, parity-notes/w9-outbound.md):
        // that is asked when the failure comes back.
        let did_timeout = |cause: &Cause| {
            let Some(d) = client_deadline else {
                return false;
            };
            let now = Instant::now();
            let ended_at = match deadline {
                Some(t) if cause.at_ctx_end && cause.timeout && now >= t => t,
                _ => now,
            };
            ended_at >= d
        };
        let first = req.clone();
        let op = url_error_op(first.method);
        let uerr = |url: Vec<u8>, cause: Cause| Error {
            op: op.clone(),
            url,
            cause,
        };
        let mut req = req;
        let mut made: Vec<Url> = Vec::new();
        let mut include_body = true;
        let mut strip_sensitive = false;
        loop {
            made.push(req.url.clone());
            // send(): the URL's user information becomes Basic credentials
            // unless the request carries its own.
            let mut sent = req.clone();
            if let Some(user) = &req.url.user
                && header_get(&req.header, "Authorization").is_none_or(<[u8]>::is_empty)
            {
                use base64::Engine;
                let mut pair = user.username.clone();
                pair.push(b':');
                pair.extend(user.password.clone().unwrap_or_default());
                sent.header
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("Authorization"));
                sent.header.push((
                    "Authorization".to_string(),
                    format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD.encode(pair)
                    )
                    .into_bytes(),
                ));
            }
            let mut resp = match self.transport.round_trip(&sent, &tctx) {
                Ok(r) => r,
                Err(mut cause) => {
                    if did_timeout(&cause) {
                        cause
                            .text
                            .push_str(" (Client.Timeout exceeded while awaiting headers)");
                        cause.timeout = true;
                    }
                    return Err(uerr(strip_password(&req.url), cause));
                }
            };
            // cancelTimerBody's suffix: a body read that a deadline ends
            // ends at the earlier one, and the client's timer has fired by
            // then only if its deadline is that one.
            resp.body.client_deadline =
                client_deadline.filter(|d| deadline.is_some_and(|t| t >= *d));
            // redirectBehavior.
            let (redirect_method, should_redirect, include_body_on_hop) = match resp.status {
                301..=303 => {
                    let m = if req.method != "GET" && req.method != "HEAD" {
                        "GET"
                    } else {
                        req.method
                    };
                    (m, true, false)
                }
                // Without GetBody a request that had a body is not sent
                // again: the 307/308 itself is the answer.
                307 | 308 => (req.method, first.body.is_none() || first.known_length, true),
                _ => (req.method, false, false),
            };
            if !should_redirect {
                return Ok(resp);
            }
            if !include_body_on_hop {
                include_body = false;
            }
            let loc = resp.get("Location");
            if loc.is_empty() {
                return Ok(resp);
            }
            let Some(u) = req.url.parse_ref(&loc) else {
                return Err(uerr(
                    strip_password(&req.url),
                    Cause::new(format!(
                        "failed to parse Location header {}: invalid URL",
                        crate::social::go_quote(&crate::gojson::go_lossy(&loc))
                    )),
                ));
            };
            if !strip_sensitive
                && first.url.host != u.host
                && !should_copy_header_on_redirect(&first.url, &u)
            {
                strip_sensitive = true;
            }
            // makeHeadersCopier: the first request's headers, less the
            // sensitive ones off-domain and the body's once it is dropped.
            let mut header: Header = Vec::new();
            for (k, v) in &first.header {
                let sensitive = [
                    "Authorization",
                    "Www-Authenticate",
                    "Cookie",
                    "Cookie2",
                    "Proxy-Authorization",
                    "Proxy-Authenticate",
                ]
                .iter()
                .any(|s| k.eq_ignore_ascii_case(s));
                let body = [
                    "Content-Encoding",
                    "Content-Language",
                    "Content-Location",
                    "Content-Type",
                ]
                .iter()
                .any(|s| k.eq_ignore_ascii_case(s));
                if !(sensitive && strip_sensitive) && !(body && !include_body) {
                    header.push((k.clone(), v.clone()));
                }
            }
            let last = made.last().unwrap_or(&req.url);
            let explicit = header_get(&header, "Referer").map(<[u8]>::to_vec);
            // refererForURL answers "" for https to http, and an empty
            // answer leaves an explicit Referer in place.
            if explicit.is_none()
                && let Some(r) = referer_for_url(last, &u)
            {
                header.push(("Referer".to_string(), r));
            }
            // A 307/308 sends the body again through GetBody.
            let body = if include_body && first.known_length {
                first.body.clone()
            } else {
                None
            };
            let next = Request {
                method: redirect_method,
                url: u,
                header,
                known_length: body.is_some(),
                body,
            };
            let checked = match &self.check_redirect {
                Some(f) => f(&next, made.len(), ctx),
                None if made.len() >= 10 => Err(Cause::new("stopped after 10 redirects")),
                None => Ok(()),
            };
            if let Err(Cause {
                tag: Some(USE_LAST_RESPONSE),
                ..
            }) = &checked
            {
                return Ok(resp);
            }
            // The previous body is read a little (2 KiB) so that its
            // connection can be used again, then closed.
            if resp.content_length == -1 || resp.content_length <= 2048 {
                let mut sink = [0u8; 2048];
                let mut left = 2048usize;
                while left > 0 {
                    match std::io::Read::read(&mut resp.body, &mut sink[..left]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => left -= n,
                    }
                }
            }
            drop(resp);
            if let Err(cause) = checked {
                return Err(uerr(loc, cause));
            }
            req = next;
        }
    }
}

#[cfg(all(test, windows))]
mod dup_tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::windows::io::AsRawSocket;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetHandleInformation(handle: usize, flags: *mut u32) -> i32;
    }

    #[test]
    fn a_copied_socket_is_not_inherited() {
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(ln.local_addr().unwrap()).unwrap();
        let (sock, _) = ln.accept().unwrap();
        let mut copy = super::dup(&sock).unwrap();
        let mut flags = u32::MAX;
        // SAFETY: the socket is open and `flags` outlives the call.
        let ok = unsafe { GetHandleInformation(copy.as_raw_socket() as usize, &mut flags) };
        assert_ne!(ok, 0);
        assert_eq!(flags & 1, 0, "HANDLE_FLAG_INHERIT");
        copy.write_all(b"x").unwrap();
        drop((sock, copy));
        let mut got = Vec::new();
        peer.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"x");
    }
}
