//! The Klipy client against a fake Klipy on 127.0.0.1.
//!
//! tests/klipy_scenarios.json (tools/klipy-scenarios.mjs) lists what the fake
//! answers; tests/klipy_go_golden.json is what Go's handlers answered and
//! sent for the same list (tools/klipy_golden_test.go). The fake speaks TLS
//! with a certificate for api.klipy.com made here and trusted only by the
//! transport under test.
//!
//! What the recording cannot hold is tested below it against peers written
//! here: a peer that stops inside a TLS record or a handshake, proxies of
//! every kind, and what happens to connections nobody is using.

use super::*;
use crate::uploads::gif;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Deserialize;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Condvar;
use std::sync::atomic::AtomicBool;

const USER: &str = "11111111-2222-3333-4444-555555555555";

#[derive(Deserialize)]
struct Part {
    t: Option<String>,
    b64: Option<String>,
    rep: Option<String>,
    #[serde(default)]
    n: usize,
    #[serde(default)]
    pause: u64,
}

#[derive(Deserialize)]
struct Reply {
    parts: Vec<Part>,
    after: String,
    #[serde(default)]
    late: Vec<Part>,
}

/// What the fake does on a connection: a write, or a wait.
#[derive(Clone)]
enum Step {
    Send(Vec<u8>),
    Wait(Duration),
}

/// The parts as writes: one, or one for each stretch between two pauses.
fn steps(parts: &[Part]) -> Vec<Step> {
    use base64::Engine;
    let mut steps = Vec::new();
    let mut out = Vec::new();
    for p in parts {
        if p.pause > 0 {
            steps.push(Step::Send(std::mem::take(&mut out)));
            steps.push(Step::Wait(Duration::from_millis(p.pause)));
        } else if let Some(t) = &p.t {
            out.extend_from_slice(t.as_bytes());
        } else if let Some(b) = &p.b64 {
            out.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(b)
                    .expect("base64"),
            );
        } else if let Some(r) = &p.rep {
            out.extend(r.repeat(p.n).into_bytes());
        }
    }
    steps.push(Step::Send(out));
    steps
}

/// One answer of the fake: the reply, what it writes after it in a write of
/// its own, and what it does with the connection then.
#[derive(Clone)]
struct Canned {
    reply: Vec<Step>,
    late: Vec<Step>,
    after: String,
}

impl Reply {
    fn canned(&self) -> Canned {
        Canned {
            reply: steps(&self.parts),
            late: if self.late.is_empty() {
                Vec::new()
            } else {
                steps(&self.late)
            },
            after: self.after.clone(),
        }
    }
}

#[derive(Deserialize)]
struct Call {
    route: String,
    query: String,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    key: String,
    calls: Vec<Call>,
    replies: Vec<Reply>,
    /// Go does not always dial the same number of connections here.
    #[serde(default)]
    varies: bool,
}

#[derive(Deserialize)]
struct ScenarioFile {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize, Debug, PartialEq, Eq, Clone)]
struct Seen {
    conn: usize,
    head: String,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
struct Answer {
    status: u16,
    body: String,
    seconds: u64,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
struct Record {
    name: String,
    answers: Vec<Answer>,
    dials: Vec<String>,
    upstream: Vec<Seen>,
    logs: Vec<String>,
}

#[derive(Deserialize)]
struct GoldenFile {
    records: Vec<Record>,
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

/// A self-signed Ed25519 certificate for `host` and its key.
fn identity(host: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let mut pkcs8 = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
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

struct Certs {
    server: Arc<rustls::ServerConfig>,
    roots: rustls::RootCertStore,
    cert: CertificateDer<'static>,
}

fn tls() -> Certs {
    tls_for(HOST, true)
}

/// A server's side of TLS as `host`, offering HTTP/1.1 or no protocol.
fn tls_for(host: &str, alpn: bool) -> Certs {
    let (cert, key) = identity(host);
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .expect("server config");
    if alpn {
        server.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).expect("root");
    Certs {
        server: Arc::new(server),
        roots,
        cert,
    }
}

/// The fake Klipy: every request gets the next reply; with none left the
/// connection is closed.
struct Fake {
    addr: SocketAddr,
    state: Arc<FakeState>,
}

struct FakeState {
    config: Arc<rustls::ServerConfig>,
    replies: Mutex<VecDeque<Canned>>,
    seen: Mutex<Vec<Seen>>,
    done: Mutex<bool>,
    done_signal: Condvar,
    stop: AtomicBool,
}

impl Fake {
    fn start(config: Arc<rustls::ServerConfig>, replies: Vec<Canned>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let state = Arc::new(FakeState {
            config,
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
            done: Mutex::new(false),
            done_signal: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let accepting = state.clone();
        std::thread::spawn(move || {
            let mut index = 0;
            while !accepting.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        let state = accepting.clone();
                        let conn = index;
                        index += 1;
                        std::thread::spawn(move || state.serve(tcp, conn));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        Fake { addr, state }
    }

    fn finish(&self) -> Vec<Seen> {
        *self.state.done.lock().expect("done") = true;
        self.state.done_signal.notify_all();
        self.state.stop.store(true, Ordering::SeqCst);
        self.state.seen.lock().expect("seen").clone()
    }
}

impl FakeState {
    fn serve(&self, tcp: TcpStream, conn: usize) {
        let _ = tcp.set_nonblocking(false);
        let _ = tcp.set_nodelay(true);
        let Ok(session) = rustls::ServerConnection::new(self.config.clone()) else {
            return;
        };
        let mut tls = rustls::StreamOwned::new(session, tcp);
        self.talk(&mut tls, conn);
        tls.conn.send_close_notify();
        let _ = tls.conn.write_tls(&mut tls.sock);
    }

    fn talk<S: Read + Write>(&self, tls: &mut S, conn: usize) {
        loop {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match tls.read(&mut byte) {
                    Ok(1) => head.push(byte[0]),
                    _ => return,
                }
            }
            self.seen.lock().expect("seen").push(Seen {
                conn,
                head: gojson::go_lossy(&head),
            });
            let Some(canned) = self.replies.lock().expect("replies").pop_front() else {
                return;
            };
            for step in canned.reply.iter().chain(&canned.late) {
                match step {
                    Step::Wait(time) => std::thread::sleep(*time),
                    Step::Send(bytes) => {
                        if tls.write_all(bytes).is_err() || tls.flush().is_err() {
                            return;
                        }
                    }
                }
            }
            match canned.after.as_str() {
                "keep" => {}
                "stall" => {
                    let mut done = self.done.lock().expect("done");
                    while !*done {
                        done = self.done_signal.wait(done).expect("done");
                    }
                    return;
                }
                _ => return,
            }
        }
    }
}

async fn call(transport: &Arc<Transport>, key: &str, route: &str, query: &str) -> Answer {
    let route = if route == "search" {
        gif::Route::Search
    } else {
        gif::Route::Trending
    };
    let start = Instant::now();
    let query = (!query.is_empty()).then_some(query);
    let response = gif::respond(transport, key, route, query, Some(USER)).await;
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    Answer {
        status,
        body: gojson::go_lossy(&body),
        seconds: start.elapsed().as_secs_f64().round() as u64,
    }
}

/// Waits until the transport has put away or closed every connection.
async fn settled(transport: &Arc<Transport>) {
    while transport.busy.load(Ordering::SeqCst) != 0 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn replay(scenario: &Scenario, tls: Arc<Certs>) -> Record {
    let replies = scenario.replies.iter().map(Reply::canned).collect();
    let fake = Fake::start(tls.server.clone(), replies);
    let transport = Arc::new(Transport::new(
        tls.roots.clone(),
        Route::Fixed {
            addr: fake.addr,
            proxy: None,
        },
    ));
    let mut answers = Vec::new();
    for c in &scenario.calls {
        answers.push(call(&transport, &scenario.key, &c.route, &c.query).await);
        // As the Go recording: time for a closed connection to be noticed.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    settled(&transport).await;
    let upstream = fake.finish();
    let dials = transport.dials.lock().expect("dials").clone();
    let logs = transport.logged.lock().expect("logged").clone();
    transport.close_idle();
    Record {
        name: scenario.name.clone(),
        answers,
        dials,
        upstream,
        logs,
    }
}

/// The two differ in nothing but how long an answer took, and Rust was at
/// most one whole second slower on each answer: the rounding of a duration
/// measured on a loaded machine. Faster, or two seconds slower, is a
/// difference.
fn only_slower(got: &Record, want: &Record, varies: bool) -> bool {
    let timeless = |r: &Record| -> Vec<(u16, String)> {
        r.answers
            .iter()
            .map(|a| (a.status, a.body.clone()))
            .collect()
    };
    let heads = |r: &Record| -> Vec<String> { r.upstream.iter().map(|s| s.head.clone()).collect() };
    let close =
        got.answers.len() == want.answers.len()
            && got.answers.iter().zip(&want.answers).all(|(g, w)| {
                g.seconds == w.seconds || w.seconds.checked_add(1) == Some(g.seconds)
            });
    close
        && timeless(got) == timeless(want)
        && got.logs == want.logs
        && heads(got) == heads(want)
        && (varies || (got.dials == want.dials && got.upstream == want.upstream))
}

/// A replay that differs only in time is retried when every answer took the
/// same whole seconds as Go's or one more, never for more than that.
#[test]
fn a_retry_forgives_one_second_at_most() {
    let record = |seconds: &[u64]| Record {
        name: "x".into(),
        answers: seconds
            .iter()
            .map(|&seconds| Answer {
                status: 502,
                body: "b".into(),
                seconds,
            })
            .collect(),
        dials: Vec::new(),
        upstream: Vec::new(),
        logs: Vec::new(),
    };
    assert!(only_slower(&record(&[1]), &record(&[0]), false));
    assert!(only_slower(&record(&[11, 0]), &record(&[10, 0]), false));
    assert!(!only_slower(&record(&[12]), &record(&[10]), false));
    assert!(!only_slower(&record(&[0]), &record(&[1]), false));
    assert!(!only_slower(&record(&[1]), &record(&[1, 1]), false));
}

/// What is compared where Go's own runs differ in the connections they use.
fn steady(record: &Record) -> (&[Answer], Vec<&str>, &[String]) {
    (
        &record.answers,
        record.upstream.iter().map(|s| s.head.as_str()).collect(),
        &record.logs,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_and_requests_match_the_go_recording() {
    let scenarios: ScenarioFile =
        serde_json::from_str(include_str!("../../tests/klipy_scenarios.json")).expect("scenarios");
    let golden: GoldenFile =
        serde_json::from_str(include_str!("../../tests/klipy_go_golden.json")).expect("golden");
    assert_eq!(scenarios.scenarios.len(), golden.records.len());
    let only = std::env::var("KLIPY_ONLY").ok();
    let tls = Arc::new(tls());
    let gate = Arc::new(tokio::sync::Semaphore::new(24));
    let mut running = Vec::new();
    for (scenario, want) in scenarios.scenarios.into_iter().zip(golden.records) {
        assert_eq!(scenario.name, want.name);
        if only
            .as_ref()
            .is_some_and(|o| !scenario.name.contains(o.as_str()))
        {
            continue;
        }
        let scenario = Arc::new(scenario);
        let (tls, gate, again) = (tls.clone(), gate.clone(), scenario.clone());
        running.push((
            want,
            again,
            tokio::spawn(async move {
                let _permit = gate.acquire().await.expect("gate");
                replay(&scenario, tls).await
            }),
        ));
    }
    let total = running.len();
    let mut differing = Vec::new();
    let mut slow = Vec::new();
    let same = |got: &Record, want: &Record, varies: bool| {
        if varies {
            steady(got) == steady(want)
        } else {
            got == want
        }
    };
    for (want, scenario, task) in running {
        let got = task.await.expect("scenario");
        if same(&got, &want, scenario.varies) {
            continue;
        }
        // The durations are whole seconds measured while 24 scenarios and
        // the other tests run: on a loaded machine an answer can take half
        // a second. A run whose answers are each the same or one second
        // slower, and differ in nothing else, is made again with no other
        // scenario beside it, and that run is the one compared.
        if only_slower(&got, &want, scenario.varies) {
            slow.push((want, scenario));
        } else {
            differing.push(format!(
                "--- {}\n go:   {want:?}\n rust: {got:?}",
                want.name
            ));
        }
    }
    for (want, scenario) in slow {
        let got = replay(&scenario, tls.clone()).await;
        if !same(&got, &want, scenario.varies) {
            differing.push(format!(
                "--- {}\n go:   {want:?}\n rust: {got:?}",
                want.name
            ));
        }
    }
    assert!(
        differing.is_empty(),
        "{} of {total} scenarios differ from Go:\n{}",
        differing.len(),
        differing.join("\n")
    );
}

const PAGE: &str = r#"{"result":true,"data":{"data":[{"id":1,"title":"t","file":{"md":{"gif":{"url":"u","width":2,"height":3}}}}],"has_next":true}}"#;

fn canned(reply: &str, after: &str) -> Canned {
    Canned {
        reply: vec![Step::Send(reply.as_bytes().to_vec())],
        late: Vec::new(),
        after: after.to_string(),
    }
}

fn ok(body: &str) -> Canned {
    canned(
        &format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
        "keep",
    )
}

/// HTTPS_PROXY: the CONNECT request is Go's, and the exchange runs through
/// the tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tunnels_through_a_proxy_as_go_does() {
    let tls = tls();
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE)]);
    let target = fake.addr;
    let proxy = TcpListener::bind("127.0.0.1:0").expect("bind");
    let proxy_addr = proxy.local_addr().expect("addr");
    let (head_tx, head_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut client, _) = proxy.accept().expect("accept");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if !matches!(client.read(&mut byte), Ok(1)) {
                return;
            }
            head.push(byte[0]);
        }
        head_tx.send(head).expect("head");
        client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .expect("reply");
        let mut upstream = TcpStream::connect(target).expect("connect");
        let (mut client_in, mut upstream_in) = (
            crate::gohttp::dup(&client).expect("clone"),
            crate::gohttp::dup(&upstream).expect("clone"),
        );
        std::thread::spawn(move || std::io::copy(&mut client_in, &mut upstream));
        let _ = std::io::copy(&mut upstream_in, &mut client);
    });
    let transport = Arc::new(Transport::new(
        tls.roots.clone(),
        Route::Fixed {
            addr: proxy_addr,
            proxy: Some(format!("http://{proxy_addr}")),
        },
    ));
    let answer = call(&transport, "KEY", "trending", "").await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(
        String::from_utf8(head_rx.recv().expect("head")).expect("utf8"),
        "CONNECT api.klipy.com:443 HTTP/1.1\r\nHost: api.klipy.com:443\r\nUser-Agent: Go-http-client/1.1\r\n\r\n"
    );
    settled(&transport).await;
    fake.finish();
}

/// A proxy that refuses the tunnel fails the call without a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_tunnel_is_a_502() {
    let tls = tls();
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE)]);
    let proxy = TcpListener::bind("127.0.0.1:0").expect("bind");
    let proxy_addr = proxy.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut client, _) = proxy.accept().expect("accept");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && matches!(client.read(&mut byte), Ok(1)) {
            head.push(byte[0]);
        }
        let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
    });
    let transport = Arc::new(Transport::new(
        tls.roots.clone(),
        Route::Fixed {
            addr: proxy_addr,
            proxy: Some(format!("http://{proxy_addr}")),
        },
    ));
    let answer = call(&transport, "KEY", "search", "q=cat").await;
    assert_eq!(answer.status, 502);
    assert_eq!(
        answer.body,
        "{\"success\":false,\"error\":\"failed to search GIFs\"}\n"
    );
    settled(&transport).await;
    assert!(fake.finish().is_empty());
}

