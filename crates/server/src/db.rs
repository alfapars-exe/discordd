//! PostgreSQL connection rules, mirrored from server/database/postgres.go.
//!
//! Go refuses anything but verified TLS with a client certificate, and names its
//! sessions `hichat` in UTC. The stale-owner reclaim in `owner.rs` matches on that
//! application name, so a Rust instance must use exactly the same one.

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions, PgSslMode};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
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

/// The pool database/sql keeps (postgres.go:84-87): at most `max_open`
/// connections, each closed 30 minutes after it opened or after
/// `idle_timeout` unused, at most `max_idle` of them kept idle.
fn pool_options(
    max_open: u32,
    max_idle: u32,
    idle_timeout: Duration,
    this: Arc<OnceLock<PgPool>>,
) -> PgPoolOptions {
    let cap = Arc::new(IdleCap::new(max_idle as usize, idle_timeout));
    let taken = cap.clone();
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
        .before_acquire(move |conn, meta| {
            // Only idle connections pass here: one leaves the idle list.
            taken.acquired();
            Box::pin(async move {
                if needs_ping(meta.idle_for) {
                    sqlx::Connection::ping(conn).await?;
                }
                Ok(true)
            })
        })
        // SetMaxIdleConns: putConnDBLocked closes a returned connection when
        // the idle list is already full (sql.go). sqlx keeps every returned
        // connection; this closes the one coming back when as many are
        // already idle or on their way there.
        .after_release(move |_conn, _meta| {
            let idle = this.get().map_or(0, |pool| pool.num_idle());
            let keep = cap.released(idle, std::time::Instant::now());
            Box::pin(async move { Ok(keep) })
        })
}

/// The idle list's length as database/sql sees it. sqlx pings a released
/// connection after `after_release` and only then queues it, so six
/// connections released together all see the idle count from before any
/// of them arrived (and all stayed: pool-conn.mjs `idle` measured 8
/// sessions right after the burst where Go has 3). This counts the
/// connections let through, in release order (sqlx hands out the oldest
/// first), drops one per checkout of an idle connection, and forgets ones
/// the pool no longer holds once they are older than the idle time (the
/// reaper closed them).
struct IdleCap {
    max_idle: usize,
    idle_timeout: Duration,
    kept: std::sync::Mutex<std::collections::VecDeque<std::time::Instant>>,
}

impl IdleCap {
    fn new(max_idle: usize, idle_timeout: Duration) -> Self {
        IdleCap {
            max_idle,
            idle_timeout,
            kept: Default::default(),
        }
    }

    /// A connection comes back while `idle` are queued: keep it or not.
    fn released(&self, idle: usize, now: std::time::Instant) -> bool {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        while kept.len() > idle
            && kept
                .front()
                .is_some_and(|t| now.saturating_duration_since(*t) >= self.idle_timeout)
        {
            kept.pop_front();
        }
        if kept.len().max(idle) >= self.max_idle {
            return false;
        }
        kept.push_back(now);
        true
    }

    /// An idle connection was handed out.
    fn acquired(&self) {
        self.kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
    }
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

/// postgresConnectFailureCode (postgres_connect_error.go:56-89): a fixed
/// category for a connection failure, never the driver's text.
pub fn failure_category(err: &sqlx::Error) -> &'static str {
    match err {
        sqlx::Error::Database(d) => match d.code().as_deref() {
            Some("28P01" | "28000") => "authentication",
            Some("3D000") => "database_missing",
            Some("53300" | "57P03") => "server_unavailable",
            _ => "server_rejected",
        },
        sqlx::Error::Tls(_) => "tls_certificate",
        // context.DeadlineExceeded / a net.Error that timed out.
        sqlx::Error::PoolTimedOut => "network_timeout",
        sqlx::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => "network_timeout",
        // A failed name lookup (*net.DNSError).
        sqlx::Error::Io(e) if is_lookup_failure(e) => "dns_lookup",
        // Any other dial or read failure is a *net.OpError.
        sqlx::Error::Io(_) => "network_connection",
        _ => "connection_unknown",
    }
}

