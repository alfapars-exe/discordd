//! HICHAT_MAINTENANCE=1 (server/maintenance_mode.go): a listener that
//! answers the health check and refuses everything else, started before
//! logx.Init, the database and every worker (main.go:53-58). No signal
//! handler is installed: an interrupt or SIGTERM ends the process.

use crate::linger::{LingerListener, Peer, Turn};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, Response, StatusCode, header};

const HEALTH: &str = r#"{"status":"maintenance","service":"hichat"}"#;
const REFUSED: &str =
    r#"{"success":false,"code":"MAINTENANCE","error":"Service temporarily unavailable"}"#;

/// maintenanceHandler.
fn answer(method: &Method, path: &str) -> Response<Body> {
    let healthy = method == Method::GET && crate::logx::unescape_path(path) == "/api/health";
    let mut res = Response::new(Body::from(if healthy { HEALTH } else { REFUSED }));
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if !healthy {
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        *res.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    }
    if method == Method::CONNECT {
        crate::nethttp::connect_refused(&mut res);
    }
    res
}

async fn entry(mut request: Request) -> Response<Body> {
    let turn = Turn::begin(&mut request);
    // Only ReadHeaderTimeout and IdleTimeout are set on this server.
    turn.clear_deadlines();
    if let Some(refused) = crate::nethttp::refuse(&request) {
        return turn.respond(refused).await;
    }
    let res = answer(request.method(), request.uri().path());
    turn.respond(res).await
}

/// serveMaintenance: returns only with the listener's error.
pub async fn serve(host: &str, port: i64) -> String {
    let listener = match crate::listen::tcp(&crate::listen::join_host_port(host, port)).await {
        Ok(l) => l,
        Err(e) => return e,
    };
    let (listener, _server) = LingerListener::header_timeout_only(listener);
    let router = Router::new().fallback(entry);
    match axum::serve(
        listener,
        router.into_make_service_with_connect_info::<Peer>(),
    )
    .await
    {
        Ok(()) => "http: Server closed".into(),
        Err(e) => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // server/maintenance_mode_test.go's cases and the decoded path.
    #[test]
    fn only_the_health_check_is_answered() {
        for (method, path, status) in [
            (Method::GET, "/api/health", 200),
            (Method::GET, "/api/he%61lth", 200),
            (Method::HEAD, "/api/health", 503),
            (Method::POST, "/api/health", 503),
            (Method::GET, "/api/health/", 503),
            (Method::GET, "/", 503),
        ] {
            let res = answer(&method, path);
            assert_eq!(res.status().as_u16(), status, "{method} {path}");
            let retry = res.headers().get("retry-after").map(|v| v.as_bytes());
            assert_eq!(retry, (status == 503).then_some(&b"30"[..]));
            assert_eq!(res.headers()["cache-control"], "no-store");
        }
    }
}
