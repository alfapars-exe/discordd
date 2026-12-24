//! The request pipeline, layer for layer as server/main.go builds it:
//!
//! RequestLogger (X-Request-Id) -> BodyLimit -> Recover -> securityHeaders ->
//! finalHandler (CORS except for /ws) -> ServeMux -> route gate -> handler.

use crate::auth::user::User;
use crate::goresp::{self, GoError, Sentinel};
use crate::mux::{Mux, Outcome};
use crate::routes::{Gate, RateLimit, Route};
use crate::routes_table::ROUTES;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, header};
use futures_util::FutureExt;
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;

pub type HandlerFuture = Pin<Box<dyn Future<Output = Response<Body>> + Send>>;
pub type Handler = fn(Arc<App>, Ctx) -> HandlerFuture;

/// What a handler gets besides shared state.
pub struct Ctx {
    pub request: Request,
    pub params: Vec<String>,
    pub request_id: String,
    pub route: &'static Route,
    /// The authenticated user (password hash cleared), set by the auth gate.
    pub user: Option<User>,
    /// The bound auth session id from the access token's `sid` claim.
    pub session_id: String,
    /// The `{serverId}` the membership gate checked (ServerIDContextKey).
    pub server_id: String,
    /// The pooled connection the gates read on: session, user, membership
    /// and role reads share one checkout. A handler finds it here only when
    /// its route is listed in `routes::GATE_CONN`; `gate` returns it to the
    /// pool before every other handler and before any refusal is answered.
    /// It is `None` for a public route and for a bot token.
    pub conn: Option<crate::db::Conn>,
}

impl Ctx {
    /// r.PathValue(name): the wildcard's value, "" if the pattern has none.
    pub fn path_value(&self, name: &str) -> String {
        self.route
            .pattern
            .split('/')
            .filter(|seg| seg.starts_with('{'))
            .position(|seg| seg.trim_matches(['{', '}']).trim_end_matches("...") == name)
            .and_then(|i| self.params.get(i).cloned())
            .unwrap_or_default()
    }
}

pub struct App {
    pub mux: Mux,
    /// What a mux index stands for: routes_table::ROUTES, then the routes
    /// the environment turns on.
    routes: Vec<&'static Route>,
    pub handlers: HashMap<&'static str, Handler>,
    pub cors: Cors,
    pub csp: String,
    pub state: crate::state::State,
    pub auth: crate::auth::Auth,
    pub social: crate::social::Social,
    pub users: crate::users::Users,
    pub servers: crate::servers::Servers,
    pub messages: crate::messages::Messages,
    pub admin: crate::admin::Admin,
    pub msgextras: crate::msgextras::MsgExtras,
    pub notifications: crate::notifications::Notifications,
    pub email: crate::email::Email,
    pub exports: crate::export::Exports,
    pub dms: crate::dms::Dms,
    pub devices: crate::devices::Devices,
    pub groups: crate::groups::Groups,
    pub media: crate::media::Media,
    pub music: crate::music::Music,
    pub uploads: crate::uploads::Uploads,
    pub e2ee: crate::e2ee::E2ee,
    pub spam: crate::spam::Spam,
    pub diagnostics: crate::diagnostics::Diagnostics,
    pub frontend: crate::frontend::Frontend,
}

/// The domain services the handlers call.
pub struct Domains {
    pub auth: crate::auth::Auth,
    pub social: crate::social::Social,
    pub users: crate::users::Users,
    pub servers: crate::servers::Servers,
    pub messages: crate::messages::Messages,
    pub admin: crate::admin::Admin,
    pub msgextras: crate::msgextras::MsgExtras,
    pub notifications: crate::notifications::Notifications,
    pub email: crate::email::Email,
    pub exports: crate::export::Exports,
    pub dms: crate::dms::Dms,
    pub devices: crate::devices::Devices,
    pub groups: crate::groups::Groups,
    pub media: crate::media::Media,
    pub music: crate::music::Music,
    pub uploads: crate::uploads::Uploads,
    pub e2ee: crate::e2ee::E2ee,
    pub spam: crate::spam::Spam,
    pub diagnostics: crate::diagnostics::Diagnostics,
    pub frontend: crate::frontend::Frontend,
}

impl App {
    pub fn new(
        handlers: HashMap<&'static str, Handler>,
        cors: Cors,
        livekit_url: &str,
        state: crate::state::State,
        domains: Domains,
    ) -> Self {
        let mut routes: Vec<&'static Route> = ROUTES.iter().collect();
        // registerPprofRoutes: on the mux only with HICHAT_PPROF=1.
        if domains.frontend.pprof {
            routes.extend(crate::pprof::ROUTES);
        }
        // startMusicWorkerBridge: only with a worker token.
        if domains.music.worker.is_some() {
            routes.extend(crate::music::worker::ROUTES);
        }
        let table: Vec<(&str, &str)> = routes.iter().map(|r| (r.method, r.pattern)).collect();
        App {
            mux: Mux::new(&table),
            routes,
            handlers,
            cors,
            csp: content_security_policy(livekit_url),
            state,
            auth: domains.auth,
            social: domains.social,
            users: domains.users,
            servers: domains.servers,
            messages: domains.messages,
            admin: domains.admin,
            msgextras: domains.msgextras,
            notifications: domains.notifications,
            email: domains.email,
            exports: domains.exports,
            dms: domains.dms,
            devices: domains.devices,
            groups: domains.groups,
            media: domains.media,
            music: domains.music,
            uploads: domains.uploads,
            e2ee: domains.e2ee,
            spam: domains.spam,
            diagnostics: domains.diagnostics,
            frontend: domains.frontend,
        }
    }
}

