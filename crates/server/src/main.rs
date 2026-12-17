//! HiChat server, Rust port: scaffold.
//!
//! Today this only connects with the Go server's rules, takes the single-backend
//! ownership lock exactly as Go does, and answers `GET /api/health`. It does not
//! run migrations and serves no other route: point it only at a database that the
//! Go server has already migrated, and never at one a Go server is running on
//! except in a deliberate lock-handoff test.
//!
//! Environment: DATABASE_URL (required), PORT (default 8080),
//! HICHAT_BACKEND_OWNER_WAIT as a Go duration (default 3m, max 30m).

mod db;
mod duration;
mod owner;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::time::{Duration, Instant};

#[derive(Clone)]
struct AppState {
    pool: PgPool,
    started: Instant,
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let database = tokio::time::timeout(Duration::from_secs(2), sqlx::query("SELECT 1").execute(&state.pool))
        .await
        .is_ok_and(|r| r.is_ok());
    let status = if database { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let body = json!({
        "service": "hichat",
        "status": if database { "ok" } else { "degraded" },
        "uptime_seconds": state.started.elapsed().as_secs(),
        "checks": { "database": database },
    });
    (status, Json(body))
}

const DEFAULT_OWNER_WAIT: Duration = Duration::from_secs(180);
const MAX_OWNER_WAIT: Duration = Duration::from_secs(30 * 60);

/// HICHAT_BACKEND_OWNER_WAIT with Go's rules (backend_owner_wait.go): a Go duration
/// such as "3m" or "1m30s", 0..=30m; anything else warns and uses the default.
fn owner_wait(raw: Option<&str>) -> Duration {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return DEFAULT_OWNER_WAIT;
    };
    match duration::parse_go(raw) {
        Some(d) if d <= MAX_OWNER_WAIT => d,
        _ => {
            eprintln!("WARN invalid HICHAT_BACKEND_OWNER_WAIT; using default 3m0s");
            DEFAULT_OWNER_WAIT
        }
    }
}

fn fatal(message: &str) -> ! {
    eprintln!("FATAL {message}");
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    let dsn = std::env::var("DATABASE_URL").unwrap_or_else(|_| fatal("DATABASE_URL is required"));
    let options = db::connect_options(&dsn).unwrap_or_else(|e| fatal(&e.to_string()));
    let pool = db::pool(options.clone())
        .await
        .unwrap_or_else(|_| fatal("PostgreSQL connection failed; check TLS, credentials and reachability"));

    let owner = owner::wait_for(&options, &pool, owner_wait(std::env::var("HICHAT_BACKEND_OWNER_WAIT").ok().as_deref()), |holder| match holder {
        Some(h) => eprintln!(
            "WARN backend ownership busy; waiting (holder pid {}, app {:?}, state {:?})",
            h.pid, h.application_name, h.state
        ),
        None => eprintln!("WARN backend ownership busy; waiting for previous instance to release it"),
    })
    .await
    .unwrap_or_else(|e| fatal(&format!("another backend owns this database: {e}")));
    eprintln!("INFO backend ownership acquired");
    tokio::spawn(async move {
        owner::watch(owner).await;
        fatal("backend ownership lost; stopping service");
    });

    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let app = Router::new()
        .route("/api/health", get(health))
        .with_state(AppState { pool, started: Instant::now() });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap_or_else(|_| fatal("could not bind port"));
    eprintln!("INFO listening on http://127.0.0.1:{port}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap_or_else(|_| fatal("server error"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_wait_follows_go_rules() {
        assert_eq!(owner_wait(None), DEFAULT_OWNER_WAIT);
        assert_eq!(owner_wait(Some("  ")), DEFAULT_OWNER_WAIT);
        assert_eq!(owner_wait(Some("5m")), Duration::from_secs(300));
        assert_eq!(owner_wait(Some(" 1m30s ")), Duration::from_secs(90));
        assert_eq!(owner_wait(Some("0")), Duration::ZERO);
        assert_eq!(owner_wait(Some("30m")), MAX_OWNER_WAIT);
        for bad in ["31m", "-1s", "90", "5 m", "abc", "1h"] {
            assert_eq!(owner_wait(Some(bad)), DEFAULT_OWNER_WAIT, "{bad}");
        }
    }
}
