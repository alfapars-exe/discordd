//! RTCEngine.validate (server-sdk-go v2.19.0 engine.go, plan-v2 §5.4): after
//! a failed join or resume, `GET <prefix>/rtc/validate?...` with the token,
//! through `http.DefaultClient` (here: a gohttp client shaped like
//! DefaultTransport), under the attempt's 3 s validate context.
//!
//! The result, as Go returns it:
//! - 200: Ok (the engine then reports "could not establish signal
//!   connection" itself);
//! - 401: `unauthorized: <body>`; 503: `unavailable: <body>`; 404: `not
//!   found`; any other status: the body alone;
//! - when reading the body fails, the body is left out: `unauthorized: `,
//!   `unavailable: ` or "" (Go ignores the read error);
//! - a transport failure: the url.Error text, `Get "<url>": <cause>`;
//! - a URL that does not build: the buildURL / "URL was not provided" text.
//!
//! The query is always the join's, even after a failed resume: the engine
//! passes getConnectParams(), whose Reconnect is false (engine.go:969-975),
//! so no `reconnect=1` and no `sid` (signalling.go ConnectQueryParams adds
//! them only when Reconnect is set).

use super::logs;
use crate::gohttp::{self, Cancel, Ctx};
use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// errors.go ErrCannotConnectSignal: what the engine reports when the join
/// or resume failed but validate passed (engine.go:316, 344, 983, 1026).
pub const ERR_CANNOT_CONNECT_SIGNAL: &str = "could not establish signal connection";

/// connection_manager.go:401 getConnectionPlan with no URL: the engine
/// fails before any attempt, so validate is never called.
pub const ERR_ORIGINAL_URL_NOT_SET: &str = "original url not set";

/// The error an attempt reports after its join or resume failed
/// (engine.go:972-984): validate's error, or ErrCannotConnectSignal when
/// validate passes.
pub fn attempt_error(validated: Result<(), ValidateError>) -> ValidateError {
    validated
        .err()
        .unwrap_or_else(|| ValidateError::plain(ERR_CANNOT_CONNECT_SIGNAL))
}

/// The engine's check before any attempt: an empty URL is
/// ERR_ORIGINAL_URL_NOT_SET.
#[allow(dead_code)] // tests: the manager's plan has the check in production
pub fn connection_plan(url_prefix: &str) -> Result<(), ValidateError> {
    if url_prefix.is_empty() {
        return Err(ValidateError::plain(ERR_ORIGINAL_URL_NOT_SET));
    }
    Ok(())
}

/// connection_manager.go cValidateTimeout.
pub const VALIDATE_TIMEOUT: Duration = Duration::from_secs(3);

/// The error validate returns, with what errors.Is would say of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateError {
    pub text: String,
    /// errors.Is(err, context.DeadlineExceeded).
    pub deadline: bool,
    /// errors.Is(err, context.Canceled).
    pub canceled: bool,
}

impl ValidateError {
    fn plain(text: impl Into<String>) -> ValidateError {
        ValidateError {
            text: text.into(),
            deadline: false,
            canceled: false,
        }
    }
}

/// http.DefaultClient: DefaultTransport (proxy from the environment, 30 s
/// dial timeout and keep-alive, 10 s TLS handshake timeout, system roots),
/// no client timeout. One transport per process, as in Go.
pub fn default_client() -> gohttp::Client {
    static TRANSPORT: OnceLock<Arc<gohttp::Transport>> = OnceLock::new();
    let transport = TRANSPORT
        .get_or_init(|| Arc::new(transport(gohttp::ProxySource::Environment)))
        .clone();
    client(transport)
}

fn transport(proxy: gohttp::ProxySource) -> gohttp::Transport {
    let mut t = gohttp::Transport::new(
        gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
        proxy,
        gohttp::roots::system(),
        true,
    );
    t.tls_handshake_timeout = Some(Duration::from_secs(10));
    t
}

fn client(transport: Arc<gohttp::Transport>) -> gohttp::Client {
    gohttp::Client {
        transport,
        timeout: None,
        check_redirect: None,
        wrapped_transport: false,
    }
}