// ---------------------------------------------------------------- security headers

fn content_security_policy(livekit_url: &str) -> String {
    let mut connect = String::from("connect-src 'self' wss: https:");
    if let Some(src) = trusted_livekit_ws_source(livekit_url) {
        connect.push(' ');
        connect.push_str(&src);
    }
    format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' blob:; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob: https:; font-src 'self' data:; media-src 'self' blob:; {connect}; \
         worker-src 'self' blob:; frame-ancestors 'none'; frame-src 'none'; object-src 'none'; \
         base-uri 'self'; form-action 'self'"
    )
}

/// routes_static.go trustedLiveKitWSSource: only a plain ws:// loopback URL is
/// added to connect-src.
fn trusted_livekit_ws_source(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains(['\r', '\n', '\t', ' ', '\0']) {
        return None;
    }
    let rest = raw.strip_prefix("ws://")?;
    if rest.contains(['?', '#', '@']) {
        return None;
    }
    let authority = rest.split('/').next()?;
    if authority.is_empty() || authority.ends_with(':') {
        return None;
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6.split_once(']')?;
        (h.to_string(), tail.strip_prefix(':').map(str::to_string))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (authority.to_string(), None),
        }
    };
    let ip: Option<std::net::IpAddr> = host.parse().ok();
    let loopback = match ip {
        Some(ip) => ip.is_loopback(),
        None => host.eq_ignore_ascii_case("localhost"),
    };
    if host.is_empty() || !loopback {
        return None;
    }
    let port: u16 = match port {
        None => 80,
        Some(p) => p.parse().ok().filter(|p| *p >= 1)?,
    };
    let host = match ip {
        Some(std::net::IpAddr::V6(_)) => format!("[{}]", host.to_lowercase()),
        _ => host.to_lowercase(),
    };
    Some(format!("ws://{host}:{port}"))
}

fn set_security_headers(headers: &mut HeaderMap, csp: &str) {
    let set = |headers: &mut HeaderMap, name: &'static str, value: &str| {
        let name = HeaderName::from_static(name);
        if !headers.contains_key(&name)
            && let Ok(v) = HeaderValue::from_str(value)
        {
            headers.insert(name, v);
        }
    };
    set(headers, "x-content-type-options", "nosniff");
    set(headers, "x-frame-options", "DENY");
    set(
        headers,
        "referrer-policy",
        "strict-origin-when-cross-origin",
    );
    set(headers, "permissions-policy", "geolocation=()");
    set(
        headers,
        "strict-transport-security",
        "max-age=63072000; includeSubDomains",
    );
    set(headers, "cross-origin-opener-policy", "same-origin");
    set(headers, "content-security-policy", csp);
}

// ---------------------------------------------------------------- CORS (rs/cors v1.11.1)

pub struct Cors {
    /// corsOrigins as initCORS logs them.
    pub configured: Vec<String>,
    origins: Vec<String>,
    wildcards: Vec<(String, String)>,
    all: bool,
}

const ALLOWED_METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
/// Sorted, lower-case: rs/cors SortedSet order.
const ALLOWED_HEADERS: [&str; 4] = ["authorization", "content-type", "range", "x-hichat-client"];

impl Cors {
    /// bootstrap.go initCORS.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Cors {
        let mut list: Vec<String> = vec![
            "capacitor://localhost".into(),
            "ionic://localhost".into(),
            "app://hichat".into(),
        ];
        if !env("HICHAT_MOBILE_ORIGINS").is_some_and(|v| v.eq_ignore_ascii_case("off")) {
            list.push("http://localhost".into());
            list.push("https://localhost".into());
        }
        let hichat_env = env("HICHAT_ENV").unwrap_or_default().to_lowercase();
        if hichat_env == "development" || hichat_env == "dev" {
            list.push("http://localhost:3030".into());
            list.push("http://localhost:1420".into());
        }
        if env("SPACE_ID").is_some_and(|v| !v.is_empty())
            || env("SDK_SPACE").is_some_and(|v| !v.is_empty())
        {
            list.push("https://huggingface.co".into());
        }
        if let Some(extra) = env("CORS_ORIGINS") {
            list.extend(
                extra
                    .split(',')
                    .map(str::trim)
                    .filter(|o| !o.is_empty())
                    .map(str::to_string),
            );
        }
        let mut cors = Cors {
            configured: list.clone(),
            origins: Vec::new(),
            wildcards: Vec::new(),
            all: false,
        };
        for origin in list {
            let origin = origin.to_lowercase();
            if origin == "*" {
                cors.all = true;
            } else if let Some(i) = origin.find('*') {
                cors.wildcards
                    .push((origin[..i].to_string(), origin[i + 1..].to_string()));
            } else {
                cors.origins.push(origin);
            }
        }
        cors
    }

    fn origin_allowed(&self, origin: &str) -> bool {
        if self.all {
            return true;
        }
        let origin = origin.to_lowercase();
        self.origins.contains(&origin)
            || self.wildcards.iter().any(|(pre, suf)| {
                origin.len() >= pre.len() + suf.len()
                    && origin.starts_with(pre.as_str())
                    && origin.ends_with(suf.as_str())
            })
    }

    /// internal.SortedSet.Accepts.
    fn headers_accepted(values: &[&str]) -> bool {
        let max_len = 1 + ALLOWED_HEADERS.iter().map(|h| h.len()).max().unwrap_or(0) + 1 + 1;
        let mut last: i64 = -1;
        let mut empty = 0;
        for value in values {
            let mut s: &str = value;
            loop {
                let end = s.len().min(max_len);
                let (name, rest, comma) = match s.as_bytes()[..end].iter().position(|b| *b == b',')
                {
                    Some(i) => (&s[..i], &s[i + 1..], true),
                    None => (s, "", false),
                };
                let Some(name) = trim_ows(name) else {
                    return false;
                };
                if name.is_empty() {
                    empty += 1;
                    if empty > 16 {
                        return false;
                    }
                } else {
                    let Some(pos) = ALLOWED_HEADERS.iter().position(|h| *h == name) else {
                        return false;
                    };
                    if pos as i64 <= last {
                        return false;
                    }
                    last = pos as i64;
                }
                if !comma {
                    break;
                }
                s = rest;
            }
        }
        true
    }
}

