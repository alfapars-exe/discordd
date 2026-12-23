//! The Resend HTTP API client as pkg/email/email.go drives resend-go v3.17.0:
//! `POST {RESEND_BASE_URL}emails` with the SDK's headers and a body written
//! by json.Encoder (HTML escapes and a trailing newline), a one-minute client
//! timeout, any 2xx as success and the 409 `invalid_idempotent_request`
//! answer kept apart (idempotencyTransport).
//!
//! RESEND_BASE_URL is read once at start, as resend-go reads it into a
//! package variable (default `https://api.resend.com/`).
//!
//! The request goes through `crate::gohttp`, the port of the net/http client
//! Go's `http.DefaultTransport` gives the SDK: the body chunked (the SDK sets
//! `req.Body` after `http.NewRequest`, so its length is not declared),
//! connections kept alive and pooled, redirects by net/http's rules (301,
//! 302 and 303 become a GET; 307 and 308 are the answer, since the body
//! cannot be sent again), `Accept-Encoding: gzip`, and the proxies of
//! HTTPS_PROXY / HTTP_PROXY / NO_PROXY. HTTP/2 is the one thing Go's
//! transport offers that this one does not (parity-notes/w9-outbound.md).
//!
//! `default_transport()` is Go's DefaultTransport for every client of the
//! server that uses it: this one, LiveKit's RoomService client and the
//! Hetzner client.

use crate::gohttp::{self, Cause, Ctx};
use crate::msgextras::gourl::{self, Url};
use std::io::Read;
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

/// http.DefaultTransport: one per process, its idle connections shared by
/// every client over it (resend-go's and the LiveKit server SDK's).
pub(crate) fn default_transport() -> Arc<gohttp::Transport> {
    static TRANSPORT: OnceLock<Arc<gohttp::Transport>> = OnceLock::new();
    TRANSPORT
        .get_or_init(|| {
            let mut t = gohttp::Transport::new(
                gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
                gohttp::ProxySource::Environment,
                gohttp::roots::system(),
                true,
            );
            t.tls_handshake_timeout = Some(Duration::from_secs(10));
            Arc::new(t)
        })
        .clone()
}

/// `http.Client{Transport: idempotencyTransport{http.DefaultTransport},
/// Timeout: time.Minute}`.
fn http_client() -> gohttp::Client {
    gohttp::Client {
        transport: default_transport(),
        timeout: Some(CLIENT_TIMEOUT),
        check_redirect: None,
        wrapped_transport: true,
    }
}

/// The same client over a transport of its own with a fixed proxy
/// configuration, for tests.
#[cfg(test)]
fn http_client_with(proxy: gohttp::ProxySource) -> gohttp::Client {
    let mut t = gohttp::Transport::new(
        gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
        proxy,
        gohttp::roots::system(),
        true,
    );
    t.tls_handshake_timeout = Some(Duration::from_secs(10));
    gohttp::Client {
        transport: Arc::new(t),
        timeout: Some(CLIENT_TIMEOUT),
        check_redirect: None,
        wrapped_transport: true,
    }
}

/// The configured client: the API key as NewCustomClient trims it.
#[derive(Clone)]
pub struct Client {
    api_key: String,
    /// c.BaseURL.Parse("emails").
    url: Result<Url, String>,
    http: gohttp::Client,
}

/// What json.NewDecoder(body).Decode reads before it returns, as Go 1.27's
/// encoding/json (over jsontext.Decoder) reads it: a 64-byte buffer filled
/// read by read, doubled whenever a read leaves it three quarters full;
/// each byte checked once as it arrives (`godecode::Stream`); reading stops
/// at the first refused byte or where the first value ends, so a body with
/// more behind it is not read to its end and its connection is not kept.
/// The buffer has no bound, as Go's has none.
///
/// The answer: the bytes read, how the value stood, and the error of the
/// read that ended it (a read that returned bytes is not an error yet: the
/// next read returns it, as fetch ignores an error that came with data).
fn decoder_read(body: &mut dyn Read) -> (Vec<u8>, super::godecode::Fed, Option<std::io::Error>) {
    let (buf, fed, err, _) = decoder_read_counted(body);
    (buf, fed, err)
}

