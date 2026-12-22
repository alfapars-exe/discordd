//! The Klipy client against a fake Klipy on 127.0.0.1.
//!
//! tests/klipy_scenarios.json (tools/klipy-scenarios.mjs) lists what the fake
//! answers; tests/klipy_go_golden.json is what Go's handlers answered and
//! sent for the same list (tools/klipy_golden_test.go). The fake speaks TLS
//! with a certificate for api.klipy.com made here and trusted only by the
//! transport under test.

use super::*;
use crate::uploads::gif;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Deserialize;
use std::collections::VecDeque;
use std::net::TcpListener;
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
}

#[derive(Deserialize)]
struct Reply {
    parts: Vec<Part>,
    after: String,
}

impl Reply {
    fn bytes(&self) -> Vec<u8> {
        use base64::Engine;
        let mut out = Vec::new();
        for p in &self.parts {
            if let Some(t) = &p.t {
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
        out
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

/// A self-signed Ed25519 certificate for api.klipy.com and its key.
fn identity() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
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
    let common_name = [der(0x06, &[0x55, 0x04, 0x03]), der(0x0c, HOST.as_bytes())].concat();
    let name = der(0x30, &der(0x31, &der(0x30, &common_name)));
    let validity = der(
        0x30,
        &[der(0x17, b"200101000000Z"), der(0x17, b"491231235959Z")].concat(),
    );
    let alt_names = der(0x30, &der(0x82, HOST.as_bytes()));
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
}

fn tls() -> Certs {
    let (cert, key) = identity();
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .expect("server config");
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).expect("root");
    Certs {
        server: Arc::new(server),
        roots,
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
    replies: Mutex<VecDeque<(Vec<u8>, String)>>,
    seen: Mutex<Vec<Seen>>,
    done: Mutex<bool>,
    done_signal: Condvar,
    stop: AtomicBool,
}

impl Fake {
    fn start(config: Arc<rustls::ServerConfig>, replies: Vec<(Vec<u8>, String)>) -> Fake {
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

    fn talk(
        &self,
        tls: &mut rustls::StreamOwned<rustls::ServerConnection, TcpStream>,
        conn: usize,
    ) {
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
            let Some((bytes, after)) = self.replies.lock().expect("replies").pop_front() else {
                return;
            };
            if tls.write_all(&bytes).is_err() || tls.flush().is_err() {
                return;
            }
            match after.as_str() {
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

async fn replay(scenario: Scenario, tls: Arc<Certs>) -> Record {
    let replies = scenario
        .replies
        .iter()
        .map(|r| (r.bytes(), r.after.clone()))
        .collect();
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
    transport.idle.lock().expect("idle").clear();
    Record {
        name: scenario.name,
        answers,
        dials,
        upstream,
    }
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
        let (tls, gate) = (tls.clone(), gate.clone());
        running.push((
            want,
            tokio::spawn(async move {
                let _permit = gate.acquire().await.expect("gate");
                replay(scenario, tls).await
            }),
        ));
    }
    let total = running.len();
    let mut differing = Vec::new();
    for (want, task) in running {
        let got = task.await.expect("scenario");
        if got != want {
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

fn ok(body: &str) -> (Vec<u8>, String) {
    (
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
        "keep".to_string(),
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
            client.try_clone().expect("clone"),
            upstream.try_clone().expect("clone"),
        );
        std::thread::spawn(move || std::io::copy(&mut client_in, &mut upstream));
        let _ = std::io::copy(&mut upstream_in, &mut client);
    });
    let transport = Arc::new(Transport::new(
        tls.roots.clone(),
        Route::Fixed {
            addr: target,
            proxy: Some(proxy_addr),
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
            addr: fake.addr,
            proxy: Some(proxy_addr),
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
    page_of(&gojson::first_value(json.as_bytes()).expect("json"))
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
