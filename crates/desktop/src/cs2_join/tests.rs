//! The rules of electron/cs2-join-controller.test.ts, against a server on
//! this computer.
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

const LOBBY: &str = "109212290963734651";
const INVITER: &str = "76561197960265851";
const OWNER: &str = "abc123";

type Reply = Box<dyn Fn(&Value) -> Vec<u8> + Send + Sync>;

struct Bench {
    join: Arc<Cs2Join>,
    context: Value,
    request: Value,
    opened: Arc<Mutex<Vec<String>>>,
    /// Whole requests, as they came.
    seen: Arc<Mutex<Vec<String>>>,
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn in_seconds(seconds: i64) -> String {
    let at = OffsetDateTime::now_utc() + cookie::time::Duration::seconds(seconds);
    at.format(&Rfc3339).expect("time")
}

/// What an honest server answers to the request.
fn data(request: &Value) -> Value {
    json!({
        "ticket_id": request["ticketId"], "viewer_user_id": OWNER,
        "target_user_id": request["targetUserId"], "offer_revision": request["offerRevision"],
        "expires_at": in_seconds(30),
        "recipe": { "adapter": "cs2-steam", "lobbyId": LOBBY, "inviterId": INVITER },
    })
}

fn http(head: &str, body: &str) -> Vec<u8> {
    let length = body.len();
    format!("HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").into()
}

const OK: &str = "200 OK\r\nContent-Type: application/json; charset=utf-8";

fn success(data: &Value) -> Vec<u8> {
    http(OK, &json!({ "success": true, "data": data }).to_string())
}

/// An empty reply leaves the connection open without an answer.
async fn bench(reply: impl Fn(&Value) -> Vec<u8> + Send + Sync + 'static) -> Bench {
    bench_opening(reply, |_| Box::pin(async { Ok(()) })).await
}

async fn bench_opening(
    reply: impl Fn(&Value) -> Vec<u8> + Send + Sync + 'static,
    open: impl Fn(&str) -> Opened + Send + Sync + 'static,
) -> Bench {
    crate::relay::install_tls_provider();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("address"));
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let uris = Arc::clone(&opened);
    let open: Open = Box::new(move |uri| {
        let done = open(&uri);
        uris.lock().expect("lock").push(uri);
        done
    });
    let join = Arc::new(Cs2Join::new(client, true, true, open));
    let context = json!({ "origin": origin, "ownerId": OWNER, "generation": 1, "nonce": uuid() });
    let ack = join.sync(&context);
    assert!(ack.accepted);
    let request = json!({
        "scopeNonce": ack.scope_nonce, "ticketId": uuid(), "ticket": "A".repeat(43),
        "targetUserId": "target_123", "offerRevision": 8, "accessToken": "synthetic.token.value",
        "requestId": uuid(),
    });
    tokio::spawn(serve(
        listener,
        Arc::clone(&seen),
        request.clone(),
        Box::new(reply),
    ));
    Bench {
        join,
        context,
        request,
        opened,
        seen,
    }
}

async fn serve(listener: TcpListener, seen: Arc<Mutex<Vec<String>>>, request: Value, reply: Reply) {
    let mut open = Vec::new();
    while let Ok((mut socket, _)) = listener.accept().await {
        let mut text = String::new();
        let mut buffer = [0; 4096];
        while !text.ends_with('}') {
            let length = socket.read(&mut buffer).await.unwrap_or(0);
            if length == 0 {
                break;
            }
            text.push_str(&String::from_utf8_lossy(&buffer[..length]));
        }
        seen.lock().expect("lock").push(text);
        let _ = socket.write_all(&reply(&request)).await;
        open.push(socket);
    }
}

impl Bench {
    async fn launch(&self) -> Status {
        self.join.launch(&self.request).await
    }

    /// The request under a new ticket and the scope given.
    fn again(&self, scope: Option<&str>) -> Value {
        let mut request = self.request.clone();
        request["ticketId"] = json!(uuid());
        request["requestId"] = json!(uuid());
        if let Some(scope) = scope {
            request["scopeNonce"] = json!(scope);
        }
        request
    }

    fn opened(&self) -> Vec<String> {
        self.opened.lock().expect("lock").clone()
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }

    async fn reached(&self) {
        while self.seen().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

fn with(mut value: Value, key: &str, new: Value) -> Value {
    value[key] = new;
    value
}

#[tokio::test]
async fn one_ticket_opens_one_steam_address() {
    let bench = bench(|request| success(&data(request))).await;
    assert_eq!(bench.launch().await, Status::Forwarded);
    assert_eq!(
        bench.opened(),
        [format!("steam://joinlobby/730/{LOBBY}/{INVITER}")]
    );
    let seen = bench.seen()[0].to_lowercase();
    assert!(seen.starts_with("post /api/game-join/tickets/consume http/1.1\r\n"));
    assert!(seen.contains("\r\nauthorization: bearer synthetic.token.value\r\n"));
    assert!(seen.contains("\r\ncontent-type: application/json\r\n"));
    assert!(!seen.contains("\r\ncookie:"));
    let body = bench.seen()[0]
        .split_once("\r\n\r\n")
        .expect("body")
        .1
        .to_owned();
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json"),
        json!({ "ticket": "A".repeat(43), "expected_user_id": OWNER })
    );
    assert_eq!(bench.launch().await, Status::Denied, "used up");
    assert_eq!((bench.opened().len(), bench.seen().len()), (1, 1));
}

#[tokio::test]
async fn a_context_keeps_its_scope_until_anything_changes() {
    let bench = bench(|_| Vec::new()).await;
    let scope = bench.join.sync(&bench.context).scope_nonce;
    assert_eq!(json!(scope), bench.request["scopeNonce"]);
    let next = bench
        .join
        .sync(&with(bench.context.clone(), "generation", json!(2)));
    assert!(next.accepted);
    assert_ne!(next.scope_nonce, scope);
    let out = Ack {
        accepted: true,
        scope_nonce: None,
    };
    assert_eq!(bench.join.sync(&json!(null)), out);
    assert_eq!(bench.launch().await, Status::Denied);

    let refused = Ack {
        accepted: false,
        scope_nonce: None,
    };
    for (key, bad) in [
        ("origin", json!("http://chat.example.test")),
        ("origin", json!("file:///tmp")),
        ("origin", json!("https://u:p@host.test")),
        ("origin", json!("https://host.test/path")),
        ("origin", json!("https://host.test/")),
        ("origin", json!("https://host.test?x=1")),
        ("origin", json!("https://HOST.test")),
        (
            "origin",
            json!(format!("https://{}.test", "x".repeat(2048))),
        ),
        ("ownerId", json!("")),
        ("ownerId", json!("a/b")),
        ("ownerId", json!("x".repeat(129))),
        ("generation", json!(-1)),
        ("generation", json!(1.5)),
        ("generation", json!(MAX_SAFE_INTEGER + 1)),
        ("nonce", json!("x")),
        ("nonce", json!("00000000-0000-9000-8000-000000000001")),
        ("more", json!(1)),
    ] {
        assert!(bench.join.sync(&bench.context).accepted);
        let context = with(bench.context.clone(), key, bad);
        assert_eq!(bench.join.sync(&context), refused, "{context}");
        // The old one does not come back.
        assert_eq!(bench.launch().await, Status::Denied);
    }
    assert!(bench.seen().is_empty());
}

#[test]
fn a_release_build_refuses_a_server_on_this_computer() {
    let context = |origin: &str| {
        json!({ "origin": origin, "ownerId": OWNER, "generation": 0,
            "nonce": "00000000-0000-4000-8000-000000000001" })
    };
    assert!(Context::parse(&context("http://localhost:9090"), true).is_some());
    assert!(Context::parse(&context("http://localhost:9090"), false).is_none());
    assert!(Context::parse(&context("https://chat.example.test"), false).is_some());
}

#[tokio::test]
async fn requests_are_checked_before_anything_is_sent() {
    let bench = bench(|request| success(&data(request))).await;
    for (key, bad) in [
        ("url", json!("steam://run/730")),
        ("recipe", json!({})),
        ("accessToken", json!("x\nInjected: 1")),
        ("accessToken", json!("")),
        ("accessToken", json!("x".repeat(8193))),
        ("targetUserId", json!("../target")),
        ("offerRevision", json!(0)),
        ("offerRevision", json!(1.1)),
        ("offerRevision", json!(MAX_SAFE_INTEGER + 1)),
        ("ticketId", json!("opaque")),
        ("ticket", json!("A".repeat(42))),
        ("ticket", json!("+".repeat(43))),
        ("requestId", json!("id")),
        ("scopeNonce", json!(uuid())),
    ] {
        let request = with(bench.request.clone(), key, bad);
        assert_eq!(bench.join.launch(&request).await, Status::Denied, "{key}");
    }
    assert_eq!(bench.join.launch(&json!(null)).await, Status::Denied);
    assert!(bench.seen().is_empty());
    // None of these used the ticket up.
    assert_eq!(bench.launch().await, Status::Forwarded);
}

#[tokio::test]
async fn a_test_run_reaches_no_other_computer() {
    let bench = bench(|_| Vec::new()).await;
    let context = with(
        bench.context.clone(),
        "origin",
        json!("https://chat.example.test"),
    );
    let scope = bench.join.sync(&context).scope_nonce;
    let request = bench.again(scope.as_deref());
    assert_eq!(bench.join.launch(&request).await, Status::Error);
}

#[tokio::test]
async fn signing_out_or_a_new_context_ends_a_join_under_way() {
    for change in 0..3 {
        let bench = bench(|_| Vec::new()).await;
        let (join, request) = (Arc::clone(&bench.join), bench.request.clone());
        let pending = tokio::spawn(async move { join.launch(&request).await });
        bench.reached().await;
        assert_eq!(
            bench.join.launch(&bench.again(None)).await,
            Status::Busy,
            "one at a time"
        );
        match change {
            0 => bench.join.retire(),
            1 => assert!(bench.join.sync(&json!(null)).accepted),
            _ => {
                let context = with(bench.context.clone(), "nonce", json!(uuid()));
                assert!(bench.join.sync(&context).accepted);
            }
        }
        assert_eq!(pending.await.expect("task"), Status::Denied);
        assert!(bench.opened().is_empty());
        assert!(bench.join.state().pending.is_none());
    }
}

#[tokio::test]
async fn signing_out_while_steam_starts_is_not_reported_as_success() {
    let (called, finish) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (tell, wait) = (Arc::clone(&called), Arc::clone(&finish));
    let bench = bench_opening(
        |request| success(&data(request)),
        move |_| {
            tell.notify_one();
            let wait = Arc::clone(&wait);
            Box::pin(async move {
                wait.notified().await;
                Ok(())
            })
        },
    )
    .await;
    let (join, request) = (Arc::clone(&bench.join), bench.request.clone());
    let pending = tokio::spawn(async move { join.launch(&request).await });
    called.notified().await;
    bench.join.sync(&json!(null));
    finish.notify_one();
    assert_eq!(pending.await.expect("task"), Status::Denied);
}

#[tokio::test]
async fn answers_about_anything_else_open_nothing() {
    let recipe = |key: &str, value: &str| {
        let recipe = json!({ "adapter": "cs2-steam", "lobbyId": LOBBY, "inviterId": INVITER });
        with(recipe, key, json!(value))
    };
    for (key, value, status) in [
        ("viewer_user_id", json!("other"), Status::Denied),
        ("target_user_id", json!("other"), Status::Denied),
        ("ticket_id", json!(uuid()), Status::Denied),
        ("offer_revision", json!(9), Status::Denied),
        ("expires_at", json!("invalid"), Status::Denied),
        ("expires_at", json!(5), Status::Denied),
        (
            "expires_at",
            json!("2026-10-25T12:00:00+00:00"),
            Status::Denied,
        ),
        ("expires_at", json!("2026-13-45T12:00:00Z"), Status::Expired),
        ("expires_at", json!(in_seconds(-1)), Status::Expired),
        ("expires_at", json!(in_seconds(90)), Status::Denied),
        ("recipe", recipe("url", "https://foreign"), Status::Denied),
        ("recipe", recipe("adapter", "other"), Status::Denied),
        ("recipe", recipe("lobbyId", INVITER), Status::Denied),
        ("extra", json!(true), Status::Error),
    ] {
        let shown = format!("{key} {value}");
        let bench = bench(move |request| success(&with(data(request), key, value.clone()))).await;
        assert_eq!(bench.launch().await, status, "{shown}");
        assert!(bench.opened().is_empty(), "{shown}");
    }
}

#[tokio::test]
async fn other_answers_open_nothing() {
    let large = "x".repeat(MAX_ANSWER + 1);
    let chunked = format!(
        "HTTP/1.1 {OK}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{large}\r\n0\r\n\r\n",
        large.len()
    );
    for (reply, status) in [
        (http("401 No", ""), Status::Denied),
        (http("403 No", ""), Status::Denied),
        (http("404 No", ""), Status::Denied),
        (http("409 No", ""), Status::Denied),
        (http("410 Gone", ""), Status::Expired),
        (http("429 Slow", ""), Status::Error),
        (http("500 No", ""), Status::Error),
        (
            http("302 Found\r\nLocation: http://127.0.0.1:1/", ""),
            Status::Error,
        ),
        (
            http("200 OK\r\nContent-Type: text/html", "{}"),
            Status::Error,
        ),
        (
            http("200 OK\r\nContent-Type: application/jsonp", "{}"),
            Status::Error,
        ),
        (http("200 OK", "{}"), Status::Error),
        (http(OK, &large), Status::Error),
        (chunked.into_bytes(), Status::Error),
        (http(OK, "{"), Status::Error),
        (http(OK, r#"{"success":false,"data":{}}"#), Status::Error),
        (http(OK, r#"[true,{}]"#), Status::Error),
    ] {
        let shown = String::from_utf8_lossy(&reply[..60.min(reply.len())]).into_owned();
        let bench = bench(move |_| reply.clone()).await;
        assert_eq!(bench.launch().await, status, "{shown}");
        assert!(bench.opened().is_empty(), "{shown}");
        assert_eq!(bench.seen().len(), 1, "{shown}");
        // It can be tried again, but not with this ticket.
        assert_eq!(bench.launch().await, Status::Denied, "{shown}");
    }
}

#[tokio::test]
async fn the_time_limit_covers_the_answer_its_body_and_steam() {
    let half = format!("HTTP/1.1 {OK}\r\nContent-Length: 100\r\n\r\n{{");
    for reply in [Vec::new(), half.into_bytes()] {
        let mut bench = bench(move |_| reply.clone()).await;
        Arc::get_mut(&mut bench.join).expect("only one").limit = Duration::from_millis(100);
        assert_eq!(bench.launch().await, Status::Error);
        assert!(bench.opened().is_empty());
        assert!(bench.join.state().pending.is_none());
    }
    let slow = |_: &str| -> Opened { Box::pin(std::future::pending()) };
    let mut bench = bench_opening(|request| success(&data(request)), slow).await;
    Arc::get_mut(&mut bench.join).expect("only one").limit = Duration::from_millis(500);
    assert_eq!(bench.launch().await, Status::Error);
    assert_eq!(LIMIT, Duration::from_secs(8));
}

#[tokio::test]
async fn a_missing_steam_is_an_error_and_the_limit_survives_signing_in_again() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let missing = move |_: &str| -> Opened {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("not installed".into()) })
    };
    let bench = bench_opening(|request| success(&data(request)), missing).await;
    assert_eq!(bench.launch().await, Status::Error);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for _ in 0..12 {
        let context = with(bench.context.clone(), "nonce", json!(uuid()));
        let scope = bench.join.sync(&context).scope_nonce;
        bench.join.launch(&bench.again(scope.as_deref())).await;
    }
    assert_eq!(bench.seen().len(), ATTEMPTS);
}

#[test]
fn tries_and_used_tickets_are_forgotten_in_time() {
    let mut limiter = Limiter::default();
    let start = Instant::now();
    assert!(limiter.take(start, ["ticket", "request"]));
    let later = |seconds| start + Duration::from_secs(seconds);
    for (at, ids) in [
        (0, ["ticket", "new"]),
        (0, ["new", "request"]),
        (34, ["ticket", "x"]),
    ] {
        assert!(!limiter.take(later(at), ids), "{ids:?}");
    }
    assert!(limiter.take(later(35), ["ticket", "request"]));
    for n in 1..ATTEMPTS {
        assert!(limiter.take(later(36), [&format!("t{n}"), &format!("r{n}")]));
    }
    assert!(!limiter.take(later(44), ["a", "b"]));
    assert!(limiter.take(later(45), ["a", "b"]));
}
