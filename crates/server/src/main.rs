//! HiChat server, Rust port.
//!
//! Connects with the Go server's rules, takes the single-backend ownership lock
//! exactly as Go does, and serves the Go route table through a ServeMux-exact
//! pipeline (see web.rs). Handlers not ported yet answer 501 behind the real
//! gates; PARITY.md tracks what is ported. It applies the same PostgreSQL
//! migrations with the same ledger as Go (migrate.rs), so either server can start
//! on a database the other prepared.
//!
//! Environment (same names as server/config): DATABASE_URL, SERVER_HOST
//! (default 0.0.0.0), SERVER_PORT (default 9090), JWT_SECRET (>= 32 chars),
//! LIVEKIT_URL / LIVEKIT_API_KEY / LIVEKIT_API_SECRET, CORS settings, and
//! HICHAT_BACKEND_OWNER_WAIT as a Go duration (default 3m, max 30m).

mod bcrypt;
mod blowfish_tables;
mod db;
mod duration;
mod gocrypto;
mod goresp;
mod handlers;
mod jwt;
mod migrate;
mod mux;
mod owner;
mod routes;
mod routes_table;
mod state;
mod web;

use axum::Router;
use std::sync::Arc;
use std::time::Duration;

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

/// getEnv: an empty value counts as set, as in Go's os.LookupEnv.
fn env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

#[tokio::main]
async fn main() {
    let dsn = env("DATABASE_URL").unwrap_or_else(|| fatal("DATABASE_URL is required"));
    let jwt_secret = env("JWT_SECRET").filter(|s| !s.is_empty()).unwrap_or_else(|| fatal("JWT_SECRET environment variable is required"));
    if jwt_secret.len() < 32 {
        fatal(&format!("JWT_SECRET must be at least 32 characters (got {})", jwt_secret.len()));
    }
    let host = env("SERVER_HOST").unwrap_or_else(|| "0.0.0.0".into());
    let port: u16 = env("SERVER_PORT").unwrap_or_else(|| "9090".into()).parse().unwrap_or_else(|_| fatal("invalid SERVER_PORT"));
    let livekit_url = env("LIVEKIT_URL").unwrap_or_else(|| "ws://localhost:7880".into());
    let livekit_configured = env("LIVEKIT_API_KEY").is_some_and(|v| !v.is_empty()) && env("LIVEKIT_API_SECRET").is_some_and(|v| !v.is_empty());

    let options = db::connect_options(&dsn).unwrap_or_else(|e| fatal(&e.to_string()));
    let (max_open, _max_idle) = db::pool_limits(env).unwrap_or_else(|e| fatal(&e));
    let idle_timeout = db::max_idle_time(env).unwrap_or_else(|e| fatal(&e));
    let pool = db::pool(options.clone(), max_open, idle_timeout)
        .await
        .unwrap_or_else(|_| fatal("PostgreSQL connection failed; check TLS, credentials and reachability"));
    db::check_version(&pool).await.unwrap_or_else(|e| fatal(&e));
    // database.New migrates before the ownership lock; the migration takes its
    // own transaction lock, so two starting servers never run it twice.
    match migrate::migrate_postgres(&pool).await {
        Ok(ran) => eprintln!("INFO using PostgreSQL 18 backend; native migrations applied ({ran} new)"),
        Err(e) => fatal(&e.to_string()),
    }

    let owner = owner::wait_for(&options, &pool, owner_wait(env("HICHAT_BACKEND_OWNER_WAIT").as_deref()), |holder| match holder {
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

    let state = state::State::new(pool, livekit_configured);
    let cors = web::Cors::from_env(env);
    let app = Arc::new(web::App::new(handlers::registry(), cors, &livekit_url, jwt_secret.into_bytes(), state));
    let poller = app.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state::READINESS_INTERVAL);
        loop {
            ticker.tick().await;
            poller.state.poll_readiness().await;
        }
    });

    let router = Router::new().fallback(web::entry).with_state(app);
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .unwrap_or_else(|_| fatal("could not bind SERVER_HOST:SERVER_PORT"));
    eprintln!("INFO listening on http://{host}:{port}");
    axum::serve(listener, router)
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
