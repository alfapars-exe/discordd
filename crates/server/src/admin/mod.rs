//! The platform-admin and operational domain: the admin gate's handlers
//! (handlers/admin.go), badges, feedback, reports, the spam inbox, the client
//! log and diagnostics uploads, the public stats, the server audit list, bot
//! token authentication, and the background jobs behind them (the app log
//! writer and purge, the runtime telemetry rollup, the backup service).

pub mod applog;
pub mod audit_list;
pub mod badges;
pub mod bots;
pub mod clientlog;
pub mod livekit;
pub mod logs;
pub mod reports;
pub mod stats;
pub mod users;

use crate::goresp::{self, GoError, Sentinel};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::PgPool;

pub struct Admin {
    pub pool: PgPool,
    pub app_log: applog::AppLog,
    pub client_log_buckets: clientlog::Buckets,
}

impl Admin {
    pub fn new(pool: PgPool, app_log: applog::AppLog) -> Admin {
        Admin {
            pool,
            app_log,
            client_log_buckets: clientlog::Buckets::new(),
        }
    }
}

/// A plain Go error (no sentinel in its chain): pkg.Error answers 500.
pub(crate) fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    GoError::chain(Sentinel::Internal, format!("{context}: {e}"))
}

/// `n, _ := strconv.Atoi(s)`: 0 on a syntax error, the clamped bound on a
/// range error.
pub(crate) fn atoi_lossy(s: &str) -> i64 {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    s.parse::<i64>().unwrap_or(if s.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    })
}

pub(crate) fn unauthorized_in_context() -> Response<Body> {
    goresp::error_message(StatusCode::UNAUTHORIZED, "user not found in context")
}