/// trimOWS with at most one space/tab on each side.
fn trim_ows(s: &str) -> Option<&str> {
    let ows = |b: u8| b == b' ' || b == b'\t';
    let mut t = s;
    let mut n = 0;
    while t.as_bytes().last().is_some_and(|b| ows(*b)) {
        n += 1;
        if n > 1 {
            return None;
        }
        t = &t[..t.len() - 1];
    }
    n = 0;
    while t.as_bytes().first().is_some_and(|b| ows(*b)) {
        n += 1;
        if n > 1 {
            return None;
        }
        t = &t[1..];
    }
    Some(t)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn append_vary(headers: &mut HeaderMap, value: &'static str) {
    headers.append(header::VARY, HeaderValue::from_static(value));
}

// ---------------------------------------------------------------- request id

fn safe_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
}

// ---------------------------------------------------------------- entry point

pub async fn entry(State(app): State<Arc<App>>, mut request: Request) -> Response<Body> {
    // readRequest returned: the connection's deadlines (linger.rs) follow
    // this request from here to the last byte of its response.
    let turn = crate::linger::Turn::begin(&mut request);
    // conn.serve, before any handler: an Expect other than 100-continue.
    if let Some(failed) = expectation_failed(&request) {
        return turn.respond(failed).await;
    }
    // net/http refuses a malformed path before any handler or middleware.
    // The answer carries Connection: close, so no unread body is waited for.
    if let Some(mut refused) = crate::nethttp::refuse(&request) {
        if refused.status() == StatusCode::OK {
            options_body(&mut request, &mut refused).await;
        }
        return turn.respond(refused).await;
    }
    // RequestLogger passes WebSocket paths straight through: no request id.
    // (r.URL.Path, the decoded path: `/%77s` is `/ws`.)
    let socket = is_socket_path(&crate::mux::path_unescape(request.uri().path()));
    let inbound = header_str(request.headers(), "x-request-id");
    let request_id = if socket {
        String::new()
    } else if safe_request_id(inbound) {
        inbound.to_string()
    } else {
        uuid::Uuid::new_v4().to_string()
    };
    let csp = app.csp.clone();
    let rid = request_id.clone();
    let raw_query = RawQuery::of(&request);
    let mut response = if socket {
        match AssertUnwindSafe(dispatch(app, request, request_id))
            .catch_unwind()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                goresp::error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
            }
        }
    } else {
        // RequestLogger's context: the request id, method, diagnostic path,
        // start time and the "error reported" state.
        let path = match request.extensions().get::<crate::linger::EmptyPath>() {
            Some(_) => "",
            None => request.uri().path(),
        };
        let req = crate::logx::Request::new(request_id.clone(), request.method().as_str(), path);
        req.set_ip(client_ip(&app, &request));
        let pending = crate::ops::http_stats::Pending::new(req.clone());
        crate::logx::scope(req, async move {
            let res = match AssertUnwindSafe(dispatch(app, request, request_id))
                .catch_unwind()
                .await
            {
                Ok(r) => r,
                Err(p) => {
                    let kind = if p.is::<&str>() || p.is::<String>() {
                        "string"
                    } else {
                        "unknown"
                    };
                    crate::logx::panic_recovered(kind);
                    goresp::error_message(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal server error",
                    )
                }
            };
            // RequestLogger's HTTPStatsSink and access line: every request
            // it sees, timed to where `next.ServeHTTP` returns.
            let res = crate::ops::http_stats::observe(res);
            pending.done();
            if res.status().is_server_error() {
                crate::logx::unreported(res.status().as_u16());
            }
            res
        })
        .await
    };
    // A WebSocket upgrade is hijacked in Go: gorilla writes the 101 itself,
    // without the headers the middleware set.
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        turn.hijacked();
        return response;
    }
    if let Some(query) = raw_query {
        query.restore(&mut response);
    }
    let headers = response.headers_mut();
    set_security_headers(headers, &csp);
    if !rid.is_empty()
        && let Ok(v) = HeaderValue::from_str(&rid)
    {
        headers.insert(HeaderName::from_static("x-request-id"), v);
    }
    crate::nethttp::status_text(&mut response);
    turn.respond(response).await
}

/// A query the http crate has only in escaped form (`linger::RawQuery`):
/// r.URL.RawQuery, and what `Uri::query` gives for it.
struct RawQuery {
    raw: Vec<u8>,
    escaped: String,
}

impl RawQuery {
    fn of(request: &Request) -> Option<RawQuery> {
        let crate::linger::RawQuery(raw) = request.extensions().get()?;
        Some(RawQuery {
            raw: raw.clone(),
            escaped: request.uri().query().unwrap_or("").to_string(),
        })
    }