/// A certificate the transport does not trust fails the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_untrusted_certificate_is_a_502() {
    let (server, client) = (tls(), tls());
    let fake = Fake::start(server.server.clone(), vec![ok(PAGE)]);
    let transport = Arc::new(Transport::new(
        client.roots.clone(),
        Route::Fixed {
            addr: fake.addr,
            proxy: None,
        },
    ));
    let answer = call(&transport, "KEY", "trending", "").await;
    assert_eq!(answer.status, 502);
    assert_eq!(
        answer.body,
        "{\"success\":false,\"error\":\"failed to fetch trending GIFs\"}\n"
    );
    settled(&transport).await;
    assert!(fake.finish().is_empty());
}

fn verdict(body: &[u8], ended: bool) -> &'static str {
    let mut document = Document::new();
    document.bytes.extend_from_slice(body);
    match document.advance(ended) {
        Verdict::Pending => "pending",
        Verdict::Fail => "fail",
        Verdict::Value(end) if end == body.len() => "value",
        Verdict::Value(_) => "value, then more",
    }
}

/// json.Decoder: an object is complete at its bracket, a syntax error is an
/// error at once, anything else waits for more.
#[test]
fn the_decoder_stops_where_go_stops() {
    assert_eq!(verdict(b"{\"a\":[1,{\"b\":\"}\"}]}", false), "value");
    assert_eq!(verdict(b" \n{} trailing", false), "value, then more");
    assert_eq!(verdict(b"{\"a\":1", false), "pending");
    assert_eq!(verdict(b"{\"a\":1", true), "fail");
    assert_eq!(verdict(b"{\"a\":tru", false), "pending");
    assert_eq!(verdict(b"{\"a\":trx", false), "fail");
    assert_eq!(verdict(b"{\"a\" 1", false), "fail");
    assert_eq!(verdict(b"{\"a\":01", false), "fail");
    assert_eq!(verdict(b"{\"a\":1.", false), "pending");
    assert_eq!(verdict(b"{\"a\":1.e", false), "fail");
    assert_eq!(verdict(b"{\"a\":\"\\u12g", false), "fail");
    assert_eq!(verdict(b"{\"a\":\"\x01", false), "fail");
    assert_eq!(verdict(b"{,", false), "fail");
    assert_eq!(verdict(b"[1,]", false), "fail");
    assert_eq!(verdict(b"[]", false), "value");
    // Top-level scalars: read to their end, then no good to the handler.
    assert_eq!(verdict(b"12", false), "pending");
    assert_eq!(verdict(b"12 ", false), "fail");
    assert_eq!(verdict(b"\"x\"", false), "pending");
    assert_eq!(verdict(b"null", true), "fail");
    assert_eq!(verdict(b"   ", false), "pending");
    assert_eq!(verdict(b"", true), "fail");
    assert_eq!(verdict(b"x", false), "fail");
    let deep = "[".repeat(MAX_DEPTH + 1);
    assert_eq!(verdict(deep.as_bytes(), false), "fail");
    assert_eq!(verdict(&deep.as_bytes()[1..], false), "pending");
}

fn head(text: &str) -> Head {
    parse_head(text.as_bytes(), false).expect("head")
}

fn framing(text: &str) -> Result<String, String> {
    let t = transfer(&head(text))?;
    Ok(format!(
        "{:?} close={} length={}",
        match t.framing {
            Framing::None => "none".to_string(),
            Framing::Length(n) => format!("length {n}"),
            Framing::Chunked(_) => "chunked".to_string(),
            Framing::UntilClose => "until close".to_string(),
        },
        t.close,
        t.content_length
    ))
}

