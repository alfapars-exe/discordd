//! PostgreSQL connection rules, mirrored from server/database/postgres.go.
//!
//! Go refuses anything but verified TLS with a client certificate, and names its
//! sessions `hichat` in UTC. The stale-owner reclaim in `owner.rs` matches on that
//! application name, so a Rust instance must use exactly the same one. The DSN and
//! the TLS material are read in `pgconfig.rs`.

use crate::pgconfig::Target;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions};
use sqlx::{Connection, PgPool};
use std::time::Duration;

pub const APPLICATION_NAME: &str = "hichat";

/// openPostgres's cfg.ConnectTimeout, for each attempt of every connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A connection outside the pool, within the connect timeout.
pub async fn connect(options: &PgConnectOptions) -> Result<PgConnection, sqlx::Error> {
    match tokio::time::timeout(CONNECT_TIMEOUT, PgConnection::connect_with(options)).await {
        Ok(result) => result,
        Err(_) => Err(sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "connect timeout",
        ))),
    }
}

/// pingPostgresWithRetry: three attempts, the last two only after a failure
/// that can pass by itself. The error is openPostgres's. (The pool would not
/// say why it failed: it retries a refused connection until its own timeout.)
/// What it returns is what every later connection uses.
pub async fn ping_with_retry(target: Target) -> Result<PgConnectOptions, String> {
    let Target {
        mut options,
        without_certificate,
        no_statements,
        unwanted,
    } = target;
    let mut attempt = 1;
    loop {
        let mut result = ping(&options, unwanted).await;
        // The server may have refused a client certificate that Go would not
        // have sent. Asked without one it says itself whether it needs one;
        // it is verified as before.
        if result == Err(HUNG_UP)
            && let Some(other) = &without_certificate
        {
            result = ping(other, unwanted).await;
            if result.is_ok() {
                options = other.clone();
            }
        }
        let category = match result {
            Ok(()) if no_statements => {
                return Err("expected PostgreSQL 18, got server_version_num 0".into());
            }
            Ok(()) => return Ok(options),
            Err(HUNG_UP) => "network_connection",
            Err(category) => category,
        };
        if attempt == 3
            || !matches!(
                category,
                "network_timeout" | "network_connection" | "server_unavailable"
            )
        {
            return Err(format!(
                "PostgreSQL connection failed ({category}); check TLS, credentials and reachability"
            ));
        }
        eprintln!(
            "WARN PostgreSQL startup connection retry attempt={} category={category}",
            attempt + 1
        );
        tokio::time::sleep(Duration::from_millis(500) * attempt).await;
        attempt += 1;
    }
}

/// A "network_connection" where the server was there and ended it: a TLS
/// alert, or the reset that can overtake it. Not a refused connection.
const HUNG_UP: &str = "hung_up";

async fn ping(
    options: &PgConnectOptions,
    unwanted: Option<(&'static str, &'static str)>,
) -> Result<(), &'static str> {
    // Looked up on its own first: the resolver's error is an io::Error like
    // any other once it comes out of sqlx.
    if tokio::net::lookup_host((options.get_host(), options.get_port()))
        .await
        .is_err()
    {
        return Err("dns_lookup");
    }
    let mut conn = connect(options).await.map_err(|e| failure_code(&e))?;
    // pgconn's ValidateConnect. Its refusal is an error of no category.
    let mut wanted = Ok(());
    if let Some((question, bad)) = unwanted {
        let answer: String = sqlx::query_scalar(question)
            .fetch_one(&mut conn)
            .await
            .map_err(|e| failure_code(&e))?;
        if answer == bad {
            wanted = Err("connection_unknown");
        }
    }
    let _ = conn.close().await;
    wanted
}

/// postgresConnectFailureCode: a fixed category, never the driver's text.
fn failure_code(err: &sqlx::Error) -> &'static str {
    use std::io::ErrorKind;
    match err {
        sqlx::Error::Database(e) => match e.code().as_deref() {
            Some("28P01" | "28000") => "authentication",
            Some("3D000") => "database_missing",
            Some("53300" | "57P03") => "server_unavailable",
            _ => "server_rejected",
        },
        sqlx::Error::Io(e) => match e.get_ref().and_then(|e| e.downcast_ref()) {
            Some(rustls::Error::InvalidCertificate(_)) => "tls_certificate",
            // crypto/tls wraps the server's alert in a net.OpError.
            Some(rustls::Error::AlertReceived(_)) => HUNG_UP,
            Some(_) => "connection_unknown",
            None => match e.kind() {
                ErrorKind::TimedOut => "network_timeout",
                ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe => HUNG_UP,
                // Anything else the system reports is a net.OpError in Go.
                _ if e.raw_os_error().is_some() => "network_connection",
                _ => "connection_unknown",
            },
        },
        _ => "connection_unknown",
    }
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

/// The pool. Its first connection is opened by its first query.
pub fn pool(options: PgConnectOptions, max_open: u32, idle_timeout: Duration) -> PgPool {
    PgPoolOptions::new()
        .max_connections(max_open)
        .max_lifetime(Duration::from_secs(30 * 60))
        .idle_timeout(idle_timeout)
        .acquire_timeout(CONNECT_TIMEOUT)
        // pgx stdlib's Conn.ResetSession (Go's database/sql driver) pings a
        // pooled connection only when it sat idle for more than a second.
        // sqlx's default pings on every checkout: one extra round trip per
        // acquire, which doubled the hot paths' database round trips.
        .test_before_acquire(false)
        .before_acquire(|conn, meta| {
            Box::pin(async move {
                if needs_ping(meta.idle_for) {
                    conn.ping().await?;
                }
                Ok(true)
            })
        })
        .connect_lazy_with(options)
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
    fn failures_have_go_s_categories() {
        use std::io::{Error, ErrorKind};
        let io = |e: Error| failure_code(&sqlx::Error::Io(e));
        let tls = |e: rustls::Error| io(Error::new(ErrorKind::InvalidData, e));
        assert_eq!(
            tls(rustls::CertificateError::UnknownIssuer.into()),
            "tls_certificate"
        );
        assert_eq!(
            tls(rustls::Error::AlertReceived(
                rustls::AlertDescription::UnknownCA
            )),
            HUNG_UP
        );
        assert_eq!(tls(rustls::Error::DecryptError), "connection_unknown");
        assert_eq!(io(ErrorKind::TimedOut.into()), "network_timeout");
        assert_eq!(io(ErrorKind::ConnectionReset.into()), HUNG_UP);
        assert_eq!(io(Error::from_raw_os_error(1)), "network_connection");
        assert_eq!(io(ErrorKind::UnexpectedEof.into()), "connection_unknown");
        assert_eq!(
            failure_code(&sqlx::Error::Tls("server does not support TLS".into())),
            "connection_unknown"
        );
    }
}