    /// `location` with the query as it was sent: Go's redirects repeat
    /// r.URL.RawQuery.
    fn in_location(&self, location: &[u8]) -> Option<Vec<u8>> {
        let path = location
            .strip_suffix(self.escaped.as_bytes())
            .filter(|path| path.ends_with(b"?"))?;
        Some([path, self.raw.as_slice()].concat())
    }

    /// localRedirect (net/http fs.go) sets the query unescaped.
    fn restore(&self, response: &mut Response<Body>) {
        if response.status() != StatusCode::MOVED_PERMANENTLY {
            return;
        }
        let location = response.headers().get(header::LOCATION);
        if let Some(location) = location.and_then(|v| self.in_location(v.as_bytes()))
            && let Ok(v) = HeaderValue::from_bytes(&location)
        {
            response.headers_mut().insert(header::LOCATION, v);
        }
    }
}

/// globalOptionsHandler (net/http server.go) reads an `OPTIONS *` body
/// through a 4 KiB MaxBytesReader on the server's own response writer:
/// past the limit, requestTooLarge closes the connection and the answer
/// says so. A declared length is judged by `nethttp::refuse`; a chunked
/// body is read here, up to one byte past the limit.
async fn options_body(request: &mut Request, answer: &mut Response<Body>) {
    use futures_util::StreamExt;
    const LIMIT: usize = 4 << 10;
    if axum::body::HttpBody::size_hint(request.body())
        .exact()
        .is_some()
    {
        return;
    }
    let mut body = std::mem::take(request.body_mut()).into_data_stream();
    let mut read = 0usize;
    while let Some(Ok(chunk)) = body.next().await {
        read += chunk.len();
        if read > LIMIT {
            answer
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            return;
        }
    }
}

/// ratelimit.ExtractIP(r), for the access line.
fn client_ip(app: &App, request: &Request) -> String {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let first = |name: &str| {
        request
            .headers()
            .get(name)
            .map(|v| crate::gojson::go_lossy(v.as_bytes()))
    };
    crate::ratelimit::extract_ip(
        peer,
        first("x-forwarded-for").as_deref(),
        first("x-real-ip").as_deref(),
        &app.auth.trusted_proxies,
    )
}

/// The paths RequestLogger and finalHandler (server/main.go:411) pass
/// straight to the mux: `r.URL.Path == "/ws" || isMusicWorkerSocketPath`.
fn is_socket_path(path: &str) -> bool {
    matches!(
        path,
        "/ws" | "/api/internal/music-worker/control" | "/api/internal/music-worker/job"
    )
}

/// conn.serve (net/http server.go, after readRequest): a request whose
/// Expect is not 100-continue gets sendExpectationFailed, `417` with
/// `Connection: close`, before any handler or middleware, and the
/// connection ends. hasToken on the first Expect value.
fn expectation_failed(request: &Request) -> Option<Response<Body>> {
    let expect = request.headers().get(header::EXPECT)?.as_bytes();
    if expect.is_empty() || crate::conn_head::has_token(expect, b"100-continue") {
        return None;
    }
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::EXPECTATION_FAILED;
    res.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    Some(res)
}

async fn dispatch(app: Arc<App>, request: Request, request_id: String) -> Response<Body> {
    // WebSocket upgrades bypass CORS; ws.CheckOrigin does its own validation.
    // finalHandler compares the decoded path.
    if is_socket_path(&crate::mux::path_unescape(request.uri().path())) {
        return route(app, request, request_id).await;
    }
    // finalHandler: outside /api/ and /static/ a server with a web client
    // answers with the invite page for crawlers or the client, without CORS.
    if crate::frontend::handles(&app, &request) {
        return crate::frontend::serve(&app, request, &request_id).await;
    }
    let headers = request.headers().clone();
    let method = request.method().clone();
    let origin = header_str(&headers, "origin").to_string();
    let allowed = app.cors.origin_allowed(&origin);

    if method == Method::OPTIONS
        && !header_str(&headers, "access-control-request-method").is_empty()
    {
        // handlePreflight, then 204 (no passthrough).
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        let h = res.headers_mut();
        append_vary(
            h,
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        );
        if origin.is_empty() || !allowed {
            return res;
        }
        let req_method = header_str(&headers, "access-control-request-method");
        if !(req_method == "OPTIONS" || ALLOWED_METHODS.contains(&req_method)) {
            return res;
        }
        let req_headers: Vec<&str> = headers
            .get_all("access-control-request-headers")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        let found = !req_headers.is_empty();
        if found && !Cors::headers_accepted(&req_headers) {
            return res;
        }
        if let Some(v) = headers.get("origin") {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                if app.cors.all {
                    HeaderValue::from_static("*")
                } else {
                    v.clone()
                },
            );
        }
        if let Some(v) = headers.get("access-control-request-method") {
            h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, v.clone());
        }
        if found && !req_headers[0].is_empty() {
            for v in headers.get_all("access-control-request-headers") {
                h.append(header::ACCESS_CONTROL_ALLOW_HEADERS, v.clone());
            }
        }
        h.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        return res;
    }

    // handleActualRequest: its headers are written before the handler runs.
    let mut cors_headers = HeaderMap::new();
    append_vary(&mut cors_headers, "Origin");
    if !origin.is_empty() && allowed && ALLOWED_METHODS.contains(&method.as_str()) {
        if let Some(v) = headers.get("origin") {
            cors_headers.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                if app.cors.all {
                    HeaderValue::from_static("*")
                } else {
                    v.clone()
                },
            );
        }
        cors_headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Content-Range"),
        );
        cors_headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
    let mut res = route(app, request, request_id).await;
    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        return res;
    }
    let h = res.headers_mut();
    let handler_vary: Vec<HeaderValue> = h.get_all(header::VARY).iter().cloned().collect();
    h.remove(header::VARY);
    for (name, value) in cors_headers.iter() {
        if name != header::VARY && !h.contains_key(name) {
            h.insert(name.clone(), value.clone());
        }
    }
    for v in cors_headers
        .get_all(header::VARY)
        .iter()
        .chain(handler_vary.iter())
    {
        h.append(header::VARY, v.clone());
    }
    res
}