/// readTransfer: how a response's body is delimited and whether the
/// connection outlives it.
#[test]
fn bodies_are_framed_as_go_frames_them() {
    let f = |t: &str| framing(t).expect("framing");
    assert_eq!(
        f("HTTP/1.1 200 OK\r\nContent-Length: 5"),
        "\"length 5\" close=false length=5"
    );
    assert_eq!(f("HTTP/1.1 200 OK"), "\"until close\" close=true length=-1");
    assert_eq!(
        f("HTTP/1.1 204 No Content\r\nContent-Length: 5"),
        "\"none\" close=false length=0"
    );
    assert_eq!(
        f("HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\nContent-Length: 5"),
        "\"chunked\" close=false length=-1"
    );
    assert_eq!(
        f("HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive"),
        "\"until close\" close=true length=-1"
    );
    assert_eq!(
        f("HTTP/1.0 200 OK\r\nContent-Length: 2\r\nConnection: Keep-Alive"),
        "\"length 2\" close=false length=2"
    );
    assert_eq!(
        f("HTTP/1.0 200 OK\r\nContent-Length: 2"),
        "\"length 2\" close=true length=2"
    );
    assert_eq!(
        f("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: x, Close"),
        "\"length 2\" close=true length=2"
    );
    assert_eq!(
        f("HTTP/1.1 200 OK\r\nContent-Length: 7\r\nContent-Length:  7 "),
        "\"length 7\" close=false length=7"
    );
    for bad in [
        "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nContent-Length: 8",
        "HTTP/1.1 200 OK\r\nContent-Length: +7",
        "HTTP/1.1 200 OK\r\nContent-Length:",
        "HTTP/1.1 200 OK\r\nContent-Length: 9223372036854775808",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
        // fixTrailer: names a trailer may not have.
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X, content-length",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: Trailer",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X\r\nTrailer: transfer-encoding",
    ] {
        assert!(framing(bad).is_err(), "{bad}");
    }
    // ... which only counts with chunking.
    assert!(framing("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X, Y").is_ok());
    assert!(framing("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTrailer: Content-Length, X").is_ok());
}

/// ReadResponse and ReadMIMEHeader.
#[test]
fn heads_parse_as_go_parses_them() {
    let h = head("HTTP/1.1  200  OK\r\ncontent-TYPE:  a\r\n b\r\nX y: 1\nLocation: /x");
    assert_eq!((h.status, h.major, h.minor), (200, 1, 1));
    assert_eq!(h.get("Content-Type"), "a b");
    assert_eq!(h.get("X y"), "1");
    assert_eq!(h.get("Location"), "/x");
    assert_eq!(head("HTTP/2.0 404").status, 404);
    for bad in [
        "HTTP/1.1",
        "HTTP/1.1 20 OK",
        "HTTP/1.1 2000 OK",
        "HTTP/1.1 -20 OK",
        "HTTP/11.1 200 OK",
        "http/1.1 200 OK",
        "HTTP/1.1 200 OK\r\n Folded: 1",
        "HTTP/1.1 200 OK\r\nNoColon",
        "HTTP/1.1 200 OK\r\n: empty",
        "HTTP/1.1 200 OK\r\nBad(Key: 1",
        "HTTP/1.1 200 OK\r\nA: b\x01",
    ] {
        assert!(parse_head(bad.as_bytes(), false).is_err(), "{bad}");
    }
    // Lines still arriving: only what is certain is judged.
    assert!(parse_head(b"HTTP/1.1 200 OK\r\nA: b\x01", true).is_ok());
    assert!(parse_head(b"HTTP/1.1 200 OK\r\nA: b\x01\r\nB: c", true).is_err());
    assert!(parse_head(b"HTTP/1.1 200 OK\r\nNoColon", true).is_err());
    assert!(parse_head(b"HTTP/1.1 20 OK", true).is_err());
}

fn dechunk(wire: &[u8]) -> (String, &'static str) {
    let mut chunked = Chunked {
        state: ChunkState::Size,
        excess: 0,
    };
    let (mut buf, mut out) = (wire.to_vec(), Vec::new());
    let flow = match take_chunked(&mut chunked, &mut buf, &mut out, usize::MAX) {
        Flow::More => "more",
        Flow::Full => "full",
        Flow::End => "end",
        Flow::Broken => "broken",
    };
    (String::from_utf8_lossy(&out).into_owned(), flow)
}

/// internal.chunkedReader and the trailer after it.
#[test]
fn chunks_decode_as_go_decodes_them() {
    assert_eq!(dechunk(b"3\r\nabc\r\n0\r\n\r\n"), ("abc".into(), "end"));
    assert_eq!(
        dechunk(b"3;x=y\r\nabc\r\n00 \t\r\nA: b\r\n\r\n"),
        ("abc".into(), "end")
    );
    assert_eq!(dechunk(b"3\r\nabc\r\n0\r\n"), ("abc".into(), "more"));
    assert_eq!(dechunk(b"3\r\nab"), ("ab".into(), "more"));
    assert_eq!(dechunk(b"3\nabc\r\n0\r\n\r\n"), (String::new(), "broken"));
    assert_eq!(dechunk(b"3\r\nabcX\r\n0\r\n\r\n"), ("abc".into(), "broken"));
    assert_eq!(dechunk(b"g\r\n"), (String::new(), "broken"));
    assert_eq!(dechunk(b"\r\n"), (String::new(), "broken"));
    assert_eq!(dechunk(b"11111111111111111\r\n"), (String::new(), "broken"));
    assert_eq!(
        dechunk(b"0\r\nBad Trailer\r\n\r\n"),
        (String::new(), "broken")
    );
    // Too much framing for the data it carries.
    let mut noisy = Vec::new();
    for _ in 0..40 {
        noisy.extend_from_slice(format!("1;{}\r\nx\r\n", "e".repeat(500)).as_bytes());
    }
    assert_eq!(dechunk(&noisy).1, "broken");
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).expect("gzip");
    encoder.finish().expect("gzip")
}

/// What is given out while the bytes arrive, what the end adds, whether
/// the stream is sound, and whether it stops between members.
fn gunzip(wire: &[u8]) -> (String, String, bool, bool) {
    let mut gz = Gunzip::new();
    let mut ok = true;
    // Fed in small pieces, as it arrives.
    for piece in wire.chunks(7) {
        if gz.feed(piece).is_err() {
            ok = false;
            break;
        }
    }
    let early = String::from_utf8_lossy(&gz.ready).into_owned();
    gz.ready.clear();
    let boundary = gz.at_boundary();
    gz.finish();
    (
        early,
        String::from_utf8_lossy(&gz.ready).into_owned(),
        ok,
        boundary,
    )
}

/// compress/gzip.Reader: members one after another, each checked; the end
/// of a member is given out with what follows it.
#[test]
fn gzip_inflates_as_go_inflates_it() {
    let one = gzip(b"hello ");
    let two = gzip(b"world");
    let s = String::from;
    assert_eq!(gunzip(&one), (s(""), s("hello "), true, true));
    assert_eq!(
        gunzip(&[one.clone(), two].concat()),
        (s("hello "), s("world"), true, true)
    );
    // Cut inside the trailer: the data is there, the end is not clean.
    assert_eq!(
        gunzip(&one[..one.len() - 3]),
        (s(""), s("hello "), true, false)
    );
    // A wrong checksum.
    let mut bad = one.clone();
    let at = bad.len() - 8;
    bad[at] ^= 1;
    assert_eq!(gunzip(&bad), (s(""), s("hello "), false, false));
    // Not gzip, and text after a member.
    assert!(!gunzip(b"{\"result\":true}").2);
    assert_eq!(
        gunzip(&[one, b"plain text".to_vec()].concat()),
        (s(""), s("hello "), false, false)
    );
    // A long member comes out a window at a time.
    let (early, late, ok, _) = gunzip(&gzip(&vec![b'a'; 2 * WINDOW + 5]));
    assert_eq!((early.len(), late.len(), ok), (2 * WINDOW, 5, true));
}

/// Decoder.refill: the sizes of the reads the body is asked for.
#[test]
fn the_decoder_asks_as_go_asks() {
    let mut document = Document::new();
    let mut asked = Vec::new();
    for _ in 0..5 {
        let want = document.want();
        asked.push(want);
        document.bytes.resize(document.bytes.len() + want, b' ');
    }
    assert_eq!(asked, [512, 1024, 2048, 4096, 8192]);
    // A short read leaves room: no growth until under 512 are free.
    let mut document = Document::new();
    document.want();
    document.bytes.resize(10, b' ');
    assert_eq!(document.want(), 1526);
    // The 1 MiB LimitReader caps the last reads. The buffer is filled the
    // way reads fill it (never past what was asked), so its length stays
    // within the capacity, as in Go.
    let mut document = Document::new();
    loop {
        let want = document.want();
        if document.bytes.len() + want >= BODY_LIMIT {
            assert_eq!(want, BODY_LIMIT - document.bytes.len());
            document.bytes.resize(BODY_LIMIT - 3, b' ');
            break;
        }
        document.bytes.resize(document.bytes.len() + want, b' ');
    }
    assert_eq!(document.want(), 3);
    document.bytes.resize(BODY_LIMIT, b' ');
    assert_eq!(document.want(), 0);
}

fn page(json: &str) -> Result<Page, String> {
    page_of(json.as_bytes())
}

