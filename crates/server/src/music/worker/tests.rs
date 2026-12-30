//! The rules of server/musicworker's tests and of
//! music_worker_bridge_test.go, against real connections: the worker is
//! `lk::ws`'s client, the executor a plain HTTP client. The Go helpers
//! themselves run in contract/parity/music-worker.mjs.

use super::super::lk::ws::{Conn, TEXT, Writer};
use super::*;
use axum::extract::Request as HttpRequest;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const LONG: Duration = Duration::from_secs(20);

struct Rig {
    broker: Arc<Broker>,
    /// The two public routes, and the private one.
    public: SocketAddr,
    private: SocketAddr,
}

async fn rig() -> Rig {
    rig_with(Duration::from_secs(15)).await
}

async fn rig_with(keepalive: Duration) -> Rig {
    let mut broker = Broker::new(TOKEN.into()).unwrap();
    broker.keepalive = keepalive;
    let broker = Arc::new(broker);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let public = listener.local_addr().unwrap();
    let b = broker.clone();
    let app = axum::Router::new().fallback(move |mut request: HttpRequest| {
        let b = b.clone();
        async move {
            match request.uri().path() {
                CONTROL_PATH => b.control(&mut request),
                _ => b.job(&mut request),
            }
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let private = listener.local_addr().unwrap();
    let b = broker.clone();
    tokio::spawn(async move {
        while let Ok((io, _)) = listener.accept().await {
            tokio::spawn(private::serve(b.clone(), io));
        }
    });
    Rig {
        broker,
        public,
        private,
    }
}

impl Rig {
    async fn dial(&self, path: &str, session: &str) -> Result<Conn, u16> {
        let mut io = TcpStream::connect(self.public).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\n\
             X-Music-Worker-Session: {session}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        io.write_all(request.as_bytes()).await.unwrap();
        // The head alone: what follows it belongs to the frames.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(io.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap();
        match &head[9..12] {
            "101" => {
                let accept = "sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
                assert!(head.to_lowercase().contains(&accept.to_lowercase()));
                Ok(Conn::client(io))
            }
            status => Err(status.parse().unwrap()),
        }
    }

    /// A connected worker: its control connection and session id.
    async fn worker(&self) -> Worker {
        let mut control = self.dial(CONTROL_PATH, "").await.expect("control");
        let hello = message(&mut control).await;
        assert_eq!(hello["type"], "ready");
        let session = hello["session"].as_str().unwrap().to_string();
        assert_eq!(session.len(), 64);
        // `ready` is set right after the hello went out.
        while self.run_code("search", "\u{1}ready?").await == "offline" {}
        Worker { control, session }
    }

    /// Whether a job would be taken: a job that is dropped at once.
    async fn run_code(&self, operation: &str, input: &str) -> &'static str {
        let request = Request::parse(&body(operation, input)).unwrap();
        self.broker
            .reserve(request)
            .map_or_else(|code| code, |_| "")
    }

    async fn attach(&self, w: &Worker, id: &str) -> Result<Conn, u16> {
        self.dial(&format!("{JOB_PATH}?id={id}"), &w.session).await
    }

    async fn post(&self, operation: &str, input: &str) -> Answer {
        self.start(operation, input).await.finish().await
    }

    async fn start(&self, operation: &str, input: &str) -> Running {
        let mut io = TcpStream::connect(self.private).await.unwrap();
        let body = body(operation, input);
        let head = format!(
            "POST /run HTTP/1.1\r\nHost: music-worker\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        io.write_all(head.as_bytes()).await.unwrap();
        io.write_all(&body).await.unwrap();
        Running { io, got: vec![] }
    }

    async fn free(&self, operation: &str) {
        timeout(LONG, async {
            while self.run_code(operation, "x").await == "busy" {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the slot stays taken");
    }
}

struct Worker {
    control: Conn,
    session: String,
}

impl Worker {
    /// The next job message's id and request.
    async fn job(&mut self) -> (String, serde_json::Value) {
        let m = message(&mut self.control).await;
        assert_eq!(m["type"], "job", "{m}");
        (m["id"].as_str().unwrap().to_string(), m["request"].clone())
    }
}

async fn message(c: &mut Conn) -> serde_json::Value {
    let (kind, data) = timeout(LONG, c.reader.read_message())
        .await
        .expect("no message")
        .unwrap();
    assert_eq!(kind, TEXT);
    serde_json::from_slice(&data).unwrap()
}

async fn result(w: &Writer, code: &str) {
    let text = match code {
        "" => r#"{"type":"result"}"#.to_string(),
        c => format!(r#"{{"type":"result","code":"{c}"}}"#),
    };
    w.write_message(TEXT, text.as_bytes()).await.unwrap();
}

/// The connection is over, soon.
async fn ended(c: &mut Conn) {
    timeout(LONG, async {
        while c.reader.read_message().await.is_ok() {}
    })
    .await
    .expect("still connected");
}

fn body(operation: &str, input: &str) -> Vec<u8> {
    serde_json::json!({"operation": operation, "input": input})
        .to_string()
        .into_bytes()
}

struct Running {
    io: TcpStream,
    got: Vec<u8>,
}

#[derive(Debug, PartialEq)]
struct Answer {
    status: u16,
    body: Vec<u8>,
    trailer: String,
    /// Ended by its length or last chunk, not cut off.
    whole: bool,
}

impl Running {
    /// Reads until `n` bytes have come.
    async fn some(&mut self, n: usize) {
        while self.got.len() < n {
            let r = timeout(LONG, self.io.read_buf(&mut self.got)).await;
            assert!(r.expect("nothing comes").unwrap() > 0, "ended early");
        }
    }

    /// Reads until `what` has come.
    async fn until(&mut self, what: &[u8]) {
        while !self.got.windows(what.len()).any(|w| w == what) {
            self.some(self.got.len() + 1).await;
        }
    }

    async fn finish(mut self) -> Answer {
        // A reset is an end too.
        let _ = timeout(LONG, self.io.read_to_end(&mut self.got))
            .await
            .expect("no end");
        parse(&self.got)
    }
}

fn parse(raw: &[u8]) -> Answer {
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
    let Some(end) = find(raw, b"\r\n\r\n") else {
        return Answer {
            status: 0,
            body: raw.to_vec(),
            trailer: String::new(),
            whole: false,
        };
    };
    let head = String::from_utf8(raw[..end].to_vec()).unwrap();
    assert!(head.contains("Connection: close"), "{head}");
    let mut rest = &raw[end + 4..];
    let mut out = Answer {
        status: head[9..12].parse().unwrap(),
        body: vec![],
        trailer: String::new(),
        whole: false,
    };
    if let Some((_, l)) = head.split_once("Content-Length: ") {
        out.body = rest.to_vec();
        out.whole = l.split("\r\n").next().unwrap() == rest.len().to_string();
        return out;
    }
    assert!(head.contains("Transfer-Encoding: chunked"), "{head}");
    while let Some(i) = find(rest, b"\r\n") {
        let n = usize::from_str_radix(std::str::from_utf8(&rest[..i]).unwrap(), 16).unwrap();
        rest = &rest[i + 2..];
        if n == 0 {
            let t = String::from_utf8(rest.to_vec()).unwrap();
            out.whole = t.ends_with("\r\n");
            out.trailer = t.trim().to_string();
            return out;
        }
        let have = n.min(rest.len());
        out.body.extend(&rest[..have]);
        rest = rest.get(n + 2..).unwrap_or_default();
    }
    out
}

fn failed(status: u16, code: &str) -> Answer {
    Answer {
        status,
        body: format!("{{\"code\":\"{code}\"}}\n").into_bytes(),
        trailer: String::new(),
        whole: true,
    }
}

fn success(body: &[u8]) -> Answer {
    Answer {
        status: 200,
        body: body.to_vec(),
        trailer: String::new(),
        whole: true,
    }
}

// TestTokenBounds of NewBroker, and safeCode.
#[test]
fn tokens_and_codes() {
    for (token, ok) in [
        ("x".repeat(31), false),
        ("x".repeat(32), true),
        ("x".repeat(512), true),
        ("x".repeat(513), false),
        (format!("{}\n", "x".repeat(32)), false),
        (format!("{}\r", "x".repeat(32)), false),
        (format!("{}\0", "x".repeat(32)), false),
    ] {
        assert_eq!(Broker::new(token.into_bytes()).is_some(), ok);
    }
    assert_eq!(safe_code("bot_check"), "bot_check");
    assert_eq!(safe_code("cookie=secret"), "unknown");
}

// TestRequestValidation's table.
#[test]
fn requests_are_checked() {
    let long = "x".repeat(4097);
    let bad = [
        String::new(),
        "{".into(),
        "[]".into(),
        r#"{"operation":"shell","input":"x"}"#.into(),
        r#"{"operation":"search","input":" "}"#.into(),
        r#"{"operation":"search","input":"a\nb"}"#.into(),
        r#"{"operation":"search","input":"a\u0000"}"#.into(),
        format!(r#"{{"operation":"search","input":"{long}"}}"#),
        r#"{"operation":"search","input":"x","seek_seconds":1}"#.into(),
        r#"{"operation":"audio","input":"x","seek_seconds":-1}"#.into(),
        r#"{"operation":"audio","input":"x","seek_seconds":604801}"#.into(),
        r#"{"operation":"search","input":"x","args":["--exec"]}"#.into(),
        r#"{"operation":"search","input":"x"}{}"#.into(),
    ];
    for b in &bad {
        assert_eq!(Request::parse(b.as_bytes()), None, "{b}");
    }
    let b = br#"{"operation":"audio","input":"<a&b>","seek_seconds":604800}"#;
    assert_eq!(
        Request::parse(b).unwrap().to_json(),
        r#"{"operation":"audio","input":"\u003ca\u0026b\u003e","seek_seconds":604800}"#
    );
    let r = Request::parse(br#"{"Operation":"search","input":"x"} "#).unwrap();
    assert_eq!(r.to_json(), r#"{"operation":"search","input":"x"}"#);
}

// RoundTripIndependentJobStreams: an audio job plays while the others run.
#[tokio::test]
async fn jobs_have_their_own_streams() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    let mut audio = rig.start("audio", "https://youtu.be/a").await;
    let (id, request) = w.job().await;
    assert_eq!(
        request,
        serde_json::json!({"operation": "audio", "input": "https://youtu.be/a"})
    );
    let song = rig.attach(&w, &id).await.unwrap();
    song.writer.write_binary(b"first").await.unwrap();
    audio.until(b"first").await;
    for operation in ["metadata", "search"] {
        let run = rig.start(operation, "x").await;
        let (id, request) = w.job().await;
        assert_eq!(request["operation"], operation);
        let c = rig.attach(&w, &id).await.unwrap();
        c.writer.write_binary(b"{\"a\"").await.unwrap();
        c.writer.write_binary(b"").await.unwrap();
        c.writer.write_binary(b":1}\n").await.unwrap();
        result(&c.writer, "").await;
        assert_eq!(run.finish().await, success(b"{\"a\":1}\n"));
    }
    song.writer.write_binary(b" second").await.unwrap();
    result(&song.writer, "").await;
    assert_eq!(audio.finish().await, success(b"first second"));
    // An audio job that ends without a byte.
    let run = rig.start("audio", "x").await;
    let (id, _) = w.job().await;
    result(&rig.attach(&w, &id).await.unwrap().writer, "").await;
    assert_eq!(run.finish().await, success(b""));
}

// MetadataFailureIsAtomicAndSanitized and AudioPreservesTerminalError.
#[tokio::test]
async fn failures_carry_only_a_code() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    let long = format!(r#"{{"type":"result","code":"{}"}}"#, "x".repeat(1024));
    for (text, code) in [
        (r#"{"type":"result","code":"bot_check"}"#, "bot_check"),
        (r#"{"type":"result","code":"Cookie: a=b"}"#, "unknown"),
        (r#"{"type":"other"}"#, "unknown"),
        ("cookie", "unknown"),
        (r#"{"type":"result","code":7}"#, "unknown"),
        (&long, "unknown"),
    ] {
        for operation in ["metadata", "audio"] {
            let run = rig.start(operation, "x").await;
            let (id, _) = w.job().await;
            let c = rig.attach(&w, &id).await.unwrap();
            c.writer.write_binary(b"partial").await.unwrap();
            c.writer.write_message(TEXT, text.as_bytes()).await.unwrap();
            let want = match operation {
                "metadata" => failed(502, code),
                _ => Answer {
                    trailer: format!("X-Music-Worker-Error: {code}"),
                    ..success(b"partial")
                },
            };
            assert_eq!(run.finish().await, want, "{text}");
        }
    }
    // Before its first byte, audio fails like the others.
    for (code, status) in [("forbidden", 502), ("busy", 503), ("invalid_request", 400)] {
        let run = rig.start("audio", "x").await;
        let (id, _) = w.job().await;
        result(&rig.attach(&w, &id).await.unwrap().writer, code).await;
        assert_eq!(run.finish().await, failed(status, code));
    }
}

// MetadataSizeIsBounded.
#[tokio::test]
async fn metadata_is_bounded() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    for extra in [0, 1] {
        let run = rig.start("metadata", "x").await;
        let (id, _) = w.job().await;
        let c = rig.attach(&w, &id).await.unwrap();
        let block = vec![b'm'; 32 << 10];
        for _ in 0..128 {
            c.writer.write_binary(&block).await.unwrap();
        }
        if extra == 0 {
            result(&c.writer, "").await;
            let got = run.finish().await;
            assert!(got == success(&vec![b'm'; MAX_METADATA_BYTES]));
        } else {
            let _ = c.writer.write_binary(b"m").await;
            assert_eq!(run.finish().await, failed(502, "output_limit"));
        }
    }
    // One message past the frame limit loses the socket.
    let run = rig.start("metadata", "x").await;
    let (id, _) = w.job().await;
    let mut c = rig.attach(&w, &id).await.unwrap();
    let _ = c.writer.write_binary(&vec![0; (64 << 10) + 1]).await;
    let got = run.finish().await;
    assert_eq!(got, failed(502, "network"));
    ended(&mut c).await;
}

// OfflineAndRequestValidation, over the private route.
#[tokio::test]
async fn refusals_of_the_private_route() {
    let rig = rig().await;
    assert_eq!(rig.post("search", "x").await, failed(503, "offline"));
    assert_eq!(
        rig.post("search", " ").await,
        failed(400, "invalid_request")
    );
    let raw = |request: String| async move {
        let mut io = TcpStream::connect(rig.private).await.unwrap();
        io.write_all(request.as_bytes()).await.unwrap();
        Running { io, got: vec![] }.finish().await
    };
    let big = "x".repeat(16 << 10);
    for (request, status) in [
        ("GET /run HTTP/1.1\r\n\r\n".to_string(), 405),
        ("POST /other HTTP/1.1\r\n\r\n".into(), 404),
        ("POST /run HTTP/1.1\r\n\r\n".into(), 400),
        ("POST /run\r\n\r\n".into(), 400),
        (
            "POST /run HTTP/1.1\r\nContent-Length: x\r\n\r\n".into(),
            400,
        ),
        (
            "POST /run HTTP/1.1\r\nContent-Length: 16385\r\n\r\n".into(),
            400,
        ),
        (format!("GET /run HTTP/1.1\r\nX: {big}"), 431),
    ] {
        assert_eq!(raw(request.clone()).await.status, status, "{request:.60}");
    }
}

// WorkerAuthenticationAndOrigin.
#[tokio::test]
async fn workers_authenticate() {
    let rig = rig().await;
    let ask = |method: &'static str, path: &'static str, headers: String| async move {
        let mut io = TcpStream::connect(rig.public).await.unwrap();
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\r\n");
        io.write_all(request.as_bytes()).await.unwrap();
        let mut got = String::new();
        io.read_to_string(&mut got).await.unwrap();
        let (head, body) = got.split_once("\r\n\r\n").unwrap();
        (head[9..12].to_string(), body.to_string())
    };
    let good = format!("Authorization: Bearer {TOKEN}\r\n");
    let refused = ("401".to_string(), "unauthorized\n".to_string());
    for path in [CONTROL_PATH, JOB_PATH] {
        for headers in [
            String::new(),
            format!("Authorization: {TOKEN}\r\n"),
            format!("Authorization: bearer {TOKEN}\r\n"),
            format!("Authorization: Bearer {TOKEN}x\r\n"),
            format!("Authorization: Bearer {}\r\n", &TOKEN[1..]),
            format!("{good}Origin: null\r\n"),
            format!("{good}Origin: https://x\r\n"),
        ] {
            assert_eq!(
                ask("GET", path, headers.clone()).await,
                refused,
                "{headers}"
            );
        }
        assert_eq!(ask("HEAD", path, good.clone()).await.0, "401");
    }
    let gone = ("410".to_string(), "job unavailable\n".to_string());
    assert_eq!(ask("GET", JOB_PATH, good.clone()).await, gone);
    // The token alone is no WebSocket handshake, and takes no place.
    let plain = ("400".to_string(), "Bad Request\n".to_string());
    assert_eq!(ask("GET", CONTROL_PATH, good.clone()).await, plain);
    let mut w = rig.worker().await;
    let taken = ("409".to_string(), "worker unavailable\n".to_string());
    assert_eq!(ask("GET", CONTROL_PATH, good.clone()).await, taken);
    // Any message ends the session.
    w.control.writer.write_message(TEXT, b"{}").await.unwrap();
    ended(&mut w.control).await;
    rig.worker().await;
    rig.broker.close();
    assert_eq!(ask("GET", CONTROL_PATH, good).await, taken);
}

// OneAudioAndOneMetadataSlot, and OutputFailureCancels: a caller that goes
// away frees its slot and ends the worker's socket.
#[tokio::test]
async fn two_slots_and_callers_that_leave() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    let audio = rig.start("audio", "x").await;
    let (a, _) = w.job().await;
    let search = rig.start("search", "x").await;
    let (s, _) = w.job().await;
    for operation in ["audio", "metadata", "search"] {
        assert_eq!(rig.post(operation, "y").await, failed(503, "busy"));
    }
    let mut song = rig.attach(&w, &a).await.unwrap();
    song.writer.write_binary(b"x").await.unwrap();
    drop(audio);
    ended(&mut song).await;
    rig.free("audio").await;
    // One not attached yet.
    drop(search);
    rig.free("search").await;
    assert_eq!(rig.attach(&w, &s).await.err(), Some(410));
}

// JobClaimRequiresCurrentSessionAndCannotBeReplayed.
#[tokio::test]
async fn a_job_is_claimed_once_by_its_session() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    let run = rig.start("search", "x").await;
    let (id, _) = w.job().await;
    let wrong = Rig::dial(&rig, &format!("{JOB_PATH}?id={id}"), &"0".repeat(64)).await;
    assert_eq!(wrong.err(), Some(410));
    let c = rig.attach(&w, &id).await.unwrap();
    assert_eq!(rig.attach(&w, &id).await.err(), Some(410));
    result(&c.writer, "").await;
    assert_eq!(run.finish().await, success(b""));
    assert_eq!(rig.attach(&w, &id).await.err(), Some(410));
}

// ControlReconnectKeepsActiveJob, ControlDisconnectCancelsUnclaimedAndRejectsOldSession.
#[tokio::test]
async fn a_lost_control_connection_ends_only_unclaimed_jobs() {
    let rig = rig().await;
    let mut old = rig.worker().await;
    let mut audio = rig.start("audio", "x").await;
    let (a, _) = old.job().await;
    let song = rig.attach(&old, &a).await.unwrap();
    song.writer.write_binary(b"one").await.unwrap();
    audio.until(b"one").await;
    let search = rig.start("search", "x").await;
    let (s, _) = old.job().await;
    old.control.writer.close().await;
    assert_eq!(search.finish().await, failed(502, "network"));
    let mut new = rig.worker().await;
    assert_ne!(new.session, old.session);
    assert_eq!(rig.attach(&old, &s).await.err(), Some(410));
    // The new session serves while the old one's song goes on.
    let run = rig.start("search", "y").await;
    let (id, _) = new.job().await;
    assert_eq!(rig.attach(&old, &id).await.err(), Some(410));
    result(&rig.attach(&new, &id).await.unwrap().writer, "").await;
    assert_eq!(run.finish().await, success(b""));
    song.writer.write_binary(b"two").await.unwrap();
    result(&song.writer, "").await;
    assert_eq!(audio.finish().await, success(b"onetwo"));
}

/// A song whose listener does not read, written until it holds.
async fn paused(rig: &Rig, w: &mut Worker) -> (Running, Conn) {
    let run = rig.start("audio", "x").await;
    let (id, _) = w.job().await;
    let song = rig.attach(w, &id).await.unwrap();
    let block = vec![7u8; 32 << 10];
    let held = async { while song.writer.write_binary(&block).await.is_ok() {} };
    assert!(timeout(Duration::from_millis(700), held).await.is_err());
    (run, song)
}

/// An audio job whose caller does not read past `room` bytes.
fn narrow(rig: &Rig, room: usize) -> tokio::io::DuplexStream {
    let (caller, server) = tokio::io::duplex(room);
    tokio::spawn(private::serve(rig.broker.clone(), server));
    caller
}

async fn post_audio(io: &mut tokio::io::DuplexStream) {
    let b = body("audio", "x");
    let head = format!("POST /run HTTP/1.1\r\nContent-Length: {}\r\n\r\n", b.len());
    io.write_all(&[head.as_bytes(), &b].concat()).await.unwrap();
}

// ReconnectedPausedStreamStillCancels/data-socket: the reader waits for the
// next message (as in Go, one that has a backlog to hand on does not see
// the loss before that has moved).
#[tokio::test]
async fn a_lost_data_socket_ends_a_paused_write() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    let mut caller = narrow(&rig, 64);
    post_audio(&mut caller).await;
    let (id, _) = w.job().await;
    let song = rig.attach(&w, &id).await.unwrap();
    song.writer.write_binary(&[1; 1000]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.run_code("audio", "x").await, "busy");
    song.writer.close().await;
    drop(song);
    rig.free("audio").await;
    let mut got = vec![];
    let _ = caller.read_to_end(&mut got).await;
    assert!(!parse(&got).whole);
}

// CompletedAudioDrainSurvivesControlReconnect.
#[tokio::test]
async fn finished_audio_drains_over_a_reconnect() {
    let rig = rig().await;
    let mut old = rig.worker().await;
    let mut caller = narrow(&rig, 64);
    post_audio(&mut caller).await;
    let (id, _) = old.job().await;
    let song = rig.attach(&old, &id).await.unwrap();
    let payload = b"audio-drain-payload".repeat(16384);
    let want = payload.clone();
    let sent = tokio::spawn(async move {
        for part in payload.chunks(32 << 10) {
            song.writer.write_binary(part).await.unwrap();
        }
        result(&song.writer, "").await;
        // The worker is done and gone.
        song.writer.close().await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    old.control.writer.close().await;
    ended(&mut old.control).await;
    let _w = rig.worker().await;
    let mut got = vec![];
    let all = timeout(LONG, caller.read_to_end(&mut got)).await;
    all.expect("no end").unwrap();
    assert!(parse(&got) == success(&want));
    sent.await.unwrap();
}

// CloseInterruptsPausedHTTPWriteAndReleasesSlot and
// ReconnectedPausedStreamStillCancels: a write the listener holds up ends
// with the caller and with the broker.
#[tokio::test]
async fn paused_streams_still_end() {
    for end in ["caller", "broker"] {
        let rig = rig().await;
        let mut old = rig.worker().await;
        let (run, mut song) = paused(&rig, &mut old).await;
        old.control.writer.close().await;
        ended(&mut old.control).await;
        let _w = rig.worker().await;
        assert_eq!(rig.run_code("audio", "x").await, "busy", "{end}");
        match end {
            "caller" => drop(run),
            _ => {
                rig.broker.close();
                assert!(!run.finish().await.whole);
            }
        }
        rig.free("audio").await;
        ended(&mut song).await;
    }
}

// JobKeepaliveFlowsDuringBackpressureAndAudioResumes.
#[tokio::test]
async fn keepalives_flow_while_audio_is_held_up() {
    const TOTAL: usize = 64 << 20;
    let rig = rig_with(Duration::from_millis(20)).await;
    let mut w = rig.worker().await;
    let mut run = rig.start("audio", "x").await;
    let (id, _) = w.job().await;
    let Conn { mut reader, writer } = rig.attach(&w, &id).await.unwrap();
    let sent = tokio::spawn(async move {
        let block: Vec<u8> = (0..32 << 10).map(|i| (i % 251) as u8).collect();
        for _ in 0..TOTAL / block.len() {
            writer.write_binary(&block).await.unwrap();
        }
        writer
            .write_message(TEXT, br#"{"type":"result"}"#)
            .await
            .unwrap();
        writer
    });
    run.some(1000).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sent.is_finished());
    for _ in 0..20 {
        let m = timeout(LONG, reader.read_message()).await.unwrap().unwrap();
        assert_eq!(m, (TEXT, br#"{"type":"keepalive"}"#.to_vec()));
    }
    let got = timeout(Duration::from_secs(60), run.finish())
        .await
        .unwrap();
    assert!(got.whole && got.trailer.is_empty());
    assert_eq!(got.body.len(), TOTAL);
    let intact = |(i, b): (usize, &u8)| *b == (i % (32 << 10) % 251) as u8;
    assert!(got.body.iter().enumerate().all(intact));
    drop(sent.await.unwrap());
}

// RapidSequentialJobs: the slot is free when the caller sees the end.
#[tokio::test]
async fn jobs_follow_each_other_at_once() {
    let rig = rig().await;
    let mut w = rig.worker().await;
    for i in 0..50 {
        let operation = ["search", "audio"][i % 2];
        let run = rig.start(operation, "x").await;
        let (id, _) = w.job().await;
        let c = rig.attach(&w, &id).await.unwrap();
        let text = format!("answer {i}");
        c.writer.write_binary(text.as_bytes()).await.unwrap();
        result(&c.writer, "").await;
        let mut got = run;
        // Up to the last byte, not to the end of the connection.
        got.some(1).await;
        let end = |b: &[u8]| b.ends_with(b"0\r\n\r\n") || b.ends_with(text.as_bytes());
        while !end(&got.got) || (operation == "audio" && !got.got.ends_with(b"0\r\n\r\n")) {
            let n = got.got.len() + 1;
            got.some(n).await;
        }
        assert_eq!(rig.run_code(operation, "x").await, "", "{i}");
    }
}

// startMusicWorkerBridge's lifecycle, without the environment.
#[tokio::test]
async fn the_bridge_listens_privately_and_cleans_up() {
    let broker = Arc::new(Broker::new(TOKEN.into()).unwrap());
    let bridge = Bridge::open(broker).expect("bridge");
    let socket = bridge.dir.join("executor.sock");
    let name = bridge.dir.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("hichat-music-"), "{name}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&bridge.dir), mode(&socket)), (0o700, 0o600));
    }
    #[cfg(unix)]
    let connect = || async { tokio::net::UnixStream::connect(&socket).await.unwrap() };
    #[cfg(windows)]
    let connect = || async { private::stream(private::connect(&socket).unwrap()).unwrap() };
    for _ in 0..2 {
        let mut io = connect().await;
        let b = body("search", "x");
        let head = format!("POST /run HTTP/1.1\r\nContent-Length: {}\r\n\r\n", b.len());
        io.write_all(&[head.as_bytes(), &b].concat()).await.unwrap();
        let mut got = vec![];
        timeout(LONG, io.read_to_end(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(parse(&got), failed(503, "offline"));
    }
    // A connection that is open ends with the bridge.
    let mut open = connect().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    bridge.close();
    bridge.close();
    let mut b = [0u8; 1];
    let r = timeout(Duration::from_secs(3), open.read(&mut b)).await;
    assert!(!matches!(r, Err(_) | Ok(Ok(1..))), "{r:?}");
    assert!(!bridge.dir.exists());
}