async fn route(app: Arc<App>, mut request: Request, request_id: String) -> Response<Body> {
    let method = request.method().as_str().to_string();
    // ServeMux.ServeHTTP: a request for `*` (any method but OPTIONS, which
    // never gets here) is a 400 that closes an HTTP/1.1 connection.
    if request.uri().path() == "*" {
        // WriteHeader alone: a HEAD answer has no Content-Length.
        let mut res = Response::new(crate::servecontent::no_body(&method));
        *res.status_mut() = StatusCode::BAD_REQUEST;
        if request.version() >= axum::http::Version::HTTP_11 {
            res.headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        return finish_unread(&mut request, res).await;
    }
    // An absolute-form target without a path: r.URL.Path is "" (the mux
    // redirects it to "/"), where the http crate has "/".
    let raw_path = if request
        .extensions()
        .get::<crate::linger::EmptyPath>()
        .is_some()
    {
        String::new()
    } else {
        request.uri().path().to_string()
    };
    let raw_query = request.uri().query().map(str::to_string);
    match app.mux.find(&method, &raw_path, raw_query.as_deref()) {
        Outcome::Redirect(location) => {
            let location = RawQuery::of(&request)
                .and_then(|q| q.in_location(location.as_bytes()))
                .unwrap_or(location.into_bytes());
            finish_unread(&mut request, goresp::redirect_307(&method, &location)).await
        }
        Outcome::NotFound => {
            let res = goresp::http_error(StatusCode::NOT_FOUND, "404 page not found");
            finish_unread(&mut request, res).await
        }
        Outcome::MethodNotAllowed(allow) => {
            let mut res = goresp::http_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
            if let Ok(v) = HeaderValue::from_str(&allow) {
                res.headers_mut().insert(header::ALLOW, v);
            }
            finish_unread(&mut request, res).await
        }
        Outcome::Route(index, params) => {
            let route = app.routes[index];
            crate::logx::set_route(route.method, route.pattern);
            let ctx = Ctx {
                request,
                params,
                request_id,
                route,
                user: None,
                session_id: String::new(),
                server_id: String::new(),
                conn: None,
            };
            gate(app, ctx).await
        }
    }
}

// ---------------------------------------------------------------- gates

async fn gate(app: Arc<App>, mut ctx: Ctx) -> Response<Body> {
    let refusal = refuse(&app, &mut ctx).await;
    let handler = app.handlers.get(ctx.route.handler).copied();
    // The connection the gates read on goes back to the pool here unless
    // the route hands it on (routes::GATE_CONN). So it is never held while
    // a refusal waits for the rest of the client's body, nor by a handler
    // that reads a body, serves a file, calls out or upgrades to a
    // WebSocket, nor by one that would check out a second connection.
    if !hands_on(ctx.route, refusal.is_some(), handler.is_some()) {
        ctx.conn = None;
    }
    if let Some(refusal) = refusal {
        return finish_unread(&mut ctx.request, refusal).await;
    }
    match handler {
        Some(handler) => detached(handler(app, ctx)).await,
        None => not_ported(&ctx, ctx.route.handler),
    }
}

/// Whether the gates' connection goes on to the handler.
fn hands_on(route: &Route, refused: bool, ported: bool) -> bool {
    !refused && ported && route.gate_conn()
}

/// Runs a handler the way net/http runs one: in its own task, to its end,
/// whether or not the client is still there. hyper drops the request future
/// when the client closes the connection mid-request; a handler polled
/// inside that future would stop at whatever await it had reached, between
/// a file write and its row, or between a committed delete and its event,
/// audit row or cache invalidation. A Go handler goroutine keeps running
/// (parity-notes/w6-conn.md has what its cancelled request context changes).
///
/// The task keeps the request's logx scope, and a panic is raised again
/// here, so `entry`'s catch_unwind answers 500 and records it as before.
async fn detached(work: HandlerFuture) -> Response<Body> {
    let task = match crate::logx::current() {
        Some(req) => tokio::spawn(crate::logx::scope(
            req,
            crate::ops::http_stats::handler(work),
        )),
        None => tokio::spawn(work),
    };
    // Dropped while waiting: the client went away, and the handler's end
    // makes the request's HTTP-window observation.
    let waiting = crate::ops::http_stats::Waiting::new();
    let joined = task.await;
    waiting.done();
    match joined {
        Ok(res) => res,
        Err(e) => match e.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            // Cancelled: only when the runtime is shutting down.
            Err(_) => {
                goresp::error_message(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
            }
        },
    }
}

/// net/http's maxPostHandlerReadBytes: what the server reads of a body the
/// handler left unread before it answers, to keep the connection usable.
const MAX_POST_HANDLER_READ: usize = 256 << 10;

/// What Go's response writer does with a request body nobody read
/// (chunkWriter.writeHeader): up to 256 KiB more is read and discarded, so
/// the client sees the answer instead of a reset connection; a longer body,
/// or one still waiting for `100 Continue`, closes the connection after the
/// answer (`Connection: close`). When the connection closes in any case
/// (closeAfterReply: `closes_anyway`), nothing is read and the answer goes
/// out at once.
pub(crate) async fn finish_unread(
    request: &mut Request,
    mut res: Response<Body>,
) -> Response<Body> {
    use futures_util::StreamExt;
    // The handler has answered: the discard below is the server's, after
    // `next.ServeHTTP` returned (finishRequest), and not timed.
    crate::ops::http_stats::answered(&res);
    if closes_anyway(request) {
        return res;
    }
    // The expectContinueReader exists only for a body (ContentLength != 0):
    // without one, `Expect: 100-continue` changes nothing.
    let expects_continue = !axum::body::HttpBody::is_end_stream(request.body())
        && crate::linger::expects_continue(request);
    // A body declared longer than the limit is not read at all
    // (body.unreadDataSizeLocked; nothing of it has been read here).
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let close = if expects_continue || declared.is_some_and(|n| n >= MAX_POST_HANDLER_READ as u64) {
        true
    } else {
        let body = std::mem::replace(request.body_mut(), Body::empty());
        let mut stream = body.into_data_stream();
        let mut read = 0usize;
        let mut too_big = false;
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                too_big = true;
                break;
            };
            read += chunk.len();
            if read > MAX_POST_HANDLER_READ {
                too_big = true;
                break;
            }
        }
        too_big
    };
    if close {
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    res
}