/// validate on the calling thread (gohttp is blocking), after a failed
/// join or resume alike.
pub fn validate_blocking(
    client: &gohttp::Client,
    url_prefix: &str,
    token: &str,
    ctx: &Ctx,
) -> Result<(), ValidateError> {
    let url = super::url::validate_url(url_prefix).map_err(ValidateError::plain)?;
    let url = super::url::parse_url(&url).map_err(ValidateError::plain)?;
    let auth = format!("Bearer {token}");
    // Transport.roundTrip refuses a header value with a control byte other
    // than tab (httpguts.ValidHeaderFieldValue) before dialing; the value
    // is left out of the text.
    if auth.bytes().any(|b| (b < b' ' && b != b'\t') || b == 0x7f) {
        let mut shown = url.clone();
        if let Some(user) = &mut shown.user
            && user.password.is_some()
        {
            // stripPassword
            user.password = Some(b"***".to_vec());
        }
        return Err(ValidateError::plain(format!(
            "Get {}: net/http: invalid header field value for \"Authorization\"",
            crate::social::go_quote(&String::from_utf8_lossy(&shown.string()))
        )));
    }
    let req = gohttp::Request::get(url, &[("Authorization", auth.as_bytes())]);
    let mut resp = client.do_(req, ctx).map_err(|e| {
        let text = e.text();
        logs::error(
            "error getting validation",
            &text,
            &[("httpResponse", "null")],
        );
        ValidateError {
            text,
            deadline: e.cause.timeout && ctx.deadline.is_some_and(|d| Instant::now() >= d),
            canceled: e.cause.canceled,
        }
    })?;
    let mut text = match resp.status {
        200 => {
            logs::info("validate succeeded", &[]);
            return Ok(());
        }
        401 => "unauthorized: ".to_string(),
        404 => {
            logs::error("validation error", "not found", &[]);
            return Err(ValidateError::plain("not found"));
        }
        503 => "unavailable: ".to_string(),
        _ => String::new(),
    };
    let mut body = Vec::new();
    if resp.body.read_to_end(&mut body).is_ok() {
        // DecodeErrorResponse: string(body), bytes kept as they are.
        text.push_str(&crate::gojson::go_lossy(&body));
    }
    // Go writes the whole http.Response, the request's Authorization header
    // with the room token in it included; here only the status.
    let response = format!("{{\"StatusCode\"={}}}", resp.status);
    logs::error("validation error", &text, &[("httpResponse", &response)]);
    Err(ValidateError::plain(text))
}

