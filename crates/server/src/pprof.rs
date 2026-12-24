//! The `/debug/pprof/` routes of pprof_debug.go (registerPprofRoutes), on
//! the mux only when `HICHAT_PPROF` is exactly "1", each behind the auth
//! and platform-admin gates.
//!
//! net/http/pprof serves the Go runtime's own profiles: heap and allocation
//! samples of the Go allocator, goroutine stacks, the Go scheduler's block
//! and mutex events, a CPU profile and an execution trace in Go's formats.
//! This process has no Go runtime, so there is nothing truthful to put in
//! those answers. What is kept is everything that does not depend on the
//! runtime: the routes and their gates (401 without a session, 403 for a
//! user who is not a platform admin, the mux's 405 and redirects), the
//! `cmdline` answer (the process arguments, NUL-separated), and Go's 404
//! for a profile name it does not know. A platform admin asking for a Go
//! profile gets 501 with `{"success":false,"error":"..."}` saying why, and
//! no error record (Go's 200 writes none).

use crate::frontend::go_writes;
use crate::goresp;
use crate::routes::{Gate, Route};
use crate::web::{App, Ctx, Handler, HandlerFuture, finish_unread};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use std::collections::HashMap;
use std::sync::Arc;

const fn route(method: &'static str, pattern: &'static str, handler: &'static str) -> Route {
    Route {
        method,
        pattern,
        gate: Gate::AuthAdmin,
        rate_limit: None,
        handler,
        golden: false,
    }
}

/// registerPprofRoutes' registrations, in its order. They follow
/// routes_table::ROUTES on the mux when pprof is enabled.
pub static ROUTES: &[Route] = &[
    route("GET", "/debug/pprof/", "pprof.Index"),
    route("GET", "/debug/pprof/cmdline", "pprof.Cmdline"),
    route("GET", "/debug/pprof/profile", "pprof.Profile"),
    route("GET", "/debug/pprof/symbol", "pprof.Symbol"),
    route("POST", "/debug/pprof/symbol", "pprof.Symbol"),
    route("GET", "/debug/pprof/trace", "pprof.Trace"),
    route("GET", "/debug/pprof/heap", "pprof.Handler"),
    route("GET", "/debug/pprof/goroutine", "pprof.Handler"),
    route("GET", "/debug/pprof/allocs", "pprof.Handler"),
    route("GET", "/debug/pprof/block", "pprof.Handler"),
    route("GET", "/debug/pprof/mutex", "pprof.Handler"),
];

/// The route a mux index past routes_table::ROUTES stands for.
pub fn route_at(index: usize) -> &'static Route {
    &ROUTES[index]
}

pub fn register(map: &mut HashMap<&'static str, Handler>) {
    map.insert("pprof.Index", index);
    map.insert("pprof.Cmdline", cmdline);
    map.insert("pprof.Profile", go_profile);
    map.insert("pprof.Symbol", go_profile);
    map.insert("pprof.Trace", go_profile);
    map.insert("pprof.Handler", go_profile);
}

/// The boot logger's record when the routes are on, as Go has it.
pub const BOOT_MESSAGE: &str =
    "pprof debug endpoints enabled (HICHAT_PPROF=1) \u{2014} gated behind platform-admin auth";

/// What an operator of this server has to know on top of that; printed
/// after it, a record of the Rust server alone.
pub const BOOT_NOTE: &str = "pprof: Go runtime profiles do not exist in the Rust server; /debug/pprof/cmdline answers, the profile routes answer 501";

/// runtime/pprof's predefined profiles: the names pprof.Lookup knows.
const GO_PROFILES: [&str; 6] = [
    "goroutine",
    "threadcreate",
    "heap",
    "allocs",
    "block",
    "mutex",
];

/// The name after `/debug/pprof/` in r.URL.Path.
fn profile_name(ctx: &Ctx) -> String {
    let path = crate::mux::path_unescape(ctx.request.uri().path());
    path.strip_prefix("/debug/pprof/")
        .unwrap_or_default()
        .to_string()
}

/// The 501 for a Go runtime profile. Go answers these routes 200, so its
/// RequestLogger never writes the "server error" record it keeps for a 5xx
/// nobody reported (HTTP_UNREPORTED, request_logger.go:212). The request is
/// marked as reported here so that `web::entry`'s port of that fallback
/// stays quiet too: an admin reading a profile route adds no `app_logs`
/// row on either server.
fn unavailable(what: &str) -> axum::http::Response<axum::body::Body> {
    crate::logx::claim_request_error();
    goresp::error_message(
        StatusCode::NOT_IMPLEMENTED,
        &format!(
            "not available in the Rust server: {what} is Go runtime tooling (net/http/pprof) and this process has no Go runtime to profile"
        ),
    )
}