/// The connection ends after this request whatever becomes of its body:
/// response.wantsClose (`Connection: close`), or a request older than
/// HTTP/1.1 without `Connection: keep-alive` (net/http server.go:1391-1403).
fn closes_anyway(request: &Request) -> bool {
    let has = |token: &[u8]| {
        request
            .headers()
            .get_all(header::CONNECTION)
            .iter()
            .any(|v| crate::conn_head::has_token(v.as_bytes(), token))
    };
    has(b"close") || (request.version() < axum::http::Version::HTTP_11 && !has(b"keep-alive"))
}

/// The gates in front of the handler: the per-IP limiter, authentication,
/// membership, permission and platform-admin checks. A refusal is the
/// response to send.
async fn refuse(app: &Arc<App>, ctx: &mut Ctx) -> Option<Response<Body>> {
    // The per-IP limiters wrap the gated handler (init_routes.go deviceEnum,
    // refresh), so they count requests before authentication.
    if let Some(kind) = ctx.route.rate_limit {
        let limiter = match kind {
            RateLimit::Refresh => &app.auth.refresh_limiter,
            RateLimit::DeviceEnum => &app.auth.device_enum_limiter,
        };
        let ip = crate::auth::handlers::client_ip(app, ctx);
        if let Some(res) = crate::auth::handlers::rate_limit_by_ip(limiter, &ip) {
            return Some(res);
        }
    }
    if ctx.route.gate != Gate::Public {
        if let Err(res) = require_auth(app, ctx).await {
            return Some(res);
        }
        match ctx.route.gate {
            Gate::Auth => {}
            Gate::AuthServer => {
                if let Err(res) = require_member(app, ctx).await {
                    return Some(res);
                }
            }
            Gate::AuthServerPerm(name) => {
                if let Err(res) = require_member(app, ctx).await {
                    return Some(res);
                }
                let (user_id, server_id, request_id, bit) = match permission_check(ctx, name) {
                    Ok(v) => v,
                    Err(res) => return Some(res),
                };
                let conn = ctx.conn.as_deref_mut();
                if let Err(res) =
                    check_permission(app, conn, user_id, server_id, request_id, bit).await
                {
                    return Some(res);
                }
            }
            Gate::AuthAdmin => {
                // PlatformAdminMiddleware.Require.
                match ctx.user.as_ref() {
                    None => {
                        return Some(goresp::error_message(
                            StatusCode::UNAUTHORIZED,
                            "user not found in context",
                        ));
                    }
                    Some(u) if !u.is_platform_admin => {
                        return Some(goresp::error_message(
                            StatusCode::FORBIDDEN,
                            "platform admin access required",
                        ));
                    }
                    Some(_) => {}
                }
            }
            Gate::Public => unreachable!(),
        }
    }
    None
}

/// ServerMembershipMiddleware.Require.
async fn require_member(app: &App, ctx: &mut Ctx) -> Result<(), Response<Body>> {
    let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "user not found in context",
        ));
    };
    let server_id = ctx.path_value("serverId");
    if server_id.is_empty() {
        return Err(goresp::error_message(
            StatusCode::BAD_REQUEST,
            "serverId is required",
        ));
    }
    // On the connection the auth gate left; a bot token left none.
    let member = match ctx.conn.as_deref_mut() {
        Some(conn) => crate::servers::repo::is_member(conn, &server_id, &user_id).await,
        None => app.servers.is_member(&server_id, &user_id).await,
    };
    match member {
        Ok(true) => {
            ctx.server_id = server_id;
            Ok(())
        }
        Ok(false) => Err(goresp::error_message(
            StatusCode::FORBIDDEN,
            "you are not a member of this server",
        )),
        Err(e) => Err(error_ctx_500(
            &ctx.request_id,
            "failed to check server membership",
            &e,
        )),
    }
}