/// encoding/json into klipyAPIResponse, then the handler's mapping.
#[test]
fn pages_decode_as_go_decodes_them() {
    let (results, has_next) = page(PAGE).expect("page");
    assert!(has_next);
    assert_eq!(
        results,
        vec![GifResult {
            id: "1".into(),
            title: "t".into(),
            preview_url: "u".into(),
            url: "u".into(),
            width: 2,
            height: 3,
        }]
    );
    assert_eq!(
        page("{\"result\":false}"),
        Err("klipy returned result=false".into())
    );
    assert_eq!(page("null"), Err("klipy returned result=false".into()));
    assert_eq!(
        page("{\"result\":1}"),
        Err("klipy response decode failed".into())
    );
    assert_eq!(page("[]"), Err("klipy response decode failed".into()));
    // Keys match without regard to case; null leaves a value alone.
    assert_eq!(
        page("{\"RESULT\":true,\"result\":null,\"Data\":{\"HAS_NEXT\":true,\"data\":null}}"),
        Ok((Vec::new(), true))
    );
    // A second array reuses the elements of the first: what the shorter
    // one leaves unset is still there.
    let merged = page(
        r#"{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"m"}},"xs":{"gif":{"url":"x"}}}}],
            "DATA":[{"id":2,"file":{"md":{"gif":{"width":9}},"xs":{"gif":null}}}]}}"#,
    )
    .expect("page");
    assert_eq!(
        merged.0,
        vec![GifResult {
            id: "2".into(),
            title: "a".into(),
            preview_url: "m".into(),
            url: "m".into(),
            width: 9,
            height: 0,
        }]
    );
    // Items without a GIF are left out; sm stands in for md and xs.
    let (results, _) = page(
        r#"{"result":true,"data":{"data":[{"id":1,"file":{"hd":{"webp":{"url":"w"}}}},
            {"id":-3,"file":{"sm":{"gif":{"url":"s","width":5}},"hd":{"gif":{"url":"h"}}}}]}}"#,
    )
    .expect("page");
    assert_eq!(
        results,
        vec![GifResult {
            id: "-3".into(),
            title: String::new(),
            preview_url: "s".into(),
            url: "s".into(),
            width: 0,
            height: 0,
        }]
    );
    for bad in [
        r#"{"result":true,"data":{"data":[{"id":1.5}]}}"#,
        r#"{"result":true,"data":{"data":[{"id":"1"}]}}"#,
        r#"{"result":true,"data":{"data":{}}}"#,
        r#"{"result":true,"data":[]}"#,
        r#"{"result":true,"data":{"data":[{"file":{"md":{"gif":"u"}}}]}}"#,
        r#"{"result":true,"data":{"has_next":"yes"}}"#,
    ] {
        assert_eq!(
            page(bad),
            Err("klipy response decode failed".into()),
            "{bad}"
        );
    }
}

/// The request Go's transport writes.
#[test]
fn the_request_is_gos() {
    let url =
        gourl::parse(b"https://api.klipy.com/api/v1/K/gifs/search?q=a+b&page=1#frag").expect("url");
    assert_eq!(
        String::from_utf8(request_bytes(&url, None)).expect("utf8"),
        "GET /api/v1/K/gifs/search?q=a+b&page=1 HTTP/1.1\r\nHost: api.klipy.com\r\nUser-Agent: Go-http-client/1.1\r\nAccept-Encoding: gzip\r\n\r\n"
    );
    let url = gourl::parse(b"https://user:pass@api.klipy.com/x").expect("url");
    assert_eq!(
        String::from_utf8(request_bytes(&url, Some(b"https://api.klipy.com/y"))).expect("utf8"),
        "GET /x HTTP/1.1\r\nHost: api.klipy.com\r\nUser-Agent: Go-http-client/1.1\r\nAuthorization: Basic dXNlcjpwYXNz\r\nReferer: https://api.klipy.com/y\r\nAccept-Encoding: gzip\r\n\r\n"
    );
}

// ---------------------------------------------------------------- peers
// What follows is not in the Go recording: Go's fake cannot stop inside a
// TLS record, and the recording runs without a proxy.

/// Listens on 127.0.0.1; every connection goes to `serve` on a thread of
/// its own, with its number.
fn listen(serve: impl Fn(TcpStream, usize) + Send + Sync + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        for (index, tcp) in listener.incoming().enumerate() {
            let Ok(tcp) = tcp else { return };
            let _ = tcp.set_nodelay(true);
            let serve = serve.clone();
            std::thread::spawn(move || serve(tcp, index));
        }
    });
    addr
}

/// How long a peer that has stopped talking keeps its connection: past the
/// end of any test here.
const HOLD: Duration = Duration::from_secs(14);

fn read_head(from: &mut impl Read) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if !matches!(from.read(&mut byte), Ok(1)) {
            return None;
        }
        head.push(byte[0]);
    }
    Some(head)
}

/// Writes `bytes` one at a time, `every` apart, until `HOLD` has passed.
fn drip(to: &mut impl Write, bytes: &[u8], every: Duration) {
    let start = Instant::now();
    for byte in bytes {
        if start.elapsed() > HOLD || to.write_all(&[*byte]).is_err() || to.flush().is_err() {
            return;
        }
        std::thread::sleep(every);
    }
    std::thread::sleep(HOLD.saturating_sub(start.elapsed()));
}

/// A TLS server driven by hand, so that a test chooses which bytes reach
/// the socket.
struct Peer {
    tcp: TcpStream,
    session: rustls::ServerConnection,
}

impl Peer {
    fn new(tcp: TcpStream, config: &Arc<rustls::ServerConfig>) -> Peer {
        Peer {
            tcp,
            session: rustls::ServerConnection::new(config.clone()).expect("session"),
        }
    }

    /// What the session has to send, not sent.
    fn pending(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while self.session.wants_write() {
            if self.session.write_tls(&mut out).is_err() {
                break;
            }
        }
        out
    }

    /// The server's answer to the client's hello, not sent.
    fn flight(&mut self) -> Vec<u8> {
        while !self.session.wants_write() {
            if self.session.read_tls(&mut self.tcp).unwrap_or(0) == 0 {
                break;
            }
            let _ = self.session.process_new_packets();
        }
        self.pending()
    }

    fn handshake(&mut self) -> bool {
        while self.session.is_handshaking() {
            if self.session.complete_io(&mut self.tcp).is_err() {
                return false;
            }
        }
        true
    }

    /// Finishes the handshake and reads a request head.
    fn request(&mut self) -> Option<Vec<u8>> {
        if !self.handshake() {
            return None;
        }
        read_head(&mut rustls::Stream::new(&mut self.session, &mut self.tcp))
    }

    /// `plain` as TLS records, not sent.
    fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        self.session.writer().write_all(plain).expect("plain");
        self.pending()
    }
}

/// A CONNECT proxy's work once it has the request: `reply`, then bytes
/// both ways between the client and `target`.
fn relay(mut client: TcpStream, target: SocketAddr, reply: &[u8]) {
    if client.write_all(reply).is_err() {
        return;
    }
    let Ok(mut upstream) = TcpStream::connect(target) else {
        return;
    };
    let (Ok(mut client_in), Ok(mut upstream_in)) =
        (crate::gohttp::dup(&client), crate::gohttp::dup(&upstream))
    else {
        return;
    };
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut client_in, &mut upstream);
        let _ = upstream.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut upstream_in, &mut client);
    let _ = client.shutdown(std::net::Shutdown::Write);
}

const TUNNEL_OPEN: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";

fn via(roots: &rustls::RootCertStore, addr: SocketAddr, proxy: Option<&str>) -> Arc<Transport> {
    Arc::new(Transport::new(
        roots.clone(),
        Route::Fixed {
            addr,
            proxy: proxy.map(str::to_string),
        },
    ))
}

/// A trending call: its status, and how long it took.
async fn timed(transport: &Arc<Transport>) -> (u16, Duration) {
    let start = Instant::now();
    let response = gif::respond(transport, "KEY", gif::Route::Trending, None, Some(USER)).await;
    (response.status().as_u16(), start.elapsed())
}

fn idle_count(transport: &Transport) -> usize {
    transport.pool.lock().expect("pool").idle.len()
}