/// pprof.Index: the profile list at the root, else handler(name).
fn index(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let name = profile_name(&ctx);
        let res = if name.is_empty() {
            unavailable("the pprof index")
        } else if GO_PROFILES.contains(&name.as_str()) {
            unavailable(&format!("the {name} profile"))
        } else {
            // handler.ServeHTTP for a name pprof.Lookup does not know:
            // serveError(w, 404, "Unknown profile").
            let mut headers = HeaderMap::new();
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            headers.insert("x-go-pprof", HeaderValue::from_static("1"));
            go_writes(
                ctx.request.method().as_str(),
                StatusCode::NOT_FOUND,
                headers,
                &[b"Unknown profile\n"],
            )
        };
        finish_unread(&mut ctx.request, res).await
    })
}

/// pprof.Cmdline: os.Args joined by NUL.
fn cmdline(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let args: Vec<String> = std::env::args_os()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        let res = go_writes(
            ctx.request.method().as_str(),
            StatusCode::OK,
            headers,
            &[args.join("\0").as_bytes()],
        );
        finish_unread(&mut ctx.request, res).await
    })
}

/// pprof.Profile, Symbol, Trace and Handler(name): Go runtime data.
fn go_profile(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let name = profile_name(&ctx);
        let what = match name.as_str() {
            "profile" => "the CPU profile".to_string(),
            "trace" => "the execution trace".to_string(),
            "symbol" => "the symbol lookup".to_string(),
            other => format!("the {other} profile"),
        };
        let res = unavailable(&what);
        finish_unread(&mut ctx.request, res).await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::{Mux, Outcome};

    #[test]
    fn routes_match_go_registrations() {
        let table: Vec<(&str, &str)> = ROUTES.iter().map(|r| (r.method, r.pattern)).collect();
        let mux = Mux::new(&table);
        let handler = |m: &str, p: &str| match mux.find(m, p, None) {
            Outcome::Route(i, _) => Some(route_at(i).handler),
            _ => None,
        };
        assert_eq!(handler("GET", "/debug/pprof/"), Some("pprof.Index"));
        assert_eq!(handler("HEAD", "/debug/pprof/"), Some("pprof.Index"));
        assert_eq!(
            handler("GET", "/debug/pprof/threadcreate"),
            Some("pprof.Index")
        );
        assert_eq!(handler("GET", "/debug/pprof/heap/x"), Some("pprof.Index"));
        assert_eq!(handler("GET", "/debug/pprof/heap"), Some("pprof.Handler"));
        assert_eq!(
            handler("GET", "/debug/pprof/cmdline"),
            Some("pprof.Cmdline")
        );
        assert_eq!(handler("GET", "/debug/pprof/symbol"), Some("pprof.Symbol"));
        assert_eq!(handler("POST", "/debug/pprof/symbol"), Some("pprof.Symbol"));
        assert_eq!(
            handler("GET", "/debug/pprof/profile"),
            Some("pprof.Profile")
        );
        assert_eq!(handler("GET", "/debug/pprof/trace"), Some("pprof.Trace"));
        assert_eq!(
            mux.find("POST", "/debug/pprof/heap", None),
            Outcome::MethodNotAllowed("GET, HEAD".into())
        );
        assert_eq!(
            mux.find("PUT", "/debug/pprof/symbol", None),
            Outcome::MethodNotAllowed("GET, HEAD, POST".into())
        );
        assert_eq!(
            mux.find("GET", "/debug/pprof", Some("x=1")),
            Outcome::Redirect("/debug/pprof/?x=1".into())
        );
        assert_eq!(mux.find("GET", "/debug/", None), Outcome::NotFound);
        assert!(ROUTES.iter().all(|r| r.gate == Gate::AuthAdmin));
        let mut map = HashMap::new();
        register(&mut map);
        assert!(ROUTES.iter().all(|r| map.contains_key(r.handler)));
    }

    /// Go's 200 for a profile leaves no error record; the 501 that stands
    /// in for it must not start one (web::entry logs every 5xx that nobody
    /// claimed as HTTP_UNREPORTED).
    #[tokio::test]
    async fn a_profile_501_claims_its_request_error() {
        let req = crate::logx::Request::new("rid".into(), "GET", "/debug/pprof/heap");
        let res = crate::logx::scope(req.clone(), async { unavailable("the heap profile") }).await;
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
        assert!(req.error_reported());
        assert_eq!(res.headers()["content-type"], "application/json");
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            &body[..],
            &b"{\"success\":false,\"error\":\"not available in the Rust server: the heap profile is Go runtime tooling (net/http/pprof) and this process has no Go runtime to profile\"}\n"[..]
        );
    }
}
