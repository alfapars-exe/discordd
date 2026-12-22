//! PostgreSQL connection rules, mirrored from server/database/postgres.go.
//!
//! Go refuses anything but verified TLS with a client certificate, and names its
//! sessions `hichat` in UTC. The stale-owner reclaim in `owner.rs` matches on that
//! application name, so a Rust instance must use exactly the same one.

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use std::str::FromStr;
use std::time::Duration;

pub const APPLICATION_NAME: &str = "hichat";

#[derive(Debug)]
pub struct ConfigError(pub &'static str);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Parses the DSN with the same requirements as Go: sslmode=verify-full plus
/// sslrootcert, sslcert and sslkey. Errors never echo the DSN (it holds credentials).
pub fn connect_options(dsn: &str) -> Result<PgConnectOptions, ConfigError> {
    let query = dsn.split_once('?').map(|(_, q)| q).unwrap_or("");
    let param = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name && !value.is_empty()).then_some(value)
        })
    };
    if param("sslmode") != Some("verify-full")
        || param("sslrootcert").is_none()
        || param("sslcert").is_none()
        || param("sslkey").is_none()
    {
        return Err(ConfigError(
            "PostgreSQL requires sslmode=verify-full, sslrootcert, sslcert and sslkey",
        ));
    }
    let options = PgConnectOptions::from_str(dsn)
        .map_err(|_| ConfigError("invalid PostgreSQL connection configuration"))?;
    Ok(options
        .ssl_mode(PgSslMode::VerifyFull)
        .application_name(APPLICATION_NAME)
        .options([("timezone", "UTC")]))
}

/// postgresPoolLimits: POSTGRES_MAX_OPEN_CONNS (default 8) and
/// POSTGRES_MAX_IDLE_CONNS (default = open), each 0..256, open >= 2, idle <= open.
pub fn pool_limits(env: impl Fn(&str) -> Option<String>) -> Result<(u32, u32), String> {
    let mut open: i64 = 8;
    let mut idle: i64 = -1;
    for (name, dest) in [
        ("POSTGRES_MAX_OPEN_CONNS", &mut open),
        ("POSTGRES_MAX_IDLE_CONNS", &mut idle),
    ] {
        if let Some(raw) = env(name).filter(|r| !r.is_empty()) {
            match raw.parse::<i64>() {
                Ok(n) if (0..=256).contains(&n) => *dest = n,
                _ => return Err(format!("invalid {name}; expected integer 0..256")),
            }
        }
    }
    if idle < 0 {
        idle = open;
    }
    if open < 2 || idle > open {
        return Err("PostgreSQL pool requires max-open >= 2 (one dedicated backend owner) and max-idle <= max-open".into());
    }
    Ok((open as u32, idle as u32))
}

/// postgresConnMaxIdleTime: POSTGRES_CONN_MAX_IDLE_SECONDS, 1..1800, default 300.
pub fn max_idle_time(env: impl Fn(&str) -> Option<String>) -> Result<Duration, String> {
    match env("POSTGRES_CONN_MAX_IDLE_SECONDS").filter(|r| !r.is_empty()) {
        None => Ok(Duration::from_secs(300)),
        Some(raw) => match raw.parse::<u64>() {
            Ok(n) if (1..=1800).contains(&n) => Ok(Duration::from_secs(n)),
            _ => Err("invalid POSTGRES_CONN_MAX_IDLE_SECONDS; expected integer 1..1800".into()),
        },
    }
}

pub async fn pool(
    options: PgConnectOptions,
    max_open: u32,
    idle_timeout: Duration,
) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max_open)
        .max_lifetime(Duration::from_secs(30 * 60))
        .idle_timeout(idle_timeout)
        .acquire_timeout(Duration::from_secs(10))
        // pgx stdlib's Conn.ResetSession (Go's database/sql driver) pings a
        // pooled connection only when it sat idle for more than a second.
        // sqlx's default pings on every checkout: one extra round trip per
        // acquire, which doubled the hot paths' database round trips.
        .test_before_acquire(false)
        .before_acquire(|conn, meta| {
            Box::pin(async move {
                if needs_ping(meta.idle_for) {
                    sqlx::Connection::ping(conn).await?;
                }
                Ok(true)
            })
        })
        .connect_with(options)
        .await
}