/// validate as the engine calls it: a 3 s context and the default client,
/// off the async runtime.
pub async fn validate(url_prefix: String, token: String) -> Result<(), ValidateError> {
    let ctx = Ctx {
        deadline: Some(Instant::now() + VALIDATE_TIMEOUT),
        cancel: Cancel::new(),
    };
    tokio::task::spawn_blocking(move || {
        validate_blocking(&default_client(), &url_prefix, &token, &ctx)
    })
    .await
    .unwrap_or_else(|e| Err(ValidateError::plain(format!("validate: {e}"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::lk::proto::tests_support::{VECTORS, text, unhex};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    struct Scenario {
        name: String,
        url: String,
        err: String,
        deadline: bool,
        canceled: bool,
        reply: Vec<u8>,
        close: bool,
        silent: bool,
        heads: Vec<String>,
        token: String,
    }

    fn scenarios() -> Vec<Scenario> {
        let mut out: Vec<Scenario> = Vec::new();
        for l in VECTORS.lines() {
            let f: Vec<&str> = l.split('\t').collect();
            match f[0] {
                "val" => out.push(Scenario {
                    name: f[1].into(),
                    url: text(f[2]),
                    err: text(f[3]),
                    deadline: f[4] == "1",
                    canceled: f[5] == "1",
                    reply: Vec::new(),
                    close: false,
                    silent: false,
                    heads: Vec::new(),
                    token: text(f[6]),
                }),
                "val-reply" => {
                    let s = out.last_mut().unwrap();
                    s.reply = unhex(f[1]);
                    s.close = f[2] == "1";
                    s.silent = f[3] == "1";
                }
                "val-got" => out.last_mut().unwrap().heads.push(text(f[1])),
                _ => {}
            }
        }
        out
    }

    /// Reads one request head; None at EOF.
    fn read_head(r: &mut BufReader<std::net::TcpStream>) -> Option<String> {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).ok()? == 0 {
                return None;
            }
            head.push_str(&line);
            if line == "\r\n" || line == "\n" {
                return Some(head);
            }
        }
    }

    /// The Go tool's fake: records each validate head and answers it with
    /// the scenario's reply (or nothing, or then closes).
    fn serve(
        ln: TcpListener,
        reply: Vec<u8>,
        close: bool,
        silent: bool,
        heads: Arc<Mutex<Vec<String>>>,
    ) {
        std::thread::spawn(move || {
            for c in ln.incoming() {
                let Ok(c) = c else { return };
                let (reply, heads) = (reply.clone(), heads.clone());
                std::thread::spawn(move || {
                    let mut w = gohttp::dup(&c).unwrap();
                    let mut r = BufReader::new(c);
                    while let Some(head) = read_head(&mut r) {
                        if head.starts_with("GET /rtc/validate") {
                            heads.lock().unwrap().push(head);
                            if silent {
                                std::thread::sleep(Duration::from_secs(5));
                                return;
                            }
                            let _ = w.write_all(&reply);
                            if close {
                                return;
                            }
                        } else {
                            let _ =
                                w.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                        }
                    }
                });
            }
        });
    }

    fn mask(s: &str, port: &str) -> String {
        s.replace(port, "PORT")
            .replace(&format!("os={}", super::super::url::goos()), "os=GOOS")
    }

    /// U5: each scenario of tools/lk-signal-vectors.go validateScenarios
    /// (Go's lksdk Room.Join failing and calling engine.validate): the
    /// request head, the error text and its deadline / canceled flags.
    #[test]
    fn validate_like_go() {
        let all = scenarios();
        assert_eq!(all.len(), 17);
        let client = client(Arc::new(transport(gohttp::ProxySource::None)));
        for sc in all {
            let ln = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = ln.local_addr().unwrap().port().to_string();
            let heads = Arc::new(Mutex::new(Vec::new()));
            let mut url = sc.url.replace("PORT", &port);
            let mut closed = String::new();
            if url.contains("CLOSED") {
                let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
                closed = l2.local_addr().unwrap().port().to_string();
                drop(l2);
                url = url.replace("CLOSED", &closed);
            }
            serve(ln, sc.reply.clone(), sc.close, sc.silent, heads.clone());
            let ctx = Ctx {
                deadline: Some(Instant::now() + VALIDATE_TIMEOUT),
                cancel: Cancel::new(),
            };
            // The engine's step before the attempt, then validate.
            let got = connection_plan(&url)
                .and_then(|_| validate_blocking(&client, &url, &sc.token, &ctx));
            let msk = |s: &str| {
                let s = if closed.is_empty() {
                    s.to_string()
                } else {
                    s.replace(&closed, "CLOSED")
                };
                mask(&s, &port)
            };
            match sc.name.as_str() {
                // validate passes; the attempt reports the engine's error.
                "200" => {
                    assert_eq!(got, Ok(()));
                    assert_eq!(attempt_error(got).text, sc.err);
                }
                // The engine stops before validate.
                "empty-url" => assert_eq!(got.unwrap_err().text, sc.err),
                "refused" => {
                    // The OS's text after "connectex:" is localized.
                    let e = got.unwrap_err();
                    let want = &sc.err[..sc.err.find("connectex:").unwrap()];
                    assert!(msk(&e.text).starts_with(want), "{} vs {want}", e.text);
                    assert_eq!((e.deadline, e.canceled), (sc.deadline, sc.canceled));
                }
                _ => {
                    let e = got.unwrap_err();
                    assert_eq!(msk(&e.text), sc.err, "{}", sc.name);
                    assert_eq!(
                        (e.deadline, e.canceled),
                        (sc.deadline, sc.canceled),
                        "{}",
                        sc.name
                    );
                }
            }
            let heads: Vec<String> = heads.lock().unwrap().iter().map(|h| msk(h)).collect();
            assert_eq!(heads, sc.heads, "{}", sc.name);
        }
    }
}
