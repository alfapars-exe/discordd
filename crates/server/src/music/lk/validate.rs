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

use crate::gohttp::{self, Cancel, Ctx};
use crate::msgextras::gourl;
use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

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

/// validate on the calling thread (gohttp is blocking): `reconnect` and
/// `participant_sid` are the resume's query parameters (false and "" for a
/// join).
pub fn validate_blocking(
    client: &gohttp::Client,
    url_prefix: &str,
    token: &str,
    reconnect: bool,
    participant_sid: &str,
    ctx: &Ctx,
) -> Result<(), ValidateError> {
    let url = super::url::validate_url(url_prefix, reconnect, participant_sid)
        .map_err(ValidateError::plain)?;
    let url = gourl::parse(url.as_bytes())
        .ok_or_else(|| ValidateError::plain(format!("parse {url:?}: invalid URL")))?;
    let auth = format!("Bearer {token}");
    let req = gohttp::Request::get(url, &[("Authorization", auth.as_bytes())]);
    let mut resp = client.do_(req, ctx).map_err(|e| ValidateError {
        text: e.text(),
        deadline: e.cause.timeout && ctx.deadline.is_some_and(|d| Instant::now() >= d),
        canceled: e.cause.canceled,
    })?;
    let mut text = match resp.status {
        200 => return Ok(()),
        401 => "unauthorized: ".to_string(),
        404 => return Err(ValidateError::plain("not found")),
        503 => "unavailable: ".to_string(),
        _ => String::new(),
    };
    let mut body = Vec::new();
    if resp.body.read_to_end(&mut body).is_ok() {
        // DecodeErrorResponse: string(body), bytes kept as they are.
        text.push_str(&crate::gojson::go_lossy(&body));
    }
    Err(ValidateError::plain(text))
}

/// validate as the engine calls it: a 3 s context and the default client,
/// off the async runtime.
pub async fn validate(
    url_prefix: String,
    token: String,
    reconnect: bool,
    participant_sid: String,
) -> Result<(), ValidateError> {
    let ctx = Ctx {
        deadline: Some(Instant::now() + VALIDATE_TIMEOUT),
        cancel: Cancel::new(),
    };
    tokio::task::spawn_blocking(move || {
        validate_blocking(
            &default_client(),
            &url_prefix,
            &token,
            reconnect,
            &participant_sid,
            &ctx,
        )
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
                    let mut w = c.try_clone().unwrap();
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
        assert_eq!(all.len(), 16);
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
            let got = validate_blocking(&client, &url, "tok", false, "", &ctx);
            let msk = |s: &str| {
                let s = if closed.is_empty() {
                    s.to_string()
                } else {
                    s.replace(&closed, "CLOSED")
                };
                mask(&s, &port)
            };
            match sc.name.as_str() {
                // The engine's own texts around validate.
                "200" => assert_eq!(got, Ok(()), "{}", sc.name),
                "empty-url" => {
                    assert_eq!(
                        got.unwrap_err().text,
                        super::super::url::ERR_URL_NOT_PROVIDED
                    )
                }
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