/// Waits, for at most `limit`, until `ready` holds.
async fn eventually(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > limit {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

type Serve = Box<dyn Fn(TcpStream, usize) + Send + Sync>;

/// Client.Timeout ends the exchange 10 seconds after it began, whatever the
/// peer is doing at that moment: saying nothing, stopped inside a TLS record
/// or a handshake, or sending a byte now and then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_timeout_cuts_the_call_wherever_the_peer_stops() {
    let klipy = Arc::new(tls());
    let proxy_tls = Arc::new(tls_for("proxy.test", false));
    let mut roots = klipy.roots.clone();
    roots.add(proxy_tls.cert.clone()).expect("root");
    let every = Duration::from_millis(100);
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: 4000\r\n\r\n{{\"result\":true,\"data\":{{\"data\":[{}",
        " ".repeat(3000)
    );
    let http = Some("http://proxy.test:3128");
    let socks = Some("socks5://proxy.test");
    let https = Some("https://proxy.test");
    let (k1, k2, k3, k4, k5) = (
        klipy.clone(),
        klipy.clone(),
        klipy.clone(),
        klipy.clone(),
        klipy.clone(),
    );
    let (a3, a4) = (answer.clone(), answer.clone());
    let p1 = proxy_tls.clone();
    // The name, the proxy, whether the dial's own limit (the 10 second TLS
    // handshake) ends its work with the call, and the peer.
    let cases: Vec<(&str, Option<&str>, bool, Serve)> = vec![
        (
            "silent after the TCP handshake",
            None,
            true,
            Box::new(|tcp, _| {
                std::thread::sleep(HOLD);
                drop(tcp);
            }),
        ),
        (
            "stopped inside its ServerHello",
            None,
            true,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &k1.server);
                let flight = peer.flight();
                let _ = peer.tcp.write_all(&flight[..20]);
                std::thread::sleep(HOLD);
            }),
        ),
        (
            "its handshake a byte at a time",
            None,
            true,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &k2.server);
                let flight = peer.flight();
                drip(&mut peer.tcp, &flight, every);
            }),
        ),
        (
            "stopped inside a record of the answer",
            None,
            true,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &k3.server);
                if peer.request().is_none() {
                    return;
                }
                let sealed = peer.seal(a3.as_bytes());
                let _ = peer.tcp.write_all(&sealed[..sealed.len() - 10]);
                std::thread::sleep(HOLD);
            }),
        ),
        (
            "a record of the answer a byte at a time",
            None,
            true,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &k4.server);
                if peer.request().is_none() {
                    return;
                }
                let sealed = peer.seal(a4.as_bytes());
                drip(&mut peer.tcp, &sealed, every);
            }),
        ),
        (
            "the body a record at a time",
            None,
            true,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &k5.server);
                if peer.request().is_none() {
                    return;
                }
                let start = Instant::now();
                let mut next: &[u8] =
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4000\r\n\r\n{\"result\":true,\"data\":[";
                while start.elapsed() < HOLD {
                    let sealed = peer.seal(next);
                    if peer.tcp.write_all(&sealed).is_err() {
                        return;
                    }
                    next = b" ";
                    std::thread::sleep(every);
                }
            }),
        ),
        (
            "stopped inside its CONNECT reply",
            http,
            false,
            Box::new(|mut tcp, _| {
                if read_head(&mut tcp).is_some() {
                    let _ = tcp.write_all(b"HTTP/1.1 200 Connec");
                    std::thread::sleep(HOLD);
                }
            }),
        ),
        (
            "its CONNECT reply a byte at a time",
            http,
            false,
            Box::new(move |mut tcp, _| {
                if read_head(&mut tcp).is_some() {
                    let reply = format!("HTTP/1.1 200 OK\r\nX-Pad: {}\r\n\r\n", "p".repeat(400));
                    drip(&mut tcp, reply.as_bytes(), every);
                }
            }),
        ),
        (
            "silent once the tunnel is open",
            http,
            true,
            Box::new(|mut tcp, _| {
                if read_head(&mut tcp).is_some() {
                    let _ = tcp.write_all(TUNNEL_OPEN);
                    std::thread::sleep(HOLD);
                }
            }),
        ),
        (
            "a SOCKS5 proxy that says nothing",
            socks,
            false,
            Box::new(|tcp, _| {
                std::thread::sleep(HOLD);
                drop(tcp);
            }),
        ),
        (
            "stopped inside its SOCKS5 answer",
            socks,
            false,
            Box::new(|mut tcp, _| {
                let mut hello = [0u8; 3];
                if tcp.read_exact(&mut hello).is_ok() {
                    let _ = tcp.write_all(&[5]);
                    std::thread::sleep(HOLD);
                }
            }),
        ),
        (
            "an https proxy that says nothing",
            https,
            true,
            Box::new(|tcp, _| {
                std::thread::sleep(HOLD);
                drop(tcp);
            }),
        ),
        (
            "an https proxy stopped inside its CONNECT reply",
            https,
            false,
            Box::new(move |tcp, _| {
                let mut peer = Peer::new(tcp, &p1.server);
                if peer.request().is_none() {
                    return;
                }
                let sealed = peer.seal(b"HTTP/1.1 200 Connec");
                let _ = peer.tcp.write_all(&sealed);
                std::thread::sleep(HOLD);
            }),
        ),
    ];
    let mut running = Vec::new();
    for (name, proxy, ends, serve) in cases {
        let transport = via(&roots, listen(serve), proxy);
        running.push((
            name,
            ends,
            transport.clone(),
            tokio::spawn(async move { timed(&transport).await }),
        ));
    }
    let mut wrong = Vec::new();
    for (name, ends, transport, task) in running {
        let (status, took) = task.await.expect("call");
        let seconds = took.as_secs_f64();
        if status != 502 || !(9.9..=11.0).contains(&seconds) {
            wrong.push(format!("{name}: {status} after {seconds:.2} s"));
        }
        // Nothing is left working for a call that has ended, but a dial
        // under a longer limit of its own (a CONNECT exchange has a minute).
        if ends
            && !eventually(Duration::from_secs(3), || {
                transport.busy.load(Ordering::SeqCst) == 0
            })
            .await
        {
            wrong.push(format!("{name}: still at work after the call"));
        }
        assert_eq!(idle_count(&transport), 0, "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Go does not stop a dial when its request gives up: the connection it
/// makes is kept, and the next request uses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dial_that_outlives_its_request_serves_the_next() {
    let tls = tls();
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE)]);
    let target = fake.addr;
    let tunnels = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = tunnels.clone();
    let proxy = listen(move |mut client, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        if read_head(&mut client).is_some() {
            std::thread::sleep(Duration::from_millis(10_400));
            relay(client, target, TUNNEL_OPEN);
        }
    });
    let transport = via(&tls.roots, proxy, Some("http://proxy.test:3128"));
    let (status, took) = timed(&transport).await;
    assert_eq!(status, 502);
    assert!(took < Duration::from_millis(10_350), "{took:?}");
    assert_eq!(idle_count(&transport), 0);
    settled(&transport).await;
    assert_eq!(idle_count(&transport), 1);
    let answer = call(&transport, "KEY", "trending", "").await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    settled(&transport).await;
    assert_eq!(transport.dials.lock().expect("dials").len(), 1);
    assert_eq!(tunnels.load(Ordering::SeqCst), 1);
    let seen = fake.finish();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].conn, 0);
}

/// A runtime whose one blocking thread is taken until the returned sender
/// is dropped.
fn starved() -> (tokio::runtime::Runtime, std::sync::mpsc::Sender<()>) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (taken, taking) = std::sync::mpsc::channel::<()>();
    runtime.spawn_blocking(move || {
        let _ = taken.send(());
        let _ = held.recv();
    });
    taking.recv().expect("blocking thread");
    (runtime, release)
}

/// A call holds no thread: with the blocking pool exhausted, forty calls
/// that each wait 300 ms for Klipy all answer, and together, as forty
/// goroutines would.
#[test]
fn calls_need_no_blocking_thread() {
    let (runtime, release) = starved();
    runtime.block_on(async {
        let tls = tls();
        let slow = Canned {
            reply: vec![
                Step::Wait(Duration::from_millis(300)),
                ok(PAGE).reply.remove(0),
            ],
            late: Vec::new(),
            after: "keep".to_string(),
        };
        let fake = Fake::start(tls.server.clone(), vec![slow; 40]);
        let transport = via(&tls.roots, fake.addr, None);
        let start = Instant::now();
        let calls: Vec<_> = (0..40)
            .map(|_| {
                let transport = transport.clone();
                tokio::spawn(async move { call(&transport, "KEY", "trending", "").await.status })
            })
            .collect();
        for task in calls {
            let status = tokio::time::timeout(Duration::from_secs(8), task)
                .await
                .expect("a call waited for a thread")
                .expect("call");
            assert_eq!(status, 200);
        }
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "{:?}",
            start.elapsed()
        );
        settled(&transport).await;
        assert_eq!(fake.finish().len(), 40);
        // http.DefaultMaxIdleConnsPerHost.
        assert_eq!(idle_count(&transport), 2);
    });
    drop(release);
}

/// Lookups of one name share one question to the resolver, as Go's
/// resolver shares them, and a caller stops waiting at its own deadline.
#[test]
fn lookups_of_a_name_share_one_question() {
    use std::sync::atomic::Ordering::SeqCst;
    let (runtime, release) = starved();
    runtime.block_on(async {
        let before = net::LOOKUPS_STARTED.load(SeqCst);
        // The resolver cannot run yet: the first caller gives up in time.
        let start = Instant::now();
        let early = net::lookup("localhost", 443, start + Duration::from_millis(200)).await;
        assert_eq!(early, Err("lookup localhost: i/o timeout".to_string()));
        assert!(start.elapsed() < Duration::from_millis(1500));
        let waiting: Vec<_> = (0..30)
            .map(|_| {
                tokio::spawn(net::lookup(
                    "localhost",
                    443,
                    Instant::now() + Duration::from_secs(20),
                ))
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(net::LOOKUPS_STARTED.load(SeqCst) - before, 1);
        drop(release);
        for task in waiting {
            let addrs = task.await.expect("lookup").expect("addresses");
            assert!(
                addrs
                    .iter()
                    .all(|a| a.ip().is_loopback() && a.port() == 443)
            );
        }
        assert_eq!(net::LOOKUPS_STARTED.load(SeqCst) - before, 1);
        // A literal address is not looked up.
        let literal = net::lookup("192.0.2.7", 8443, Instant::now()).await;
        assert_eq!(literal, Ok(vec!["192.0.2.7:8443".parse().expect("addr")]));
    });
}

/// A document nested as deep as encoding/json allows is decoded on a small
/// stack: values no field takes are stepped over, not descended into.
#[test]
fn a_deeply_nested_document_needs_no_stack() {
    let depth = MAX_DEPTH - 8;
    let deep_arrays = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let deep_objects = format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    let good = [
        r#"{"result":true,"junk":"#,
        &deep_arrays,
        r#","data":{"data":[{"id":1,"deep":"#,
        &deep_objects,
        r#","file":{"md":{"gif":{"url":"u","other":"#,
        &deep_arrays,
        r#"}}}}],"has_next":true}}"#,
    ]
    .concat();
    // A field of the wrong type fails the decode however deep its value.
    let bad = [r#"{"result":"#, &deep_arrays, r#","data":null}"#].concat();
    let worst = [
        r#"{"data":{"data":[{"file":{"md":{"gif":{"url":"#,
        &deep_objects,
        r#"}}}}]}}"#,
    ]
    .concat();
    let decode = |body: String| {
        std::thread::Builder::new()
            .stack_size(64 << 10)
            .spawn(move || {
                let mut document = Document::new();
                document.bytes.extend_from_slice(body.as_bytes());
                match document.advance(true) {
                    Verdict::Value(end) => page_of(&document.bytes[..end]),
                    _ => Err("not a value".to_string()),
                }
            })
            .expect("thread")
            .join()
            .expect("the decode overflowed its stack")
    };
    let (results, has_next) = decode(good).expect("page");
    assert!(has_next);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].url, "u");
    assert_eq!(decode(bad), Err("klipy response decode failed".into()));
    assert_eq!(decode(worst), Err("klipy response decode failed".into()));
}

const UNASKED: &str = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n";
const UNASKED_LINE: &str = "Unsolicited response received on idle HTTP channel starting with \"HTTP/1.1 400 Bad Request\\r\\nContent-Length: 0\\r\\n\\r\\n\"; err=<nil>";

/// What the fake writes 150 ms after its reply, and what it does then.
fn then(reply: Canned, text: &str, after: &str) -> Canned {
    Canned {
        late: vec![
            Step::Wait(Duration::from_millis(150)),
            Step::Send(text.as_bytes().to_vec()),
        ],
        after: after.to_string(),
        ..reply
    }
}

/// The transport watches a connection nobody is using: what the server
/// writes on it is logged as net/http logs it and the connection is closed,
/// with no request needed to find out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_on_an_idle_connection_are_logged_and_close_it() {
    let tls = tls();
    let fake = Fake::start(
        tls.server.clone(),
        vec![then(ok(PAGE), UNASKED, "keep"), ok(PAGE)],
    );
    let transport = via(&tls.roots, fake.addr, None);
    assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
    settled(&transport).await;
    assert_eq!(idle_count(&transport), 1);
    assert!(transport.logged.lock().expect("logged").is_empty());
    let logged = || !transport.logged.lock().expect("logged").is_empty();
    assert!(eventually(Duration::from_secs(3), logged).await);
    assert_eq!(idle_count(&transport), 0);
    assert_eq!(
        *transport.logged.lock().expect("logged"),
        vec![UNASKED_LINE.to_string()]
    );
    assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
    settled(&transport).await;
    assert_eq!(transport.dials.lock().expect("dials").len(), 2);
    let seen = fake.finish();
    assert_eq!(seen.iter().map(|s| s.conn).collect::<Vec<_>>(), [0, 1]);
}

