//! Sends the page's `app://hichat/api/*` requests to the server.
//! Port of `proxyApiRequest` in electron/api-proxy.ts.
//!
//! The answer is collected whole before the page sees it: WebView2 requires
//! all the content to be there when the request's deferral completes.
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, StatusCode, redirect};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

use crate::cookies::{Jar, Mirror};
use crate::leases::{Binding, Leases};
use crate::upstream::{REQUEST_ID_HEADER, UPSTREAM_HEADER, is_loopback, origin_or_default, target};

pub struct Request {
    pub url: Url,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub mirror: Vec<Mirror>,
}

/// Never sent on: the shell's own routing, the page's (empty) cookies, and
/// what the HTTP client sets for its own connection.
const REQUEST_DROPS: &[&str] = &[
    UPSTREAM_HEADER,
    REQUEST_ID_HEADER,
    "cookie",
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "accept-encoding",
];

/// Never shown to the page: cookies belong to the jar, and the body arrives
/// here decoded and complete.
const RESPONSE_DROPS: &[&str] = &[
    "set-cookie",
    "connection",
    "keep-alive",
    "content-length",
    "content-encoding",
    "transfer-encoding",
];

/// ring, the provider crates/server uses too; it has no post-quantum key
/// exchange, which rustls marks deprecated.
#[allow(deprecated)]
pub fn install_tls_provider() {
    // An error means that one is installed, which is all that matters.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[derive(Clone)]
pub struct Relay {
    pub client: Client,
    pub jar: Arc<Jar>,
    pub leases: Leases,
    allow_loopback: bool,
    /// Test runs: nothing may leave this computer.
    pub only_loopback: bool,
}

impl Relay {
    pub fn new(jar: Arc<Jar>, leases: Leases, allow_loopback: bool) -> Result<Self, String> {
        // No total timeout: uploads and slow answers are the client's to end.
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            jar,
            leases,
            allow_loopback,
            only_loopback: false,
        })
    }

    /// An error becomes a failed fetch in the page. The text is for the log
    /// and holds no address, header or body.
    pub async fn send(&self, owner: &str, request: Request) -> Result<Response, String> {
        let header = |name: &str| {
            let found = request
                .headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name));
            found.map(|(_, value)| value.as_str())
        };
        let origin = origin_or_default(header(UPSTREAM_HEADER), self.allow_loopback);
        let lease = match header(REQUEST_ID_HEADER) {
            None => None,
            Some(id) => {
                let binding = Binding {
                    url: request.url.to_string(),
                    method: request.method.clone(),
                    upstream: origin.clone(),
                };
                Some(self.leases.claim(owner, id, &binding)?)
            }
        };
        let target = target(&request.url, &origin).map_err(|e| e.to_string())?;
        if self.only_loopback && !is_loopback(&target) {
            return Err("only local servers in a test run".into());
        }
        let Some(lease) = lease else {
            return self.fetch(target, request).await;
        };
        // Dropping the fetch closes its connection.
        tokio::select! {
            biased;
            () = lease.token.cancelled() => Err("cancelled".into()),
            response = self.fetch(target, request) => response,
        }
    }

    async fn fetch(&self, target: Url, request: Request) -> Result<Response, String> {
        let method = Method::from_bytes(request.method.as_bytes()).map_err(|e| e.to_string())?;
        let mut headers = HeaderMap::new();
        for (name, value) in &request.headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| e.to_string())?;
            if REQUEST_DROPS.contains(&name.as_str()) {
                continue;
            }
            let value = HeaderValue::from_bytes(value.as_bytes()).map_err(|e| e.to_string())?;
            headers.append(name, value);
        }
        if let Some(cookies) = self.jar.header(&target) {
            let mut value = HeaderValue::from_str(&cookies).map_err(|_| "unusable cookie")?;
            value.set_sensitive(true);
            headers.insert("cookie", value);
        }
        let bodyless = method == Method::GET || method == Method::HEAD;
        let mut builder = self.client.request(method, target.clone()).headers(headers);
        if !bodyless {
            builder = builder.body(request.body);
        }
        // `without_url`: a query can hold a ticket or a search text.
        let mut upstream = builder
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let status = upstream.status();
        // Only the first address was checked against the policy.
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err("redirect refused".into());
        }
        let jar = Arc::clone(&self.jar);
        let received = upstream.headers().clone();
        // A disk write; the answer waits for it.
        let mirror = tokio::task::spawn_blocking(move || {
            let cookies = received
                .get_all("set-cookie")
                .iter()
                .filter_map(|v| v.to_str().ok());
            jar.store(&target, cookies)
        })
        .await
        .map_err(|e| e.to_string())?;
        let headers = upstream
            .headers()
            .iter()
            .filter(|(name, _)| !RESPONSE_DROPS.contains(&name.as_str()))
            .map(|(name, value)| {
                // Header bytes are Latin-1, as fetch reads them.
                let value = value.as_bytes().iter().map(|b| char::from(*b)).collect();
                (name.to_string(), value)
            })
            .collect();
        let mut body = Vec::new();
        let empty = [
            StatusCode::NO_CONTENT,
            StatusCode::RESET_CONTENT,
            StatusCode::NOT_MODIFIED,
        ];
        if !empty.contains(&status) {
            while let Some(chunk) = upstream
                .chunk()
                .await
                .map_err(|e| e.without_url().to_string())?
            {
                body.extend_from_slice(&chunk);
            }
        }
        Ok(Response {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or_default().into(),
            headers,
            body,
            mirror,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    struct Bench {
        relay: Relay,
        dir: PathBuf,
        origin: String,
        listener: TcpListener,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn bench() -> Bench {
        install_tls_provider();
        let dir = test_dir("relay");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        let jar = Arc::new(Jar::open(dir.join("session.bin")));
        let relay = Relay::new(jar, Leases::default(), true).expect("relay");
        Bench {
            relay,
            dir,
            origin,
            listener,
        }
    }

    impl Bench {
        fn request(&self, method: &str, path: &str, extra: &[(&str, &str)]) -> Request {
            let mut headers = vec![("X-HiChat-Upstream".into(), self.origin.clone())];
            headers.extend(extra.iter().map(|(n, v)| ((*n).into(), (*v).into())));
            Request {
                url: Url::parse(&format!("app://hichat{path}")).expect("url"),
                method: method.into(),
                headers,
                body: Vec::new(),
            }
        }

        /// Answers one connection and returns what it was sent.
        async fn answer(&self, response: &str) -> String {
            let (mut socket, _) = self.listener.accept().await.expect("accept");
            let seen = read_request(&mut socket).await;
            socket.write_all(response.as_bytes()).await.expect("write");
            seen
        }

        async fn nobody_connects(&self) {
            let waited =
                tokio::time::timeout(Duration::from_millis(100), self.listener.accept()).await;
            assert!(waited.is_err(), "a request reached the server");
        }
    }

    async fn read_request(socket: &mut TcpStream) -> String {
        let mut seen = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let text = String::from_utf8_lossy(&seen).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .map_or(0, |n| n.parse().expect("length"));
                if seen.len() >= end + 4 + length {
                    return text;
                }
            }
            let read = socket.read(&mut buffer).await.expect("read");
            assert!(read > 0, "connection closed early");
            seen.extend_from_slice(&buffer[..read]);
        }
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi";

    #[tokio::test]
    async fn forwards_the_request_without_the_shells_headers() {
        let bench = bench().await;
        let mut request = bench.request(
            "POST",
            "/api/messages?x=1",
            &[
                ("Authorization", "Bearer t"),
                ("X-HiChat-Client", "electron"),
                ("Content-Type", "application/json"),
                ("Cookie", "stale=1"),
            ],
        );
        request.body = br#"{"a":1}"#.to_vec();
        let (response, seen) = tokio::join!(bench.relay.send("main", request), bench.answer(OK));
        let response = response.expect("response");
        assert_eq!(
            (response.status, response.body.as_slice()),
            (200, &b"hi"[..])
        );
        let seen = seen.to_lowercase();
        assert!(
            seen.starts_with("post /api/messages?x=1 http/1.1"),
            "{seen}"
        );
        assert!(seen.contains("authorization: bearer t"));
        assert!(seen.contains("x-hichat-client: electron"));
        assert!(seen.ends_with(r#"{"a":1}"#));
        for gone in ["x-hichat-upstream", "cookie", "stale"] {
            assert!(!seen.contains(gone), "{gone} in {seen}");
        }
    }

    #[tokio::test]
    async fn a_get_has_no_body() {
        let bench = bench().await;
        let mut request = bench.request("GET", "/api/x", &[]);
        request.body = b"ignored".to_vec();
        let (response, seen) = tokio::join!(bench.relay.send("main", request), bench.answer(OK));
        response.expect("response");
        assert!(!seen.contains("ignored") && !seen.contains("content-length"));
    }

    #[tokio::test]
    async fn cookies_stay_in_the_jar_and_return_to_the_server() {
        let bench = bench().await;
        let answer = "HTTP/1.1 200 OK\r\nSet-Cookie: hichat_refresh=s; Path=/api/auth; \
             Max-Age=60; HttpOnly; Secure\r\nSet-Cookie: hichat_media=m; Path=/api/uploads; \
             Max-Age=60; Secure\r\nX-Kept: yes\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let request = bench.request("POST", "/api/auth/login", &[]);
        let (response, _) = tokio::join!(bench.relay.send("main", request), bench.answer(answer));
        let response = response.expect("response");
        assert!(
            response
                .headers
                .iter()
                .any(|(n, v)| n == "x-kept" && v == "yes")
        );
        assert!(response.headers.iter().all(|(n, _)| n != "set-cookie"));
        assert!(matches!(&response.mirror[..], [Mirror::Set(c)] if c.value == "m"));

        let request = bench.request("POST", "/api/auth/refresh", &[]);
        let (_, seen) = tokio::join!(bench.relay.send("main", request), bench.answer(OK));
        assert!(seen.contains("cookie: hichat_refresh=s\r\n"), "{seen}");
        let request = bench.request("GET", "/api/users/me", &[]);
        let (_, seen) = tokio::join!(bench.relay.send("main", request), bench.answer(OK));
        assert!(!seen.contains("cookie:"));
    }

    #[tokio::test]
    async fn empty_statuses_and_error_statuses_are_answers() {
        let bench = bench().await;
        for (line, status) in [
            ("204 No Content", 204),
            ("304 Not Modified", 304),
            ("503 Service Unavailable", 503),
        ] {
            let answer = format!("HTTP/1.1 {line}\r\nConnection: close\r\n\r\n");
            let request = bench.request("GET", "/api/x", &[]);
            let (response, _) =
                tokio::join!(bench.relay.send("main", request), bench.answer(&answer));
            let response = response.expect("response");
            assert_eq!(response.status, status);
            assert!(response.body.is_empty());
        }
    }

    #[tokio::test]
    async fn a_redirect_is_refused_and_its_target_gets_nothing() {
        let bench = bench().await;
        let second = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let location = second.local_addr().expect("address");
        for status in [301, 302, 303, 307, 308] {
            let answer = format!(
                "HTTP/1.1 {status} Moved\r\nLocation: http://{location}/steal\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let request = bench.request("POST", "/api/x", &[("Authorization", "Bearer t")]);
            let (response, _) =
                tokio::join!(bench.relay.send("main", request), bench.answer(&answer));
            assert_eq!(response.unwrap_err(), "redirect refused");
        }
        let waited = tokio::time::timeout(Duration::from_millis(100), second.accept()).await;
        assert!(waited.is_err(), "the redirect was followed");
    }

    #[tokio::test]
    async fn an_unreachable_server_is_an_error_without_the_address() {
        let bench = bench().await;
        let free = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let origin = format!("http://{}", free.local_addr().expect("address"));
        drop(free);
        let mut request = bench.request("GET", "/api/x?ticket=private", &[]);
        request.headers = vec![(UPSTREAM_HEADER.into(), origin)];
        let error = bench.relay.send("main", request).await.unwrap_err();
        assert!(!error.contains("private"), "{error}");
    }

    fn binding(bench: &Bench, path: &str) -> Binding {
        Binding {
            url: format!("app://hichat{path}"),
            method: "GET".into(),
            upstream: bench.origin.clone(),
        }
    }

    #[tokio::test]
    async fn an_unknown_id_is_refused_before_any_connection() {
        let bench = bench().await;
        let unknown = uuid::Uuid::new_v4().to_string();
        for id in ["", "x", unknown.as_str()] {
            let request = bench.request("GET", "/api/x", &[("X-HiChat-Request-Id", id)]);
            assert!(bench.relay.send("main", request).await.is_err());
        }
        bench.nobody_connects().await;
    }

    #[tokio::test]
    async fn the_lease_lasts_until_the_end_of_the_body() {
        let bench = bench().await;
        let id = bench
            .relay
            .leases
            .reserve("main", &binding(&bench, "/api/x"))
            .expect("id");
        let request = bench.request("GET", "/api/x", &[("X-HiChat-Request-Id", &id)]);
        let server = async {
            let (mut socket, _) = bench.listener.accept().await.expect("accept");
            let seen = read_request(&mut socket).await;
            assert!(!seen.contains("x-hichat-request-id"));
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nh";
            socket.write_all(head).await.expect("write");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(bench.relay.leases.len(), 1);
            socket.write_all(b"i").await.expect("write");
        };
        let (response, ()) = tokio::join!(bench.relay.send("main", request), server);
        assert_eq!(response.expect("response").body, b"hi");
        assert_eq!(bench.relay.leases.len(), 0);
    }

    #[tokio::test]
    async fn cancelling_closes_the_connection_before_and_during_the_body() {
        for head in ["", "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\npart"] {
            let bench = bench().await;
            let id = bench
                .relay
                .leases
                .reserve("main", &binding(&bench, "/api/x"))
                .expect("id");
            let request = bench.request("GET", "/api/x", &[("X-HiChat-Request-Id", &id)]);
            let (closed, mut wait) = mpsc::channel(1);
            let server = async {
                let (mut socket, _) = bench.listener.accept().await.expect("accept");
                read_request(&mut socket).await;
                socket.write_all(head.as_bytes()).await.expect("write");
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert_eq!(bench.relay.leases.cancel("main", &id), Ok(true));
                // Zero bytes or a reset: either way the client is gone.
                let end = socket.read(&mut [0; 16]).await;
                closed
                    .send(matches!(end, Ok(0) | Err(_)))
                    .await
                    .expect("send");
            };
            let (response, ()) = tokio::join!(bench.relay.send("main", request), server);
            assert_eq!(response.unwrap_err(), "cancelled");
            assert_eq!(wait.recv().await, Some(true));
            assert_eq!(bench.relay.leases.len(), 0);
        }
    }
}