/// getaddrinfo's failure as std reports it: an `Uncategorized` error whose
/// text names the lookup.
fn is_lookup_failure(e: &std::io::Error) -> bool {
    let text = e.to_string();
    text.contains("lookup") || text.contains("No such host") || text.contains("nodename")
}

/// pingPostgresWithRetry (postgres_connect_error.go:32-52): three
/// attempts; only the network and server-unavailable categories are
/// retried, after a warning, 500 ms then 1 s apart. `ping` opens the first
/// connection, as PingContext does on Go's lazy pool.
pub async fn ping_with_retry<F, Fut>(mut ping: F) -> Result<(), sqlx::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), sqlx::Error>>,
{
    let mut attempt = 0u64;
    loop {
        let err = match ping().await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let category = failure_category(&err);
        if attempt == 2
            || !matches!(
                category,
                "network_timeout" | "network_connection" | "server_unavailable"
            )
        {
            return Err(err);
        }
        crate::logx::Rec::bare(
            crate::logx::Sev::Warn,
            "PostgreSQL startup connection retry",
        )
        .raw("attempt", attempt + 2)
        .str("category", category)
        .log();
        tokio::time::sleep(Duration::from_millis((attempt + 1) * 500)).await;
        attempt += 1;
    }
}

/// openPostgres (postgres.go:62-97) from the pool settings on: the pool,
/// the startup ping with its retries, and the version check. The error is
/// the one database.New returns.
pub async fn open(
    options: PgConnectOptions,
    max_open: u32,
    max_idle: u32,
    idle_timeout: Duration,
) -> Result<PgPool, String> {
    let this = Arc::new(OnceLock::new());
    let pool = pool_options(max_open, max_idle, idle_timeout, this.clone())
        .connect_lazy_with(options.clone());
    // The release hook reads the pool's idle count (a reference cycle: the
    // pool lives as long as the process).
    let _ = this.set(pool.clone());
    // PingContext opens the pool's first connection. sqlx's acquire keeps
    // retrying a refused connect until its timeout, which would turn every
    // dial error into a timeout; the dial is made here instead, bounded by
    // pgx's ConnectTimeout (10 s), and the connection is closed after.
    let ping = || {
        let options = options.clone();
        async move {
            let connect = <PgConnection as sqlx::Connection>::connect_with(&options);
            let mut conn = tokio::time::timeout(Duration::from_secs(10), connect)
                .await
                .map_err(|_| sqlx::Error::PoolTimedOut)??;
            sqlx::Connection::ping(&mut conn).await?;
            let _ = sqlx::Connection::close(conn).await;
            Ok(())
        }
    };
    if let Err(e) = ping_with_retry(ping).await {
        pool.close().await;
        return Err(format!(
            "PostgreSQL connection failed ({}); check TLS, credentials and reachability",
            failure_category(&e)
        ));
    }
    if let Err(e) = check_version(&pool).await {
        pool.close().await;
        return Err(e);
    }
    Ok(pool)
}

/// The sentinel values of integrity.go:26-29.
const PROBE_USER_ID: &str = "__fk_probe_nonexistent_user__";
const PROBE_SESSION_ID: &str = "__fk_probe_session__";
const PROBE_SESSION_FILLER: &str = "__fk_probe_placeholder_value__";
const PROBE_EXPIRES_AT: &str = "1970-01-01 00:00:00";