/// decoder_read, and how many bytes of buffer it zero-filled: the buffer's
/// length is its capacity, zeroed once as it grows, and `have` is how much
/// of it is filled; each read goes into what is left.
fn decoder_read_counted(
    body: &mut dyn Read,
) -> (Vec<u8>, super::godecode::Fed, Option<std::io::Error>, usize) {
    use super::godecode::{Fed, Stream};
    let mut stream = Stream::default();
    let mut buf: Vec<u8> = Vec::new();
    let mut have = 0usize;
    let mut cap = 64usize;
    let mut zeroed = 0usize;
    loop {
        // fetch: grow when three quarters of the buffer are in use.
        if have >= cap / 4 * 3 {
            cap = cap.saturating_mul(2);
        }
        if buf.len() < cap {
            zeroed = zeroed.saturating_add(cap - buf.len());
            buf.resize(cap, 0);
        }
        let read = loop {
            match body.read(&mut buf[have..cap]) {
                Ok(n) => break Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        match read {
            Ok(0) => {
                buf.truncate(have);
                return (buf, stream.at_eof(), None, zeroed);
            }
            Ok(n) => {
                let fed = stream.feed(&buf[have..have + n]);
                have += n;
                if fed != Fed::More {
                    buf.truncate(have);
                    return (buf, fed, None, zeroed);
                }
            }
            Err(e) => {
                buf.truncate(have);
                return (buf, Fed::More, Some(e), zeroed);
            }
        }
    }
}

/// Emails.SendWithContext under `ctx`, on the calling (blocking) thread,
/// for a call made at `start`.
fn perform(
    http: &gohttp::Client,
    req: gohttp::Request,
    ctx: &Ctx,
    start: Instant,
) -> Result<String, SendError> {
    let mut resp = http
        .do_at(req, ctx, start)
        .map_err(|e| SendError::Failed(e.text()))?;
    let mut replay: Vec<u8> = Vec::new();
    if resp.status == 409 {
        // idempotencyTransport: at most 64 KiB and a byte are read for the
        // sentinel name; what was read is given back to the SDK.
        let mut limited = (&mut resp.body).take(65537);
        if limited.read_to_end(&mut replay).is_err() {
            return Err(SendError::Failed(
                gohttp::url_error(
                    "POST",
                    &resp.url,
                    Cause::new("provider response unavailable"),
                )
                .text(),
            ));
        }
        if replay.len() <= 65536
            && let Some(crate::gojson::Value::Object(m)) = crate::gojson::parse_document(&replay)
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
    let status = resp.status;
    let status_text = resp.status_text.clone();
    let header = resp.header.clone();
    let mut body = std::io::Cursor::new(replay).chain(resp.body);
    if !(200..300).contains(&status) {
        return Err(SendError::Failed(provider_error(
            status,
            &status_text,
            &header,
            &mut body,
        )));
    }
    if status == 204 {
        return Ok(String::new());
    }
    let (payload, fed, read_err) = decoder_read(&mut body);
    // The decoder's error is the send's, in its order: a refused byte among
    // those read, then the read that failed (as it is: a timeout's or a
    // reset's text), then the end of the input.
    if let Some(e) = read_err {
        return Err(SendError::Failed(e.to_string()));
    }
    if let Some(text) = super::godecode::stream_error(&payload, fed) {
        return Err(SendError::Failed(text));
    }
    let (fields, _) = crate::gojson::decode(&payload, &[("id", crate::gojson::Kind::Str)]);
    Ok(fields[0].string())
}

impl Client {
    /// A client with its own connections and the given proxies.
    #[cfg(test)]
    fn for_test(api_key: &str, base_url: &str, proxy: gohttp::ProxySource) -> Client {
        Client {
            http: http_client_with(proxy),
            ..Client::new(api_key, base_url)
        }
    }

    /// One send on the calling thread, under a context ending at `deadline`.
    #[cfg(test)]
    fn send_blocking(
        &self,
        body: String,
        idempotency_key: &str,
        deadline: Option<Instant>,
    ) -> Result<String, SendError> {
        let (req, _) = self.request(body, Some(idempotency_key.to_string()))?;
        let ctx = Ctx {
            deadline,
            cancel: gohttp::Cancel::new(),
        };
        perform(&self.http, req, &ctx, Instant::now())
    }

    /// NewRequestWithOptions: the request and its URL.
    fn request(
        &self,
        body: String,
        idempotency_key: Option<String>,
    ) -> Result<(gohttp::Request, Url), SendError> {
        let url = self.url.clone().map_err(SendError::Failed)?;
        // NewRequest's headers; the transport writes them sorted.
        let mut header: gohttp::Header = vec![
            ("Content-Type".into(), b"application/json".to_vec()),
            ("Accept".into(), b"application/json".to_vec()),
            ("User-Agent".into(), USER_AGENT.as_bytes().to_vec()),
            (
                "Authorization".into(),
                format!("Bearer {}", self.api_key).into_bytes(),
            ),
        ];
        if let Some(k) = idempotency_key.filter(|k| !k.is_empty()) {
            header.push(("Idempotency-Key".into(), k.into_bytes()));
        }
        let req = gohttp::Request {
            method: "POST",
            url: url.clone(),
            header,
            body: Some(body.into_bytes()),
            known_length: false,
        };
        Ok((req, url))
    }

    /// A send whose context was cancelled in flight: net/http's
    /// `Post "<url>": context canceled` (or the URL's parse error, which
    /// fails the send before anything is in flight).
    pub fn canceled_text(&self) -> String {
        match &self.url {
            Ok(url) => gohttp::url_error("POST", url, gohttp::Cause::canceled()).text(),
            Err(e) => e.clone(),
        }
    }

    pub fn new(api_key: &str, base_url: &str) -> Client {
        let url = gourl::parse(base_url.as_bytes())
            .and_then(|base| base.parse_ref(b"emails"))
            .ok_or_else(|| format!("parse {}: invalid URL", crate::social::go_quote(base_url)));
        Client {
            api_key: api_key.trim().trim_matches('\'').to_string(),
            url,
            http: http_client(),
        }
    }

    /// Emails.SendWithContext / SendWithOptions: the provider's email id
    /// ("" when a 2xx carried none, or no body for 204). A `timeout` under
    /// the client's minute is the caller's context deadline.
    pub async fn send(
        &self,
        body: String,
        idempotency_key: Option<String>,
        timeout: Duration,
    ) -> Result<String, SendError> {
        let deadline = (timeout < CLIENT_TIMEOUT).then(|| Instant::now() + timeout);
        self.send_until(body, idempotency_key, deadline).await
    }

    /// The same under a context that ends at `deadline` (None: no deadline
    /// but the client's own timeout).
    pub async fn send_until(
        &self,
        body: String,
        idempotency_key: Option<String>,
        deadline: Option<Instant>,
    ) -> Result<String, SendError> {
        let (req, url) = self.request(body, idempotency_key)?;
        let ctx = Ctx {
            deadline,
            cancel: gohttp::Cancel::new(),
        };
        let http = self.http.clone();
        let job_ctx = ctx.clone();
        // Dropping the send (its caller gave up, a batch timed out, a
        // service stopped) cancels the request, as cancelling the context
        // aborts Go's: the blocking exchange ends at once.
        let _abort = gohttp::CancelOnDrop(ctx.cancel.clone());
        // Go's Do arms the client's minute here, in the caller's goroutine
        // right after the request is built, not when the blocking pool runs
        // the exchange (gohttp::Client::do_at).
        let start = Instant::now();
        let job = tokio::task::spawn_blocking(move || perform(&http, req, &job_ctx, start));
        // The client observes its deadlines itself; this only bounds a step
        // that cannot be interrupted (a name lookup).
        let limit = deadline
            .unwrap_or_else(|| Instant::now() + CLIENT_TIMEOUT)
            .min(Instant::now() + CLIENT_TIMEOUT)
            + Duration::from_secs(2);
        let finished = tokio::time::timeout_at(limit.into(), job).await;
        match finished {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => Err(SendError::Failed(e.to_string())),
            Err(_) => {
                ctx.cancel.cancel();
                Err(SendError::Failed(
                    gohttp::url_error("POST", &url, Cause::deadline()).text(),
                ))
            }
        }
    }
}

/// The first value of a response header (http.Header.Get), or "".
fn header(h: &gohttp::Header, name: &str) -> String {
    h.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| crate::gojson::go_lossy(v))
        .unwrap_or_default()
}

/// resend-go's handleError text for a non-2xx answer: the JSON `message`
/// when the body decodes (Content-Type starting application/json), else
/// resp.Status.
fn provider_error(
    status: u16,
    status_text: &str,
    head: &gohttp::Header,
    body: &mut dyn Read,
) -> String {
    use crate::gojson::{Kind, decode};
    let json = header(head, "content-type").starts_with("application/json");
    let mut message = |spec: &[(&str, Kind)], at: usize| -> String {
        if !json {
            return status_text.to_string();
        }
        // Any decode error, a failed read's included, is resp.Status.
        let (payload, fed, read_err) = decoder_read(body);
        if read_err.is_some() || super::godecode::stream_error(&payload, fed).is_some() {
            return status_text.to_string();
        }
        let (fields, res) = decode(&payload, spec);
        if res.is_err() {
            return status_text.to_string();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gohttp::testwire;

    /// decoder_read zero-fills its buffer once, as it grows, however many
    /// reads fill it: a body that arrives a byte at a time costs no more
    /// than the buffer's final size (Go's fetch reads into the spare room of
    /// its slice).
    #[test]
    fn decoder_read_zeroes_each_byte_once() {
        struct Trickle(Vec<u8>, usize);
        impl Read for Trickle {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.1 >= self.0.len() || out.is_empty() {
                    return Ok(0);
                }
                out[0] = self.0[self.1];
                self.1 += 1;
                Ok(1)
            }
        }
        let body = format!("{{\"id\":\"{}\"}}", "x".repeat(20_000)).into_bytes();
        let (read, fed, err, zeroed) = decoder_read_counted(&mut Trickle(body.clone(), 0));
        assert!(err.is_none());
        assert_ne!(fed, super::super::godecode::Fed::More);
        assert_eq!(read, body);
        // 64 doubled while three quarters full: 32768 for 20012 bytes.
        assert_eq!(zeroed, 32768);
    }

    /// A send whose future is dropped (its caller timed out or stopped)
    /// ends its request: the provider sees the connection close at once,
    /// not when the client's minute is up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_send_ends_its_request() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().expect("accept");
            let mut buf = [0u8; 4096];
            // Read the request, answer nothing, wait for the hang-up.
            loop {
                match c.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = tx.send(Instant::now());
        });
        let client = Client::for_test(
            "re_test",
            &format!("http://127.0.0.1:{port}/"),
            gohttp::ProxySource::None,
        );
        let send = client.send_until("{}".into(), None, None);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), send)
                .await
                .is_err()
        );
        let dropped = Instant::now();
        let closed = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("join")
            .expect("the request was not ended");
        assert!(
            closed.saturating_duration_since(dropped) < Duration::from_secs(2),
            "{:?}",
            closed.saturating_duration_since(dropped)
        );
    }

    /// A send whose caller stops waiting (the caller's context cancelled,
    /// as DiagnosticsHandler.Stop does) ends the exchange in flight: the
    /// provider sees the connection closed, without waiting for any
    /// deadline. A send that completes leaves its connection alone.
    #[tokio::test]
    async fn an_abandoned_send_closes_its_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (got_request, request_seen) = std::sync::mpsc::channel::<()>();
        let (closed_tx, closed) = std::sync::mpsc::channel::<Instant>();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let mut seen = Vec::new();
            loop {
                match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        seen.extend_from_slice(&buf[..n]);
                        if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                            let _ = got_request.send(());
                            // Never answer; wait for the client to go.
                            loop {
                                match sock.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                            }
                            break;
                        }
                    }
                }
            }
            let _ = closed_tx.send(Instant::now());
        });
        let none = gohttp::proxy::Env {
            http_proxy: String::new(),
            https_proxy: String::new(),
            no_proxy: String::new(),
            cgi: false,
        };
        let client = Client::for_test(
            "re_x",
            &format!("http://127.0.0.1:{port}/"),
            gohttp::ProxySource::Fixed(Arc::new(gohttp::proxy::Config::new(&none))),
        );
        let send = tokio::spawn(async move {
            client
                .send_until(
                    "{}".into(),
                    None,
                    Some(Instant::now() + Duration::from_secs(30)),
                )
                .await
        });
        tokio::task::spawn_blocking(move || request_seen.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("join")
            .expect("the request never arrived");
        let dropped_at = Instant::now();
        send.abort();
        let _ = send.await;
        let closed_at =
            tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(10)))
                .await
                .expect("join")
                .expect("the connection stayed open");
        assert!(
            closed_at.duration_since(dropped_at) < Duration::from_secs(2),
            "{:?}",
            closed_at.duration_since(dropped_at)
        );
    }

    /// tools/outbound-vectors.go ctxend "head outlives the context, the
    /// client a moment later, wrapped": the diagnostics e-mail's shape (a
    /// context, then the client's own timer of the same length armed by Do
    /// a moment later, and a provider that takes the request and never
    /// answers). Go races its own timer here and answers with the
    /// Client.Timeout suffix in about 98 runs of 100; the bare text it
    /// gives in the others is what a deadline counted from the hop always
    /// gives, so it is not accepted. Here the blocking pool is busy when
    /// the send is made, so the exchange starts well after the call: the
    /// client's deadline still counts from the call, as Go's does, and the
    /// suffix stays.
    #[test]
    fn a_late_blocking_hop_keeps_the_client_timeout_suffix() {
        let want: Vec<String> = testwire::VECTORS
            .lines()
            .filter(|l| {
                l.starts_with(
                    "ctxend\thead outlives the context, the client a moment later, wrapped\t",
                )
            })
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                String::from_utf8(testwire::unhex(f[2])).expect("utf8")
            })
            .collect();
        assert!(!want.is_empty());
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
                    std::thread::sleep(Duration::from_secs(1));
                });
            }
        });
        let mut client = Client::for_test(
            "re_test",
            &format!("http://127.0.0.1:{port}/"),
            gohttp::ProxySource::None,
        );
        client.http.timeout = Some(Duration::from_millis(300));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        let got = rt.block_on(async move {
            // The one blocking thread is taken for 80 ms.
            let busy =
                tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(80)));
            let deadline = Instant::now() + Duration::from_millis(300);
            let got = client.send_until("{}".into(), None, Some(deadline)).await;
            let _ = busy.await;
            got
        });
        let text = got
            .expect_err("no answer")
            .text()
            .replace(&format!("127.0.0.1:{port}"), "127.0.0.1:PORT");
        assert!(want.contains(&text), "{text:?} not in {want:?}");
        assert!(text.ends_with(" (Client.Timeout exceeded while awaiting headers)"));
    }

    /// One e-mail scenario of tools/outbound-vectors.go as its child
    /// process runs it: SendPreparedCategoryEmail `sends` times, 150 ms
    /// apart, over one client.
    fn run_email(sc: &testwire::Scenario, fakes: &testwire::Fakes) -> Vec<String> {
        let env = gohttp::proxy::Env {
            http_proxy: fakes.sub(&sc.http_proxy),
            https_proxy: fakes.sub(&sc.https_proxy),
            no_proxy: fakes.sub(&sc.no_proxy),
            cgi: false,
        };
        let client = Client::for_test(
            " 're_test_key' ",
            &fakes.sub(&sc.url),
            gohttp::ProxySource::Fixed(Arc::new(gohttp::proxy::Config::new(&env))),
        );
        let mut out = Vec::new();
        for i in 0..sc.sends {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(150));
            }
            let key = if i > 0 {
                format!("key-{i}")
            } else {
                String::new()
            };
            let body = crate::email::request_json(
                "HiChat <noreply@example.test>",
                "user@example.test",
                &format!("S <{i}>"),
                "<p>hi & bye</p>",
                "",
            );
            let deadline =
                (sc.timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(sc.timeout_ms));
            let url = client.url.clone().expect("url");
            out.push(match client.send_blocking(body, &key, deadline) {
                // Sender::send_prepared's check.
                Ok(id) if id.is_empty() => "err category delivery unconfirmed".to_string(),
                Ok(id) => format!("id {id}"),
                // idempotencyTransport's error under Client.Do's url.Error.
                Err(SendError::Immutable) => format!(
                    "err {}",
                    fakes.norm(
                        &gohttp::url_error(
                            "POST",
                            &url,
                            Cause::new("provider rejected immutable email payload")
                        )
                        .text()
                    )
                ),
                Err(SendError::Failed(text)) => format!("err {}", fakes.norm(&text)),
            });
        }
        out
    }

    /// The Resend client against Go's (resend-go over http.DefaultTransport):
    /// every scenario's requests as the provider or the proxy saw them, and
    /// what each send returned.
    ///
    /// One difference is expected and written into the comparison: Go
    /// offers `h2` before `http/1.1` in its TLS hello, this client offers
    /// `http/1.1` only (parity-notes/w9-outbound.md).
    #[test]
    fn email_wire_matches_go() {
        let all = testwire::scenarios("email");
        assert!(all.len() >= 28, "{} email scenarios", all.len());
        let mut failed = Vec::new();
        for sc in &all {
            let fakes = sc.start();
            let got = run_email(sc, &fakes);
            let wire = fakes.finish();
            let want: Vec<(usize, usize, Vec<u8>)> = sc
                .expect
                .iter()
                .map(|(l, c, b)| {
                    let text = String::from_utf8_lossy(b).into_owned();
                    let b = if text.starts_with("sni=") {
                        text.replace("alpn=h2,http/1.1", "alpn=http/1.1")
                            .into_bytes()
                    } else {
                        b.clone()
                    };
                    (*l, *c, b)
                })
                .collect();
            let show = |v: &[(usize, usize, Vec<u8>)]| -> Vec<String> {
                v.iter()
                    .map(|(l, c, b)| format!("{l}/{c} {:?}", String::from_utf8_lossy(b)))
                    .collect()
            };
            if got != sc.results {
                failed.push(format!(
                    "{}: results\n  rust {got:#?}\n  go   {:#?}",
                    sc.name, sc.results
                ));
            }
            if wire != want {
                failed.push(format!(
                    "{}: wire\n  rust {:#?}\n  go   {:#?}",
                    sc.name,
                    show(&wire),
                    show(&want)
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