/// What check_permission needs, taken out of the request first, or the
/// refusal.
fn permission_check(
    ctx: &Ctx,
    name: &str,
) -> Result<(String, String, String, i64), Response<Body>> {
    let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "user not found in context",
        ));
    };
    let Some(bit) = crate::servers::perm::bit(name) else {
        return Err(not_ported(ctx, name));
    };
    Ok((user_id, ctx.server_id.clone(), ctx.request_id.clone(), bit))
}

/// PermissionMiddleware.Require(perm): the member's role bits from the
/// five-second permission cache (`permcache::SERVER_PERMS`). A miss reads
/// on `conn`, the gates' connection. Checking another one out while that
/// one is held would be a nested acquire: with every pooled connection
/// parked in such a request, they and everybody else would wait until the
/// pool's limit on the wait (30 s, `vendor/sqlx-core`) fails them. Only a
/// request without a gate connection (a bot token) checks
/// out here.
async fn check_permission(
    app: &App,
    conn: Option<&mut sqlx::PgConnection>,
    user_id: String,
    server_id: String,
    request_id: String,
    bit: i64,
) -> Result<(), Response<Body>> {
    let permissions = match conn {
        Some(conn) => crate::permcache::server_permissions_on(conn, &user_id, &server_id).await,
        None => crate::permcache::server_permissions(&app.auth.pool, &user_id, &server_id).await,
    };
    match permissions {
        Ok(p) if crate::servers::perm::has(p, bit) => Ok(()),
        Ok(_) => Err(goresp::error_message(
            StatusCode::FORBIDDEN,
            "insufficient permissions",
        )),
        Err(crate::permcache::PermError::Db(e)) => {
            Err(error_ctx_500(&request_id, "failed to get user roles", &e))
        }
        Err(e) => Err(error_ctx_500_text(
            &request_id,
            "failed to get user roles",
            &e,
            &e.to_string(),
        )),
    }
}

/// pkg.ErrorCtx with a 5xx status: the given message, code INTERNAL.
pub(crate) fn error_ctx_500(request_id: &str, message: &str, err: &sqlx::Error) -> Response<Body> {
    error_ctx_500_text(request_id, message, err, &crate::logx::db_err_text(err))
}

/// error_ctx_500 for an error that is not a bare database error: `log_text`
/// is what Go's record carries.
pub(crate) fn error_ctx_500_text(
    request_id: &str,
    message: &str,
    err: &dyn std::fmt::Display,
    log_text: &str,
) -> Response<Body> {
    eprintln!("ERROR {message} request_id={request_id} err={err}");
    crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", log_text);
    goresp::write_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        message,
        "INTERNAL",
        request_id,
    )
}

/// middleware.AuthMiddleware.Require: the user row comes from the 30-second
/// identity cache (`permcache::AUTH_USERS`) when present; the token version
/// and suspension checks run against that row, as in Go.
///
/// The session read checks a connection out, the user read on a cache miss
/// runs on the same one, and it is left in `ctx.conn` for the membership
/// and permission gates. Go checks out per statement and pays nothing on
/// release; sqlx pings on every release, so each checkout saved is a round
/// trip saved. The statements and their order are Go's.
async fn require_auth(app: &App, ctx: &mut Ctx) -> Result<(), Response<Body>> {
    let auth = header_str(ctx.request.headers(), "authorization").to_string();
    if auth.is_empty() {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "authorization header required",
        ));
    }
    let Some(token) = auth.strip_prefix("Bearer ") else {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "invalid authorization format, use: Bearer <token>",
        ));
    };
    if token.starts_with(crate::admin::bots::BOT_TOKEN_PREFIX) {
        return require_bot(app, ctx, token).await;
    }
    let Some(claims) = app.auth.parse_access_token(token) else {
        return Err(goresp::error(
            &GoError::new(Sentinel::Unauthorized, "invalid token"),
            &ctx.request_id,
        ));
    };
    if !claims.scope.is_empty() {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "token scope not valid for this endpoint",
        ));
    }
    let mut conn = match app
        .auth
        .validate_session_conn(&claims.user_id, &claims.session_id)
        .await
    {
        Ok(conn) => conn,
        Err(e) => {
            return Err(match e {
                crate::auth::AuthError::Go(e) => goresp::error(&e, &ctx.request_id),
                _ => goresp::error(&GoError::bare(Sentinel::Internal), &ctx.request_id),
            });
        }
    };
    let user = match crate::permcache::AUTH_USERS.get(&claims.user_id) {
        Some(user) => user,
        None => {
            let loaded = crate::auth::repo::user_by_id(&mut conn, &claims.user_id).await;
            let Ok(Some(mut user)) = loaded else {
                return Err(goresp::error_message(
                    StatusCode::UNAUTHORIZED,
                    "user not found",
                ));
            };
            user.password_hash.clear();
            crate::permcache::AUTH_USERS.set(user.clone());
            user
        }
    };
    if claims.token_version < user.token_version {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "token revoked (logged out from all devices)",
        ));
    }
    if user.is_platform_banned {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "account suspended",
        ));
    }
    ctx.user = Some(user);
    ctx.session_id = claims.session_id;
    ctx.conn = Some(conn);
    Ok(())
}

