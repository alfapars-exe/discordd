//! HiChat server, Rust port: scaffold.
//!
//! Today this only connects with the Go server's rules, takes the single-backend
//! ownership lock exactly as Go does, and answers `GET /api/health`. It does not
//! run migrations and serves no other route: point it only at a database that the
//! Go server has already migrated, and never at one a Go server is running on
//! except in a deliberate lock-handoff test.
//!
//! Environment: DATABASE_URL (required), PORT (default 8080),
//! HICHAT_BACKEND_OWNER_WAIT seconds (default 180, max 1800).

mod db;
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

fn owner_wait() -> Duration {
    std::env::var("HICHAT_BACKEND_OWNER_WAIT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s <= 1800)
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(180))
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

    let owner = owner::wait_for(&options, &pool, owner_wait(), |holder| match holder {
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