/// A connection checked out of the pool.
pub type Conn = sqlx::pool::PoolConnection<sqlx::Postgres>;

/// The connection the request already holds, or a checkout. sqlx pings a
/// connection every time it goes back to the pool, so each checkout costs a
/// round trip Go does not pay. The gates therefore read on one connection
/// and hand it to the handlers whose route asks for it
/// (`routes::Route::gate_conn`); such a handler passes it here in place of
/// a second checkout. A request authenticated by a bot token arrives
/// without one.
pub async fn held_or_acquire(pool: &PgPool, held: Option<Conn>) -> Result<Conn, sqlx::Error> {
    match held {
        Some(conn) => Ok(conn),
        None => pool.acquire().await,
    }
}

/// pgx's default ShouldPing: idle for more than one second.
fn needs_ping(idle: Duration) -> bool {
    idle > Duration::from_secs(1)
}

/// Go refuses anything but PostgreSQL 18.
pub async fn check_version(pool: &PgPool) -> Result<(), String> {
    let raw: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(pool)
        .await
        .map_err(|_| "expected PostgreSQL 18, got server_version_num 0".to_string())?;
    let version: i64 = raw.trim().parse().unwrap_or(0);
    if !(180000..190000).contains(&version) {
        return Err(format!(
            "expected PostgreSQL 18, got server_version_num {version}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_dsn_without_verified_tls() {
        for dsn in [
            "postgres://u:p@127.0.0.1/db",
            "postgres://u:p@127.0.0.1/db?sslmode=require&sslrootcert=a&sslcert=b&sslkey=c",
            "postgres://u:p@127.0.0.1/db?sslmode=verify-full&sslrootcert=a&sslcert=b",
            "postgres://u:p@127.0.0.1/db?sslmode=verify-full&sslrootcert=&sslcert=b&sslkey=c",
        ] {
            let err = connect_options(dsn).unwrap_err();
            assert!(!err.0.contains("u:p"), "error must not leak credentials");
        }
    }

    #[test]
    fn pings_only_after_a_second_idle() {
        assert!(!needs_ping(Duration::ZERO));
        assert!(!needs_ping(Duration::from_millis(1000)));
        assert!(needs_ping(Duration::from_millis(1001)));
    }

    #[test]
    fn pool_limits_follow_go() {
        let none = |_: &str| None;
        assert_eq!(pool_limits(none), Ok((8, 8)));
        assert!(
            pool_limits(|k: &str| (k == "POSTGRES_MAX_OPEN_CONNS").then(|| "1".to_string()))
                .unwrap_err()
                .contains(">= 2")
        );
        assert!(
            pool_limits(|k: &str| (k == "POSTGRES_MAX_IDLE_CONNS").then(|| "9".to_string()))
                .is_err()
        );
        assert!(pool_limits(|_: &str| Some("x".to_string())).is_err());
        assert_eq!(max_idle_time(none), Ok(Duration::from_secs(300)));
        assert!(max_idle_time(|_: &str| Some("1801".to_string())).is_err());
    }

    #[test]
    fn accepts_verified_tls_and_sets_session_identity() {
        let options = connect_options(
            "postgres://u:p@127.0.0.1:5432/db?sslmode=verify-full&sslrootcert=a&sslcert=b&sslkey=c",
        )
        .unwrap();
        assert_eq!(options.get_application_name(), Some(APPLICATION_NAME));
        assert_eq!(options.get_options(), Some("-c timezone=UTC"));
    }
}