/// An answer with bytes after it, on a connection the pool has no room
/// for: tryPutIdleConn refuses it (errTooManyIdleHost) before the read loop
/// would look at it, so it is closed and nothing is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_the_pool_cannot_keep_is_closed_unlogged() {
    let tls = tls();
    let late = Canned {
        reply: vec![
            Step::Wait(Duration::from_millis(400)),
            Step::Send(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{PAGE}{UNASKED}",
                    PAGE.len()
                )
                .into_bytes(),
            ),
        ],
        late: Vec::new(),
        after: "keep".into(),
    };
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE), ok(PAGE), late]);
    let transport = via(&tls.roots, fake.addr, None);
    let (a, b, c) = tokio::join!(
        call(&transport, "KEY", "trending", ""),
        call(&transport, "KEY", "trending", "page=2"),
        call(&transport, "KEY", "trending", "page=3"),
    );
    assert_eq!((a.status, b.status, c.status), (200, 200, 200));
    settled(&transport).await;
    assert_eq!(idle_count(&transport), MAX_IDLE);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(transport.logged.lock().expect("logged").is_empty());
    assert_eq!(idle_count(&transport), MAX_IDLE);
    fake.finish();
}

/// A 408 on an idle connection is the server giving it up: closed, not
/// logged (is408Message).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_408_on_an_idle_connection_closes_it_quietly() {
    let tls = tls();
    let timeout = "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n";
    let fake = Fake::start(tls.server.clone(), vec![then(ok(PAGE), timeout, "keep")]);
    let transport = via(&tls.roots, fake.addr, None);
    assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
    settled(&transport).await;
    assert_eq!(idle_count(&transport), 1);
    assert!(eventually(Duration::from_secs(3), || idle_count(&transport) == 0).await);
    assert!(transport.logged.lock().expect("logged").is_empty());
    fake.finish();
}

/// An idle connection the server closes leaves the pool when it is closed,
/// not when the next request finds it dead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_connection_the_server_closes_is_dropped_at_once() {
    let tls = tls();
    let fake = Fake::start(
        tls.server.clone(),
        vec![then(ok(PAGE), "", "close"), ok(PAGE)],
    );
    let transport = via(&tls.roots, fake.addr, None);
    assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
    settled(&transport).await;
    assert_eq!(idle_count(&transport), 1);
    assert!(eventually(Duration::from_secs(3), || idle_count(&transport) == 0).await);
    assert!(transport.logged.lock().expect("logged").is_empty());
    assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
    settled(&transport).await;
    assert_eq!(transport.dials.lock().expect("dials").len(), 2);
    assert_eq!(fake.finish().len(), 2);
}

/// The line as pkg/logx records it, and what it shows of the bytes.
#[test]
fn the_unsolicited_line_is_gos() {
    assert_eq!(
        unsolicited_line(UNASKED.as_bytes()).as_deref(),
        Some(UNASKED_LINE)
    );
    assert_eq!(
        stdlog_record(UNASKED_LINE),
        format!("INFO {UNASKED_LINE} via_stdlog=true")
    );
    // is408Message looks at twelve bytes.
    assert_eq!(unsolicited_line(b"HTTP/1.1 408"), None);
    assert_eq!(
        unsolicited_line(b"HTTP/1.0 408 Request Timeout\r\n\r\n"),
        None
    );
    assert!(unsolicited_line(b"HTTP/1.1 40").is_some());
    assert!(unsolicited_line(b"HTTP/2.0 408 x").is_some());
    // %q of bytes: what is not UTF-8 is shown byte by byte.
    assert_eq!(
        unsolicited_line(b"\xff\x00a\"\\\xc3\xa9\xe2\x80").expect("line"),
        "Unsolicited response received on idle HTTP channel starting with \"\\xff\\x00a\\\"\\\\\u{e9}\\xe2\\x80\"; err=<nil>"
    );
    // Only what the connection's 4096-byte reader can hold is shown.
    let long = unsolicited_line(&[b'z'; 6000]).expect("line");
    assert_eq!(long.matches('z').count(), LINE_BUFFER);
    // The record: secrets masked as everywhere, the message 1024 bytes at most.
    let record = stdlog_record(&long);
    assert_eq!(
        record.len(),
        "INFO ".len() + 1024 + " via_stdlog=true".len()
    );
    let secret = unsolicited_line(b"HTTP/1.1 400 Bad\r\nX: token=abc&x=1\r\n\r\n").expect("line");
    assert!(secret.contains("token=abc"));
    let record = stdlog_record(&secret);
    assert!(record.contains("token=***&x=1"), "{record}");
    assert!(!record.contains("abc"), "{record}");
}

/// What the client writes after its hello to a peer that answers it with
/// `reply`, until the connection ends.
fn after_hello(reply: &'static [u8]) -> (SocketAddr, std::thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().expect("accept");
        tcp.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        // The ClientHello record: its header, then its length.
        let mut head = [0u8; 5];
        tcp.read_exact(&mut head).expect("hello");
        let mut hello = vec![0u8; usize::from(u16::from_be_bytes([head[3], head[4]]))];
        tcp.read_exact(&mut hello).expect("hello");
        tcp.write_all(reply).expect("reply");
        let mut after = Vec::new();
        let mut buf = [0u8; 64];
        while let Ok(n) = tcp.read(&mut buf) {
            if n == 0 {
                break;
            }
            after.extend_from_slice(&buf[..n]);
        }
        after
    });
    (addr, seen)
}

/// A first record of type 0x80 (an SSLv2 hello) gets crypto/tls's
/// protocol_version alert; a peer whose first bytes are no TLS record at
/// all gets nothing (conn.go:645-648, :664-670).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_record_of_type_0x80_gets_gos_alert() {
    let tls = tls();
    for (reply, want) in [
        (
            [0x80u8, 0x03, 0x01, 0x00, 0x10].as_slice(),
            [0x15u8, 0x03, 0x01, 0x00, 0x02, 0x02, 0x46].as_slice(),
        ),
        (
            b"HTTP/1.1 400 Bad Request\r\n\r\n".as_slice(),
            [].as_slice(),
        ),
    ] {
        let (addr, seen) = after_hello(reply);
        let (status, _) = timed(&via(&tls.roots, addr, None)).await;
        assert_eq!(status, 502);
        let after = tokio::task::spawn_blocking(move || seen.join().expect("peer"))
            .await
            .expect("join");
        assert_eq!(after, want, "{reply:?}");
    }
}

/// crypto/tls on the default transport has no session cache: every
/// connection makes a full handshake, and so does this client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_tls_session_is_resumed() {
    let tls = tls();
    let closing = canned(
        &format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{PAGE}",
            PAGE.len()
        ),
        "close",
    );
    let fake = Fake::start(
        tls.server.clone(),
        vec![closing.clone(), closing.clone(), closing],
    );
    let transport = via(&tls.roots, fake.addr, None);
    for _ in 0..3 {
        assert_eq!(call(&transport, "KEY", "trending", "").await.status, 200);
        settled(&transport).await;
    }
    assert_eq!(
        *transport.resumed.lock().expect("resumed"),
        [false, false, false]
    );
    assert_eq!(fake.finish().len(), 3);
}