/// The bot path of AuthMiddleware.Require: no JWT, no token version and no
/// auth session; revocation lives on the bot_tokens row. It keeps its own
/// checkouts and leaves `ctx.conn` empty, so the gates and the handler
/// behind a bot token check out for themselves.
async fn require_bot(app: &App, ctx: &mut Ctx, token: &str) -> Result<(), Response<Body>> {
    let Some(bot_id) = crate::admin::bots::validate_bot_token(&app.auth.pool, token).await else {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "invalid bot token",
        ));
    };
    let loaded = match app.auth.pool.acquire().await {
        Ok(mut conn) => crate::auth::repo::user_by_id(&mut conn, &bot_id).await,
        Err(e) => Err(e),
    };
    let Ok(Some(mut user)) = loaded else {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "bot user not found",
        ));
    };
    if !user.is_bot || user.is_platform_banned {
        return Err(goresp::error_message(
            StatusCode::UNAUTHORIZED,
            "account suspended",
        ));
    }
    user.password_hash.clear();
    ctx.user = Some(user);
    Ok(())
}

/// An honest placeholder: the route exists but its handler is not ported yet.
fn not_ported(_ctx: &Ctx, what: &str) -> Response<Body> {
    goresp::error_message(
        StatusCode::NOT_IMPLEMENTED,
        &format!("not implemented in the Rust server yet: {what}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn livekit_csp_source_only_for_loopback_ws() {
        assert_eq!(
            trusted_livekit_ws_source("ws://localhost:7880"),
            Some("ws://localhost:7880".into())
        );
        assert_eq!(
            trusted_livekit_ws_source("ws://127.0.0.1"),
            Some("ws://127.0.0.1:80".into())
        );
        assert_eq!(
            trusted_livekit_ws_source("ws://[::1]:7880"),
            Some("ws://[::1]:7880".into())
        );
        for bad in [
            "",
            "wss://localhost:7880",
            "ws://example.com:7880",
            "ws://localhost:",
            "ws://u@localhost",
            "ws://localhost?x",
        ] {
            assert_eq!(trusted_livekit_ws_source(bad), None, "{bad}");
        }
    }

    #[test]
    fn cors_header_list_rules() {
        assert!(Cors::headers_accepted(&["content-type,x-hichat-client"]));
        assert!(Cors::headers_accepted(&["authorization, content-type"]));
        assert!(
            !Cors::headers_accepted(&["x-hichat-client,content-type"]),
            "must be sorted"
        );
        assert!(!Cors::headers_accepted(&["x-forbidden"]));
        assert!(
            !Cors::headers_accepted(&["Content-Type"]),
            "browsers send lower case"
        );
    }

    #[test]
    fn request_id_alphabet() {
        assert!(safe_request_id("contract-req.1:a_b"));
        assert!(!safe_request_id("bad id!"));
        assert!(!safe_request_id(&"a".repeat(129)));
    }

    #[test]
    fn the_gate_connection_is_handed_on_only_to_a_flagged_ported_handler() {
        let route = |method: &str, pattern: &str| {
            ROUTES
                .iter()
                .find(|r| r.method == method && r.pattern == pattern)
                .unwrap()
        };
        let list = route("GET", "/api/servers");
        assert!(hands_on(list, false, true));
        // A refusal answers after reading what is left of the body.
        assert!(!hands_on(list, true, true));
        assert!(!hands_on(list, false, false));
        // Body readers, the upgrade and every other route: never.
        let kept = ROUTES.iter().filter(|r| hands_on(r, false, true)).count();
        assert_eq!(kept, crate::routes::GATE_CONN.len());
        for (method, pattern) in [
            ("POST", "/api/servers/{serverId}/channels/{id}/messages"),
            ("GET", "/ws"),
            ("GET", "/api/users/me"),
        ] {
            assert!(!hands_on(route(method, pattern), false, true), "{pattern}");
        }
    }

    #[tokio::test]
    async fn a_handler_runs_to_its_end_when_its_request_is_dropped() {
        // hyper drops the request future when the client goes away.
        let (done, finished) = tokio::sync::oneshot::channel();
        let work: HandlerFuture = Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let _ = done.send("row written, event sent");
            Response::new(Body::empty())
        });
        let request = detached(work);
        tokio::select! {
            _ = request => panic!("the handler cannot be done yet"),
            () = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
        assert_eq!(finished.await, Ok("row written, event sent"));
    }

    #[tokio::test]
    async fn a_detached_handler_keeps_the_request_scope() {
        let req = crate::logx::Request::new("rid-1".into(), "GET", "/api/x");
        let res = crate::logx::scope(
            req.clone(),
            detached(Box::pin(async {
                // A handler's own awaits stay inside the scope.
                tokio::task::yield_now().await;
                let seen = crate::logx::current().expect("request scope");
                crate::logx::set_route("GET", "/api/x");
                assert!(crate::logx::claim_request_error());
                let mut res = Response::new(Body::empty());
                *res.status_mut() = if Arc::ptr_eq(&seen, &crate::logx::current().unwrap()) {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::IM_A_TEAPOT
                };
                res
            })),
        )
        .await;
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        // What the handler recorded is on the request the logger reads.
        assert_eq!(req.route(), "GET /api/x");
        assert!(req.error_reported());
        // Outside a request (the WebSocket paths) there is no scope to keep.
        let res = detached(Box::pin(async {
            assert!(crate::logx::current().is_none());
            Response::new(Body::empty())
        }))
        .await;
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_detached_handler_panic_reaches_the_recover_layer() {
        let caught = AssertUnwindSafe(detached(Box::pin(async {
            tokio::task::yield_now().await;
            panic!("handler bug");
        })))
        .catch_unwind()
        .await;
        let payload = caught.expect_err("the panic is raised again");
        // The payload entry's recover layer classifies ("string").
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"handler bug"));
    }
}