/// ProbeForeignKeys (integrity.go:61-100): does the database refuse a
/// session row whose user does not exist? Always rolled back.
pub async fn probe_foreign_keys(pool: &PgPool) -> Result<bool, String> {
    use crate::logx::db_err_text;
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("foreign key probe: begin transaction: {}", db_err_text(&e)))?;
    let collisions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
        .bind(PROBE_USER_ID)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            format!(
                "foreign key probe: cannot read users table: {}",
                db_err_text(&e)
            )
        })?;
    if collisions > 0 {
        return Err(format!(
            "foreign key probe: sentinel user {} unexpectedly exists; probe is not conclusive",
            crate::social::go_quote(PROBE_USER_ID)
        ));
    }
    let inserted = sqlx::query(
        // pgx sends the Go string as text for the timestamptz column; sqlx
        // binds text, so the cast says what pgx's prepare inferred.
        "INSERT INTO sessions (id, user_id, refresh_token, expires_at) VALUES ($1, $2, $3, $4::timestamptz)",
    )
    .bind(PROBE_SESSION_ID)
    .bind(PROBE_USER_ID)
    .bind(PROBE_SESSION_FILLER)
    .bind(PROBE_EXPIRES_AT)
    .execute(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    match inserted {
        Ok(_) => Ok(false),
        Err(e) => {
            let text = db_err_text(&e);
            if text.to_lowercase().contains("foreign key") {
                Ok(true)
            } else {
                Err(format!(
                    "foreign key probe: inconclusive, probe insert failed for an unrelated reason: {text}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // SetMaxIdleConns(2) with six connections coming back at once: two are
    // kept, as putConnDBLocked keeps two, although the pool's idle count
    // still reads 0 for all six. A checkout frees a place; a kept one the
    // reaper closed stops counting once it is older than the idle time.
    #[test]
    fn the_idle_cap_counts_connections_on_their_way_back() {
        let t0 = std::time::Instant::now();
        let cap = IdleCap::new(2, Duration::from_secs(3));
        let kept: Vec<bool> = (0..6).map(|_| cap.released(0, t0)).collect();
        assert_eq!(kept, [true, true, false, false, false, false]);
        cap.acquired();
        assert!(cap.released(1, t0));
        assert!(!cap.released(2, t0));
        // Later both were reaped: the pool holds none.
        let later = t0 + Duration::from_secs(7);
        assert!(cap.released(0, later));
        assert!(cap.released(1, later));
        assert!(!cap.released(1, later));
        // SetMaxIdleConns(0) keeps nothing.
        let none = IdleCap::new(0, Duration::from_secs(3));
        assert!(!none.released(0, t0));
    }

    // postgresConnectFailureCode for what a dial returns, and
    // pingPostgresWithRetry's attempts: a refused dial is retried twice, an
    // authentication failure never.
    #[tokio::test]
    async fn ping_retries_only_transient_failures() {
        use std::io::{Error, ErrorKind};
        let refused = || sqlx::Error::Io(Error::from(ErrorKind::ConnectionRefused));
        assert_eq!(failure_category(&refused()), "network_connection");
        assert_eq!(
            failure_category(&sqlx::Error::Io(Error::from(ErrorKind::TimedOut))),
            "network_timeout"
        );
        assert_eq!(
            failure_category(&sqlx::Error::PoolTimedOut),
            "network_timeout"
        );
        assert_eq!(
            failure_category(&sqlx::Error::Protocol("x".into())),
            "connection_unknown"
        );
        let calls = std::sync::atomic::AtomicU32::new(0);
        let started = std::time::Instant::now();
        let r = ping_with_retry(|| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err(refused()) }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert!(started.elapsed() >= Duration::from_millis(1500));
        calls.store(0, std::sync::atomic::Ordering::SeqCst);
        let r = ping_with_retry(|| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err(sqlx::Error::Protocol("x".into())) }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // A real dial to a closed loopback port is a refused connection.
    #[tokio::test]
    async fn a_dead_port_reads_as_network_connection() {
        let options = PgConnectOptions::new().host("127.0.0.1").port(1);
        let err = <PgConnection as sqlx::Connection>::connect_with(&options)
            .await
            .unwrap_err();
        assert_eq!(failure_category(&err), "network_connection", "{err:?}");
    }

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