/// Credentials in the proxy URL go out as Proxy-Authorization, where Go
/// writes it; what the proxy sends in the same write after its reply is
/// thrown away with the reader that read the reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_credentials_go_out_with_the_connect() {
    let tls = tls();
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE)]);
    let target = fake.addr;
    let (head_tx, head_rx) = std::sync::mpsc::channel();
    let head_tx = Mutex::new(head_tx);
    let proxy = listen(move |mut client, _| {
        if let Some(head) = read_head(&mut client) {
            let _ = head_tx.lock().expect("head").send(head);
            relay(
                client,
                target,
                b"HTTP/1.1 200 OK\r\nX-Proxy: yes\r\n\r\nleft in the reader",
            );
        }
    });
    let transport = via(
        &tls.roots,
        proxy,
        Some("http://parity%20user:p%40ss@proxy.test:3128"),
    );
    let answer = call(&transport, "KEY", "trending", "").await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(
        String::from_utf8(head_rx.recv().expect("head")).expect("utf8"),
        "CONNECT api.klipy.com:443 HTTP/1.1\r\nHost: api.klipy.com:443\r\nUser-Agent: Go-http-client/1.1\r\nProxy-Authorization: Basic cGFyaXR5IHVzZXI6cEBzcw==\r\n\r\n"
    );
    assert_eq!(
        *transport.dials.lock().expect("dials"),
        ["proxy.test:3128".to_string()]
    );
    settled(&transport).await;
    fake.finish();
}

/// What a proxy may answer to CONNECT: only a 200 opens the tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_200_opens_the_tunnel() {
    use net::probe::tunnel;
    assert_eq!(tunnel(TUNNEL_OPEN).await, Ok(()));
    assert_eq!(tunnel(b"HTTP/1.0 200 OK\nServer: x\n\n").await, Ok(()));
    assert_eq!(
        tunnel(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n").await,
        Err("proxy refused CONNECT: 407".to_string())
    );
    assert_eq!(
        tunnel(b"HTTP/1.1 202 Accepted\r\n\r\n").await,
        Err("proxy refused CONNECT: 202".to_string())
    );
    assert!(
        tunnel(b"HTTP/1.1 200 OK\r\nNo Colon Here\r\n\r\n")
            .await
            .is_err()
    );
    assert!(tunnel(b"SSH-2.0-nope\r\n\r\n").await.is_err());
    assert!(tunnel(b"\r\n\r\n").await.is_err());
    assert!(tunnel(b"HTTP/1.1 200 OK\r\n").await.is_err());
    assert!(tunnel(b"").await.is_err());
}

/// The SOCKS5 handshake net/http makes for a `socks5://` proxy: the
/// target by name, and the user name and password of the URL offered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_socks5_handshake_is_gos() {
    use net::probe::socks;
    let mut connect = vec![5, 1, 0, 3, 13];
    connect.extend_from_slice(b"api.klipy.com");
    connect.extend_from_slice(&[0x01, 0xbb]);
    let granted = vec![5, 0, 0, 1, 127, 0, 0, 1, 0x1f, 0x90];

    let (sent, out) = socks(None, vec![vec![5, 0], granted.clone()]).await;
    assert_eq!(out, Ok(()));
    assert_eq!(sent, [vec![5, 1, 0], connect.clone()]);

    let user = Some((&b"me"[..], &b"secret"[..]));
    let mut login = vec![1, 2];
    login.extend_from_slice(b"me");
    login.push(6);
    login.extend_from_slice(b"secret");
    let (sent, out) = socks(user, vec![vec![5, 2], vec![1, 0], granted.clone()]).await;
    assert_eq!(out, Ok(()));
    assert_eq!(sent, [vec![5, 2, 0, 2], login.clone(), connect.clone()]);
    // The proxy may ask for no login after all.
    let (sent, out) = socks(user, vec![vec![5, 0], granted.clone()]).await;
    assert_eq!(out, Ok(()));
    assert_eq!(sent, [vec![5, 2, 0, 2], connect.clone()]);
    // A bound address given as a name or as IPv6.
    let mut named = vec![5, 0, 0, 3, 4];
    named.extend_from_slice(b"host");
    named.extend_from_slice(&[0, 80]);
    assert_eq!(socks(None, vec![vec![5, 0], named]).await.1, Ok(()));
    let mut v6 = vec![5, 0, 0, 4];
    v6.extend_from_slice(&[0; 18]);
    assert_eq!(socks(None, vec![vec![5, 0], v6]).await.1, Ok(()));

    for (replies, want) in [
        (vec![vec![4, 0]], "unexpected protocol version 4"),
        (vec![vec![5, 0xff]], "no acceptable authentication methods"),
        (
            vec![vec![5, 0], vec![5, 5, 0, 1, 0, 0, 0, 0, 0, 0]],
            "unknown error 5",
        ),
        (
            vec![vec![5, 0], vec![5, 0, 1, 1, 0, 0, 0, 0, 0, 0]],
            "non-zero reserved field",
        ),
        (
            vec![vec![5, 0], vec![5, 0, 0, 9, 0, 0, 0, 0, 0, 0]],
            "unknown address type 9",
        ),
        (
            vec![vec![5, 0], vec![4, 0, 0, 1, 0, 0, 0, 0, 0, 0]],
            "unexpected protocol version 4",
        ),
    ] {
        assert_eq!(socks(None, replies).await.1, Err(want.to_string()));
    }
    for (replies, want) in [
        (vec![vec![5, 1]], "unsupported authentication method 1"),
        (
            vec![vec![5, 2], vec![2, 0]],
            "invalid username/password version",
        ),
        (
            vec![vec![5, 2], vec![1, 1]],
            "username/password authentication failed",
        ),
    ] {
        assert_eq!(socks(user, replies).await.1, Err(want.to_string()));
    }
    let nobody = Some((&b""[..], &b"x"[..]));
    assert_eq!(
        socks(nobody, vec![vec![5, 2]]).await.1,
        Err("invalid username/password".to_string())
    );
}

/// A call through a SOCKS5 proxy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tunnels_through_a_socks5_proxy() {
    let tls = tls();
    let fake = Fake::start(tls.server.clone(), vec![ok(PAGE)]);
    let target = fake.addr;
    let proxy = listen(move |mut client, _| {
        let mut hello = [0u8; 3];
        if client.read_exact(&mut hello).is_err() || client.write_all(&[5, 0]).is_err() {
            return;
        }
        let mut request = [0u8; 5 + 13 + 2];
        if client.read_exact(&mut request).is_err() {
            return;
        }
        relay(client, target, &[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]);
    });
    for scheme in ["socks5", "socks5h"] {
        let transport = via(&tls.roots, proxy, Some(&format!("{scheme}://proxy.test")));
        let answer = call(&transport, "KEY", "trending", "").await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert_eq!(
            *transport.dials.lock().expect("dials"),
            ["proxy.test:1080".to_string()]
        );
        settled(&transport).await;
        transport.close_idle();
        fake.state
            .replies
            .lock()
            .expect("replies")
            .push_back(ok(PAGE));
    }
    assert_eq!(fake.finish().len(), 2);
}

/// A call through an `https://` proxy: TLS to the proxy under its own
/// name and without a protocol offered, the CONNECT inside it, then TLS
/// with Klipy inside the tunnel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tunnels_through_an_https_proxy() {
    let klipy = tls();
    let outer = tls_for("proxy.test", false);
    let mut roots = klipy.roots.clone();
    roots.add(outer.cert.clone()).expect("root");
    let fake = Fake::start(klipy.server.clone(), vec![ok(PAGE), ok(PAGE)]);
    let state = fake.state.clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let seen_tx = Mutex::new(seen_tx);
    let outer_config = outer.server.clone();
    let proxy = listen(move |tcp, conn| {
        let session = rustls::ServerConnection::new(outer_config.clone()).expect("session");
        let mut outer = rustls::StreamOwned::new(session, tcp);
        let Some(head) = read_head(&mut outer) else {
            return;
        };
        let _ = seen_tx.lock().expect("seen").send((
            head,
            outer.conn.server_name().map(str::to_string),
            outer.conn.alpn_protocol().map(<[u8]>::to_vec),
        ));
        if outer.write_all(TUNNEL_OPEN).is_err() || outer.flush().is_err() {
            return;
        }
        // The proxy plays Klipy itself, inside the tunnel.
        let inner = rustls::ServerConnection::new(state.config.clone()).expect("session");
        let mut inner = rustls::StreamOwned::new(inner, outer);
        state.talk(&mut inner, conn);
    });
    let transport = via(&roots, proxy, Some("https://me:pw@proxy.test"));
    for _ in 0..2 {
        let answer = call(&transport, "KEY", "trending", "").await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        settled(&transport).await;
    }
    let (head, name, protocol) = seen_rx.recv().expect("seen");
    assert_eq!(
        String::from_utf8(head).expect("utf8"),
        "CONNECT api.klipy.com:443 HTTP/1.1\r\nHost: api.klipy.com:443\r\nUser-Agent: Go-http-client/1.1\r\nProxy-Authorization: Basic bWU6cHc=\r\n\r\n"
    );
    assert_eq!(name.as_deref(), Some("proxy.test"));
    assert_eq!(protocol, None);
    // One tunnel, kept and used again.
    assert_eq!(
        *transport.dials.lock().expect("dials"),
        ["proxy.test:443".to_string()]
    );
    let seen = fake.finish();
    assert_eq!(seen.iter().map(|s| s.conn).collect::<Vec<_>>(), [0, 0]);
}

/// The first hop net/http dials for a proxy URL, and what HTTPS_PROXY may
/// hold (golang.org/x/net/http/httpproxy's parseProxy).
#[test]
fn the_first_hop_is_the_one_go_dials() {
    use net::probe::hop_of;
    for (proxy, hop) in [
        ("http://proxy.test", "proxy.test:80"),
        ("https://proxy.test", "proxy.test:443"),
        ("socks5://proxy.test", "proxy.test:1080"),
        ("socks5h://u:p@proxy.test", "proxy.test:1080"),
        ("http://proxy.test:3128", "proxy.test:3128"),
        ("proxy.test:3128", "proxy.test:3128"),
        ("proxy.test", "proxy.test:80"),
        ("http://[::1]:8080", "[::1]:8080"),
        ("HTTP://Proxy.Test", "Proxy.Test:80"),
        // A scheme net/http has no port for: the dial fails.
        ("ftp://proxy.test", "proxy.test:"),
    ] {
        assert_eq!(hop_of(proxy).as_deref(), Some(hop), "{proxy}");
    }
    assert_eq!(hop_of(""), None);
}

/// net.Dialer's share of the time for each address, and its race between
/// the two address families.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn addresses_are_dialled_as_net_dials_them() {
    use net::probe::{parallel, share};
    let seconds = |left: u64, remaining| share(Duration::from_secs(left), remaining);
    assert_eq!(seconds(30, 2), Some(Duration::from_secs(15)));
    assert_eq!(seconds(30, 1), Some(Duration::from_secs(30)));
    assert_eq!(seconds(3, 2), Some(Duration::from_secs(2)));
    assert_eq!(seconds(1, 3), Some(Duration::from_secs(1)));
    assert_eq!(seconds(0, 1), None);

    let open = TcpListener::bind("127.0.0.1:0").expect("bind");
    let v4 = open.local_addr().expect("addr");
    // Nothing listens on the port over IPv6: that family fails, or is slow
    // to fail, and the other is tried beside it after 300 ms at the latest.
    let v6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v4.port()));
    let deadline = || Instant::now() + Duration::from_secs(10);
    let start = Instant::now();
    assert_eq!(parallel(&[v6, v4], deadline()).await, Ok(()));
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(parallel(&[v4, v6], deadline()).await, Ok(()));
    assert_eq!(parallel(&[v4], deadline()).await, Ok(()));
    // With nothing listening at all, the first family's error is the answer.
    drop(open);
    let failed = parallel(&[v6, v4], deadline()).await.expect_err("dial");
    assert!(failed.starts_with(&format!("dial tcp {v6}: ")), "{failed}");
}

fn pem(cert: &CertificateDer<'_>) -> String {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(cert);
    let lines: Vec<&str> = text
        .as_bytes()
        .chunks(64)
        .map(|l| std::str::from_utf8(l).expect("base64"))
        .collect();
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        lines.join("\n")
    )
}

/// The system roots as crypto/x509 loads them on Linux: the first file
/// that can be read, and every file of the directories.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roots_are_loaded_from_pem_as_go_loads_them() {
    let (first, second, third) = (tls(), tls(), tls());
    let mut name = [0u8; 8];
    getrandom::fill(&mut name).expect("random");
    let dir = std::env::temp_dir().join(format!("hichat-klipy-roots-{}", u64::from_le_bytes(name)));
    let certs = dir.join("certs");
    std::fs::create_dir_all(&certs).expect("dir");
    let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
    let bundle = dir.join("bundle.pem");
    let later = dir.join("later.pem");
    std::fs::write(
        &bundle,
        format!("# a bundle\n{}\nnot a certificate\n", pem(&first.cert)),
    )
    .expect("write");
    std::fs::write(&later, pem(&third.cert)).expect("write");
    std::fs::write(certs.join("one.pem"), pem(&second.cert)).expect("write");
    std::fs::write(certs.join("README"), "no certificate here").expect("write");
    let files = [path(&dir.join("missing.pem")), path(&bundle), path(&later)];
    let directories = [path(&dir.join("no-such-dir")), path(&certs)];
    let roots = net::pem_roots(&files, &directories);
    // The first file that exists and the directory: not the second file.
    assert_eq!(roots.len(), 2);
    assert_eq!(net::pem_roots(&files[..1], &directories[..1]).len(), 0);
    for (server, trusted) in [(&first, true), (&second, true), (&third, false)] {
        let fake = Fake::start(server.server.clone(), vec![ok(PAGE)]);
        let transport = via(&roots, fake.addr, None);
        let status = call(&transport, "KEY", "trending", "").await.status;
        assert_eq!(status == 200, trusted, "{status}");
        settled(&transport).await;
        fake.finish();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What SSL_CERT_FILE and SSL_CERT_DIR do to the roots on Linux, run on
/// every platform: a file replaces the usual list, a ":"-separated list of
/// directories replaces the usual ones, an empty value is no value. The
/// paths are relative so that they hold no ":" of their own.
#[test]
fn ssl_cert_file_and_dir_choose_the_roots() {
    let (first, second, third) = (tls(), tls(), tls());
    let mut name = [0u8; 8];
    getrandom::fill(&mut name).expect("random");
    let dir = format!("target/klipy-env-roots-{}", u64::from_le_bytes(name));
    let (a, b) = (format!("{dir}/a"), format!("{dir}/b"));
    std::fs::create_dir_all(&a).expect("dir");
    std::fs::create_dir_all(&b).expect("dir");
    let file = format!("{dir}/file.pem");
    std::fs::write(&file, pem(&first.cert)).expect("write");
    std::fs::write(format!("{a}/one.pem"), pem(&second.cert)).expect("write");
    std::fs::write(format!("{b}/two.pem"), pem(&third.cert)).expect("write");
    let some = |s: &str| Some(s.to_string());
    let missing = format!("{dir}/missing");
    assert_eq!(net::linux_roots(some(&file), some(&a)).len(), 2);
    assert_eq!(
        net::linux_roots(some(&file), some(&format!("{missing}:{a}:{b}"))).len(),
        3
    );
    assert_eq!(
        net::linux_roots(some(&missing), some(&format!("{a}:"))).len(),
        1
    );
    assert_eq!(net::linux_roots(some(&missing), some(&missing)).len(), 0);
    // Unset or empty: the usual places, which hold none of these.
    let usual = net::linux_roots(None, None).len();
    assert_eq!(net::linux_roots(some(""), some("")).len(), usual);
    let usual_files = net::linux_roots(None, some(&missing)).len();
    assert_eq!(net::linux_roots(some(""), some(&a)).len(), usual_files + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Deserialize)]
struct Hop {
    proxy: String,
    host: String,
}

#[derive(Deserialize)]
struct Hops {
    hops: Vec<Hop>,
}

/// The name dialled for a proxy, and given to an https proxy as its server
/// name, is the IDNA form net/http gives it (tools/httpproxy-vectors.go).
#[test]
fn the_proxy_is_dialled_by_its_idna_name() {
    let file: Hops =
        serde_json::from_str(include_str!("../../tests/httpproxy_go_vectors.json")).expect("hops");
    assert!(file.hops.len() >= 10);
    for h in &file.hops {
        let url = crate::msgextras::gourl::parse(h.proxy.as_bytes()).expect("url");
        assert_eq!(net::hop(&url).0, h.host, "{}", h.proxy);
    }
}

/// The transport the handlers use: Go's settings, not a test's.
#[test]
fn the_shared_transport_is_set_up_as_gos() {
    let dialer = &TRANSPORT.dialer;
    let (klipy, proxy) = dialer.configs();
    // HTTP/1.1 offered to Klipy (Go also offers h2: parity-notes/w8-gif.md),
    // nothing offered to an https proxy.
    assert_eq!(klipy.alpn_protocols, [b"http/1.1".to_vec()]);
    assert!(proxy.alpn_protocols.is_empty());
    assert!(dialer.is_system());
    // The roots: the system's on Linux, read as Go reads them (the loader
    // is tested above); elsewhere the bundled ones.
    let roots = net::system_roots();
    if !cfg!(target_os = "linux") {
        assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
    }
    assert_eq!(TIMEOUT, Duration::from_secs(10));
    assert_eq!((MAX_IDLE, IDLE_TIMEOUT), (2, Duration::from_secs(90)));
}

/// A 200 page with at least one GIF, as gif.go writes it: has_next first,
/// then the results.
fn is_a_full_page(body: &str) -> bool {
    body.starts_with("{\"success\":true,\"data\":{\"has_next\":")
        && body.contains(",\"results\":[{")
}

/// The live check below looks for the shape every recorded 200 has.
#[test]
fn the_live_check_knows_the_page_shape() {
    let golden: GoldenFile =
        serde_json::from_str(include_str!("../../tests/klipy_go_golden.json")).expect("golden");
    let pages: Vec<&Answer> = golden
        .records
        .iter()
        .flat_map(|r| &r.answers)
        .filter(|a| a.status == 200 && a.body.contains("\"results\":[{"))
        .collect();
    assert!(!pages.is_empty());
    for page in pages {
        assert!(is_a_full_page(&page.body), "{}", page.body);
    }
    assert!(!is_a_full_page(
        "{\"success\":true,\"data\":{\"results\":[{\"id\":\"1\"}],\"has_next\":true}}"
    ));
}

/// A real call to Klipy through the shared transport: the resolver, the
/// system's proxy settings and roots. It needs the network and a key, so it
/// runs only when asked for:
///
///   KLIPY_API_KEY=... cargo test --release -- --ignored a_live_call_to_klipy
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the network and KLIPY_API_KEY"]
async fn a_live_call_to_klipy() {
    let key = std::env::var("KLIPY_API_KEY").expect("set KLIPY_API_KEY");
    let trending = call(&TRANSPORT, &key, "trending", "per_page=3").await;
    assert_eq!(trending.status, 200, "{}", trending.body);
    assert!(is_a_full_page(&trending.body), "{}", trending.body);
    // The second call goes out on the connection the first one left.
    let search = call(&TRANSPORT, &key, "search", "q=cat&per_page=3").await;
    assert_eq!(search.status, 200, "{}", search.body);
    settled(&TRANSPORT).await;
    assert_eq!(TRANSPORT.dials.lock().expect("dials").len(), 1);
}
