//! PostgreSQL connection rules, mirrored from server/database/postgres.go.
//!
//! Go refuses anything but verified TLS with a client certificate, and names its
//! sessions `hichat` in UTC. The stale-owner reclaim in `owner.rs` matches on that
//! application name, so a Rust instance must use exactly the same one. The DSN and
//! the TLS material are read in `pgconfig.rs`.

use crate::pgconfig::Target;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions};
use sqlx::{Connection, PgPool};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const APPLICATION_NAME: &str = "hichat";

/// openPostgres's cfg.ConnectTimeout, for each attempt of every connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A connection outside the pool, within the connect timeout.
pub async fn connect(options: &PgConnectOptions) -> Result<PgConnection, sqlx::Error> {
    let connected = async {
        let mut conn = PgConnection::connect_with(options).await?;
        crate::pgconn::validate(options, &mut conn).await?;
        Ok(conn)
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, connected).await {
        Ok(result) => result,
        Err(_) => Err(sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "connect timeout",
        ))),
    }
}

/// A database error with the text a Go repository puts before it. It is still
/// a `sqlx::Error`, so what a caller does with a failure is not its concern;
/// `logx::db_err_text` has the whole text. Not for an error whose SQLSTATE the
/// caller reads.
#[derive(Debug)]
pub struct Wrapped {
    pub context: std::borrow::Cow<'static, str>,
    pub source: sqlx::Error,
}

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = crate::logx::db_err_text(&self.source);
        write!(f, "{}: {source}", self.context)
    }
}

impl std::error::Error for Wrapped {}

/// `fmt.Errorf("<context>: %w", err)`, for map_err.
pub fn wrap(
    context: impl Into<std::borrow::Cow<'static, str>>,
) -> impl FnOnce(sqlx::Error) -> sqlx::Error {
    move |source| {
        sqlx::Error::AnyDriverError(Box::new(Wrapped {
            context: context.into(),
            source,
        }))
    }
}

/// `work` under Go's context.WithTimeout: the pool itself waits for a free
/// connection without a limit. `late` is the deadline's error.
pub async fn within<T, E>(
    limit: Duration,
    late: E,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    tokio::time::timeout(limit, work).await.unwrap_or(Err(late))
}

/// `within` for one step of work that shares a deadline with others. Once it
/// has passed, the next step ends too, as with a Go context.
pub async fn by<T, E>(
    deadline: tokio::time::Instant,
    late: E,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    tokio::time::timeout_at(deadline, work)
        .await
        .unwrap_or(Err(late))
}

/// services.BroadcastContext: what follows a commit has five seconds in all.
pub fn broadcast_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(5)
}

/// pingPostgresWithRetry (postgres_connect_error.go:32-52) before the pool
/// exists: the error is openPostgres's. What it returns is what every later
/// connection uses.
pub async fn ping_with_retry(target: Target) -> Result<PgConnectOptions, String> {
    let Target {
        options,
        no_statements,
    } = target;
    retry(|| attempt(&options)).await.map_err(ping_failed)?;
    if no_statements {
        return Err(version_failed(0));
    }
    Ok(options)
}

fn ping_failed(category: &str) -> String {
    format!("PostgreSQL connection failed ({category}); check TLS, credentials and reachability")
}

fn version_failed(version: i64) -> String {
    format!("expected PostgreSQL 18, got server_version_num {version}")
}

/// Three attempts; only the network and server-unavailable categories are
/// retried, after a warning, 500 ms then 1 s apart.
async fn retry<T, F, Fut>(mut attempt: F) -> Result<T, &'static str>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, &'static str>>,
{
    let mut n = 1u32;
    loop {
        let category = match attempt().await {
            Ok(value) => return Ok(value),
            Err(category) => category,
        };
        if n == 3
            || !matches!(
                category,
                "network_timeout" | "network_connection" | "server_unavailable"
            )
        {
            return Err(category);
        }
        crate::logx::Rec::bare(
            crate::logx::Sev::Warn,
            "PostgreSQL startup connection retry",
        )
        .raw("attempt", n + 1)
        .str("category", category)
        .log();
        tokio::time::sleep(Duration::from_millis(500) * n).await;
        n += 1;
    }
}

/// One attempt; the error is the failure's category.
async fn attempt(options: &PgConnectOptions) -> Result<(), &'static str> {
    look_up(options).await.map_err(|e| failure_code(&e))?;
    let conn = connect(options).await.map_err(|e| failure_code(&e))?;
    let _ = conn.close().await;
    Ok(())
}

/// A host name that did not resolve (*net.DNSError), inside an io::Error.
/// The system's own error cannot be told from any other once it comes out
/// of a connect: its text is in the system's language.
#[derive(Debug)]
struct LookupFailed(std::io::Error);

impl std::fmt::Display for LookupFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "lookup: {}", self.0)
    }
}

impl std::error::Error for LookupFailed {}

/// Resolves the database host by itself, as pgconn does before it dials.
async fn look_up(options: &PgConnectOptions) -> Result<(), sqlx::Error> {
    match tokio::net::lookup_host((options.get_host(), options.get_port())).await {
        Ok(_) => Ok(()),
        Err(e) => Err(sqlx::Error::Io(std::io::Error::other(LookupFailed(e)))),
    }
}

/// postgresConnectFailureCode (postgres_connect_error.go:56-89): a fixed
/// category for a connection failure, never the driver's text.
pub(crate) fn failure_code(err: &sqlx::Error) -> &'static str {
    use std::io::ErrorKind;
    match err {
        sqlx::Error::Database(e) => match e.code().as_deref() {
            Some("28P01" | "28000") => "authentication",
            Some("3D000") => "database_missing",
            Some("53300" | "57P03") => "server_unavailable",
            _ => "server_rejected",
        },
        // context.DeadlineExceeded / a net.Error that timed out.
        sqlx::Error::PoolTimedOut => "network_timeout",
        sqlx::Error::Io(e) => {
            // The handshake's own errors arrive inside an io::Error.
            if let Some(tls) = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
                return match tls {
                    // tls.CertificateVerificationError: an unknown authority,
                    // a host name the certificate does not cover, a date.
                    rustls::Error::InvalidCertificate(_) => "tls_certificate",
                    // crypto/tls wraps the server's alert in a net.OpError
                    // ("remote error", crypto/tls/conn.go).
                    rustls::Error::AlertReceived(_) => "network_connection",
                    // Every other handshake failure is a plain error.
                    _ => "connection_unknown",
                };
            }
            if e.get_ref().is_some_and(|e| e.is::<LookupFailed>()) {
                return "dns_lookup";
            }
            match e.kind() {
                ErrorKind::TimedOut => "network_timeout",
                ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe => "network_connection",
                // io.EOF is not a *net.OpError.
                ErrorKind::UnexpectedEof => "connection_unknown",
                // Any other dial or read failure is one.
                _ => "network_connection",
            }
        }
        // Error::Tls is "server does not support TLS" (pgconn: "server
        // refused TLS connection") or unusable client material.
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

/// The pool database/sql keeps (postgres.go:84-87): at most `max_open`
/// connections, each closed 30 minutes after it opened or after
/// `idle_timeout` unused, at most `max_idle` of them kept idle.
fn new_pool(
    options: PgConnectOptions,
    max_open: u32,
    max_idle: u32,
    idle_timeout: Duration,
) -> PgPool {
    capped_pool(
        crate::pgconn::validated(pool_options(max_open, idle_timeout), &options),
        options,
        max_open,
        max_idle,
    )
}

fn pool_options(max_open: u32, idle_timeout: Duration) -> PgPoolOptions {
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
}

/// SetMaxIdleConns. putConnDBLocked (database/sql/sql.go:1547-1576) hands a
/// returned connection to a waiting request first; only when nobody waits
/// is it kept, or closed when `max_idle` are idle already. sqlx keeps every
/// returned connection and tells its hooks nothing about waiting requests,
/// so every connection goes back and [`close_excess`] then closes the ones
/// too many: a released permit goes to the longest waiting request, so
/// `try_acquire` finds nothing to close while anyone waits.
///
/// With `max_idle` equal to `max_open` (the default) there is never one too
/// many, and none of this is installed.
fn capped_pool(
    pool_options: PgPoolOptions,
    options: PgConnectOptions,
    max_open: u32,
    max_idle: u32,
) -> PgPool {
    if max_idle >= max_open {
        return pool_options.connect_lazy_with(options);
    }
    let returned = Arc::new(tokio::sync::Notify::new());
    let this = Arc::new(OnceLock::<PgPool>::new());
    let (signal, pool_of_hook) = (returned.clone(), this.clone());
    let pool = pool_options
        .after_release(move |_conn, _meta| {
            // SetMaxIdleConns(0) while a connection could still be opened:
            // nobody waits, so this one closes now, as in Go, and not only
            // after the next request took it.
            let room = pool_of_hook.get().is_some_and(|p| p.size() < max_open);
            let keep = max_idle > 0 || !room;
            if keep {
                signal.notify_one();
            }
            Box::pin(async move { Ok(keep) })
        })
        .connect_lazy_with(options);
    // The hook's own handle: the pool lives as long as the process.
    let _ = this.set(pool.clone());
    tokio::spawn(close_excess(
        pool.clone(),
        max_open as usize,
        max_idle as usize,
        returned,
    ));
    pool
}

/// Closes idle connections beyond `max_idle` whenever connections came
/// back. The count is the pool's own, so a connection the reaper or a
/// failed ping closed is never counted. sqlx pings a returned connection
/// and queues it only then, which no hook reports: after each return the
/// count is looked at again for about two seconds, at growing intervals.
async fn close_excess(
    pool: PgPool,
    max_open: usize,
    max_idle: usize,
    returned: Arc<tokio::sync::Notify>,
) {
    const FIRST: Duration = Duration::from_millis(1);
    let watch = async {
        loop {
            returned.notified().await;
            let mut wait = FIRST;
            while wait <= Duration::from_secs(1) {
                // A return ends the wait: the next look is soon after it.
                match tokio::time::timeout(wait, returned.notified()).await {
                    Ok(()) => {
                        tokio::time::sleep(FIRST).await;
                        wait = FIRST;
                    }
                    Err(_) => wait *= 2,
                }
                // sqlx counts a connection only after it can be taken again:
                // for that instant the count may be below zero (wrapped).
                while (max_idle + 1..=max_open).contains(&pool.num_idle()) {
                    let Some(conn) = pool.try_acquire() else {
                        break;
                    };
                    tokio::spawn(conn.close());
                }
            }
        }
    };
    let _: Result<(), _> = pool.close_event().do_until(watch).await;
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
        .map_err(|_| version_failed(0))?;
    let version: i64 = raw.trim().parse().unwrap_or(0);
    if !(180000..190000).contains(&version) {
        return Err(version_failed(version));
    }
    Ok(())
}

/// openPostgres (postgres.go:62-97) from the pool settings on: the startup
/// ping with its retries, the pool, and the version check. The error is
/// the one database.New returns. With the pool come the options the ping
/// settled on, for the connections outside it. `deadline` is that of
/// database.New, which the migrations share.
pub async fn open(
    target: Target,
    max_open: u32,
    max_idle: u32,
    idle_timeout: Duration,
    deadline: tokio::time::Instant,
) -> Result<(PgPool, PgConnectOptions), String> {
    let options = by(
        deadline,
        ping_failed("network_timeout"),
        ping_with_retry(target),
    )
    .await?;
    let pool = new_pool(options.clone(), max_open, max_idle, idle_timeout);
    if let Err(e) = by(deadline, version_failed(0), check_version(&pool)).await {
        // Not for good: the connection may still wait for its answer.
        let _ = tokio::time::timeout(Duration::from_secs(1), pool.close()).await;
        return Err(e);
    }
    Ok((pool, options))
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
pub(crate) mod tests {
    use super::*;
    use sqlx::postgres::PgSslMode;

    /// A pool on a database that lets clients log in and then never answers
    /// a statement. `refuse_first` closes the first connection at once.
    pub(crate) async fn silent_postgres(refuse_first: bool) -> PgPool {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut first = refuse_first;
            while let Ok((mut stream, _)) = listener.accept().await {
                if first {
                    first = false;
                    drop(stream);
                    continue;
                }
                tokio::spawn(async move {
                    // The startup message, then AuthenticationOk,
                    // BackendKeyData and ReadyForQuery; after that, silence.
                    let mut len = [0u8; 4];
                    if stream.read_exact(&mut len).await.is_err() {
                        return;
                    }
                    let mut rest = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
                    if stream.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let mut hello = vec![b'R', 0, 0, 0, 8, 0, 0, 0, 0];
                    hello.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 1, 0, 0, 0, 2]);
                    hello.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                    if stream.write_all(&hello).await.is_err() {
                        return;
                    }
                    let mut sink = [0u8; 1024];
                    while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
                });
            }
        });
        let options = PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(port)
            .username("u")
            .ssl_mode(PgSslMode::Disable);
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(30))
            // As in the server's own pool: only one idle for a while is asked.
            .test_before_acquire(false)
            .connect_lazy_with(options)
    }

    /// The server's own pool on a new schema of the test database, holding
    /// what `tables` makes, or None when HICHAT_E2E_POSTGRES_DSN is not set.
    /// The connection beside it stays outside the pool; `drop_schema` ends
    /// the test.
    pub(crate) async fn schema(
        max_open: u32,
        tables: &'static str,
    ) -> Option<(PgPool, sqlx::PgConnection)> {
        let dsn = std::env::var("HICHAT_E2E_POSTGRES_DSN").ok()?;
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let name = format!("unit_{}_{nanos}", std::process::id());
        let options: PgConnectOptions = dsn.parse().unwrap();
        let options = options.options([("search_path", &name)]);
        let mut beside = sqlx::PgConnection::connect_with(&options).await.unwrap();
        let sql = format!("CREATE SCHEMA {name}; {tables}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut beside)
            .await
            .unwrap();
        let pool = new_pool(options, max_open, max_open, Duration::from_secs(60));
        Some((pool, beside))
    }

    pub(crate) async fn drop_schema(mut beside: sqlx::PgConnection) {
        let sql = "DO $$ BEGIN EXECUTE 'DROP SCHEMA ' || current_schema() || ' CASCADE'; END $$";
        sqlx::raw_sql(sql).execute(&mut beside).await.unwrap();
    }

    /// Waits until the count `sql` asks for is `want`.
    pub(crate) async fn until(conn: &mut sqlx::PgConnection, sql: &str, want: i64) {
        let began = std::time::Instant::now();
        loop {
            let sql = sqlx::AssertSqlSafe(sql.to_string());
            let got: i64 = sqlx::query_scalar(sql).fetch_one(&mut *conn).await.unwrap();
            if got == want {
                return;
            }
            let waited = began.elapsed();
            assert!(waited < Duration::from_secs(30), "{got}, not {want}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Both places of a pool of two, which a lost place never gives.
    pub(crate) async fn both(pool: &PgPool) -> (Conn, Conn) {
        let both = async { tokio::join!(pool.acquire(), pool.acquire()) };
        let both = tokio::time::timeout(Duration::from_secs(20), both).await;
        let (one, two) = both.expect("both places");
        (one.unwrap(), two.unwrap())
    }

    /// Statements cut off by a plain time limit while a table is locked: none
    /// keeps its place in the pool, and none stays on the server. A
    /// transaction cut off lets go of its locks too.
    #[tokio::test]
    async fn a_cut_statement_gives_its_place_back() {
        let tables = "CREATE TABLE a (n int); CREATE TABLE b (n int)";
        let Some((pool, mut beside)) = schema(2, tables).await else {
            return;
        };
        let mut lock = beside.begin().await.unwrap();
        sqlx::raw_sql("LOCK TABLE a")
            .execute(&mut *lock)
            .await
            .unwrap();
        // The second pool closes every connection that comes back, as the
        // first does after 30 minutes.
        let options = (*pool.connect_options()).clone();
        let old = pool_options(2, Duration::from_secs(60)).max_lifetime(Duration::ZERO);
        let old = crate::pgconn::validated(old, &options).connect_lazy_with(options);
        for pool in [pool, old] {
            // Open already: the limit is for the statement.
            drop(both(&pool).await);
            for _ in 0..4 {
                let cut = within(Duration::from_millis(500), "late".to_string(), async {
                    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
                    for sql in ["INSERT INTO b VALUES (1)", "INSERT INTO a VALUES (1)"] {
                        let done = sqlx::query(sql).execute(&mut *tx).await;
                        done.map_err(|e| e.to_string())?;
                    }
                    Ok(())
                });
                assert_eq!(cut.await, Err("late".to_string()));
            }
            // The return takes a second at most, the cancel follows it. The
            // table stays locked: nothing ends by itself.
            let held = "SELECT count(*) FROM pg_locks
                 WHERE relation IN ('a'::regclass, 'b'::regclass) AND pid <> pg_backend_pid()";
            until(&mut lock, held, 0).await;
            let (one, two) = both(&pool).await;
            assert!(one.tag().is_some() && two.tag().is_some());
        }
        lock.rollback().await.unwrap();
        drop_schema(beside).await;
    }

    /// A pool with every connection taken, on a clock that moves by itself:
    /// whoever asks for one waits the whole WAIT_LIMIT for nothing.
    pub(crate) async fn exhausted() -> (PgPool, Vec<Conn>) {
        let pool = silent_postgres(false).await;
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.unwrap());
        }
        tokio::time::pause();
        (pool, held)
    }

    /// How long `work` takes on a database that never answers, by a clock
    /// that moves by itself. Half an hour stands for "for good".
    pub(crate) async fn unanswered<T>(work: impl AsyncFnOnce(PgPool) -> T) -> (T, Duration) {
        let pool = silent_postgres(false).await;
        drop(pool.acquire().await.unwrap());
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        let done = tokio::time::timeout(Duration::from_secs(1800), work(pool)).await;
        (done.expect("a limit"), start.elapsed())
    }

    /// Steps that share a deadline end with it together.
    #[tokio::test(start_paused = true)]
    async fn a_shared_deadline_is_not_per_step() {
        let start = tokio::time::Instant::now();
        let deadline = broadcast_deadline();
        let slow = |secs| async move {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            Ok(())
        };
        assert_eq!(by(deadline, "late", slow(3)).await, Ok(()));
        assert_eq!(by(deadline, "late", slow(3)).await, Err("late"));
        assert_eq!(by(deadline, "late", slow(3)).await, Err("late"));
        assert_eq!(start.elapsed().as_secs(), 5);
    }

    /// database.New's 90 seconds hold for the ping and the version too.
    #[tokio::test]
    async fn opening_ends_with_the_deadline() {
        let limit = Duration::from_secs(90);
        let (opened, took) = unanswered(async |pool: PgPool| {
            let target = Target {
                options: (*pool.connect_options()).clone(),
                no_statements: false,
            };
            let deadline = tokio::time::Instant::now() + limit;
            open(target, 2, 2, limit, deadline).await.map(drop)
        })
        .await;
        assert!(opened.is_err());
        assert!(took <= limit + Duration::from_secs(2), "{took:?}");
    }

    /// A PostgreSQL that accepts every session, answers Sync, and every
    /// query with a row of two numbers (`pgconn::BACKEND`), which is all the
    /// pool itself asks for. Counts the sessions opened.
    async fn fake_postgres() -> (PgConnectOptions, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const READY: &[u8] = b"Z\0\0\0\x05I";
        // RowDescription (int4, int8), DataRow, CommandComplete.
        const ROW: &[u8] = b"T\0\0\0\x2e\0\x02\
            a\0\0\0\0\0\0\0\0\0\0\x17\0\x04\xff\xff\xff\xff\0\0\
            b\0\0\0\0\0\0\0\0\0\0\x14\0\x08\xff\xff\xff\xff\0\0\
            D\0\0\0\x10\0\x02\0\0\0\x011\0\0\0\x011C\0\0\0\x0dSELECT 1\0";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = opened.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let n = s.read_u32().await?;
                    s.read_exact(&mut vec![0; n as usize - 4]).await?;
                    s.write_all(b"R\0\0\0\x08\0\0\0\0").await?;
                    s.write_all(READY).await?;
                    loop {
                        let kind = s.read_u8().await?;
                        if kind == b'X' {
                            break;
                        }
                        let n = s.read_u32().await?;
                        s.read_exact(&mut vec![0; n as usize - 4]).await?;
                        if kind == b'Q' {
                            s.write_all(ROW).await?;
                        }
                        s.write_all(READY).await?;
                    }
                    std::io::Result::Ok(())
                });
            }
        });
        let options = PgConnectOptions::new()
            .host("127.0.0.1")
            .port(port)
            .username("u")
            .ssl_mode(PgSslMode::Disable);
        (options, opened)
    }

    /// `clients` tasks that check a connection out `times` times each.
    async fn load(pool: &PgPool, clients: usize, times: usize) {
        let tasks: Vec<_> = (0..clients)
            .map(|_| {
                let pool = pool.clone();
                tokio::spawn(async move {
                    for _ in 0..times {
                        let conn = pool.acquire().await.unwrap();
                        tokio::time::sleep(Duration::from_millis(1)).await;
                        drop(conn);
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
    }

    async fn settles_at(pool: &PgPool, size: u32) {
        for _ in 0..300 {
            if pool.size() == size && pool.num_idle() == size as usize {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("size {} idle {}", pool.size(), pool.num_idle());
    }

    // putConnDBLocked: a returned connection goes to a waiting request before
    // the idle limit is looked at. 30 clients on 4 connections always leave
    // someone waiting until the last ones finish, so nearly every checkout
    // reuses one of the four; a cap applied first opens one per release.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn waiting_requests_get_a_returned_connection_before_the_idle_cap() {
        for max_idle in [0, 1] {
            let (options, opened) = fake_postgres().await;
            let pool = new_pool(options, 4, max_idle, Duration::from_secs(300));
            load(&pool, 30, 10).await;
            let n = opened.load(std::sync::atomic::Ordering::SeqCst);
            assert!((4..=20).contains(&n), "idle {max_idle}: {n} sessions");
            settles_at(&pool, max_idle).await;
            pool.close().await;
        }
    }

    // Six connections coming back at once with SetMaxIdleConns(2): two stay.
    #[tokio::test]
    async fn at_most_max_idle_connections_stay_after_a_burst() {
        let (options, _) = fake_postgres().await;
        let pool = new_pool(options, 8, 2, Duration::from_secs(300));
        let mut held = Vec::new();
        for _ in 0..6 {
            held.push(pool.acquire().await.unwrap());
        }
        assert_eq!(pool.size(), 6);
        drop(held);
        settles_at(&pool, 2).await;
        pool.close().await;
    }

    // Connections that come back a while after an earlier one are closed as
    // soon as after a quiet time.
    #[tokio::test]
    async fn an_earlier_return_does_not_delay_the_idle_cap() {
        let (options, _) = fake_postgres().await;
        let pool = new_pool(options, 8, 2, Duration::from_secs(300));
        let mut held = Vec::new();
        for _ in 0..7 {
            held.push(pool.acquire().await.unwrap());
        }
        drop(held.pop());
        // Looks at 1, 3, 7 ... 511 and 1023 ms after it.
        tokio::time::sleep(Duration::from_millis(600)).await;
        drop(held);
        let start = std::time::Instant::now();
        settles_at(&pool, 2).await;
        assert!(start.elapsed() < Duration::from_millis(200));
        pool.close().await;
    }

    // Connections the reaper closed for their age take no place: later ones
    // are kept up to the cap again.
    #[tokio::test]
    async fn a_reaped_connection_frees_its_idle_place() {
        let (options, opened) = fake_postgres().await;
        let short =
            pool_options(4, Duration::from_millis(300)).max_lifetime(Duration::from_millis(100));
        let pool = capped_pool(short, options, 4, 2);
        for round in 1..=2 {
            let held = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
            drop(held);
            settles_at(&pool, 2).await;
            assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 2 * round);
            settles_at(&pool, 0).await;
        }
        pool.close().await;
    }

    // SetMaxIdleConns(0) without a waiting request: every checkout opens its
    // own connection.
    #[tokio::test]
    async fn no_idle_connection_is_reused_with_a_cap_of_zero() {
        let (options, opened) = fake_postgres().await;
        let pool = new_pool(options, 4, 0, Duration::from_secs(300));
        for _ in 0..5 {
            drop(pool.acquire().await.unwrap());
            settles_at(&pool, 0).await;
        }
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 5);
        pool.close().await;
    }

    // postgresConnectFailureCode for TLS failures as the handshake reports
    // them (inside an io::Error), and for a failed name lookup.
    #[tokio::test]
    async fn tls_and_lookup_failures_have_gos_categories() {
        use rustls::{AlertDescription, CertificateError, Error as Tls};
        use std::io::{Error, ErrorKind};
        let tls = |e: Tls| failure_code(&sqlx::Error::Io(Error::new(ErrorKind::InvalidData, e)));
        for e in [
            CertificateError::UnknownIssuer,
            CertificateError::NotValidForName,
            CertificateError::Expired,
        ] {
            assert_eq!(tls(Tls::InvalidCertificate(e)), "tls_certificate");
        }
        assert_eq!(
            tls(Tls::AlertReceived(AlertDescription::UnknownCA)),
            "network_connection"
        );
        assert_eq!(tls(Tls::DecryptError), "connection_unknown");
        assert_eq!(
            failure_code(&sqlx::Error::Io(ErrorKind::UnexpectedEof.into())),
            "connection_unknown"
        );
        assert_eq!(
            failure_code(&sqlx::Error::Tls("server does not support TLS".into())),
            "connection_unknown"
        );
        // A label over 63 bytes is no host name: refused without a query.
        let options = PgConnectOptions::new().host(&"x".repeat(70)).port(1);
        let err = look_up(&options).await.unwrap_err();
        assert_eq!(failure_code(&err), "dns_lookup", "{err:?}");
        let options = PgConnectOptions::new().host("127.0.0.1").port(1);
        look_up(&options).await.unwrap();
    }

    // postgresConnectFailureCode for what a dial returns, and
    // pingPostgresWithRetry's attempts: a refused dial is retried twice, an
    // authentication failure never.
    #[tokio::test]
    async fn ping_retries_only_transient_failures() {
        use std::io::{Error, ErrorKind};
        let refused = || sqlx::Error::Io(Error::from(ErrorKind::ConnectionRefused));
        assert_eq!(failure_code(&refused()), "network_connection");
        assert_eq!(
            failure_code(&sqlx::Error::Io(Error::from(ErrorKind::TimedOut))),
            "network_timeout"
        );
        assert_eq!(failure_code(&sqlx::Error::PoolTimedOut), "network_timeout");
        assert_eq!(
            failure_code(&sqlx::Error::Protocol("x".into())),
            "connection_unknown"
        );
        let calls = std::sync::atomic::AtomicU32::new(0);
        let started = std::time::Instant::now();
        let r: Result<(), _> = retry(|| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err(failure_code(&refused())) }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert!(started.elapsed() >= Duration::from_millis(1500));
        calls.store(0, std::sync::atomic::Ordering::SeqCst);
        let r: Result<(), _> = retry(|| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err(failure_code(&sqlx::Error::Protocol("x".into()))) }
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
        assert_eq!(failure_code(&err), "network_connection", "{err:?}");
    }

    /// PostgreSQL answers the COMMIT of a failed transaction with a ROLLBACK
    /// and no error; the caller must not take that for stored
    /// (`vendor/README.md`, sqlx-postgres).
    #[tokio::test]
    async fn a_commit_that_rolled_back_is_an_error() {
        let Some(pool) = crate::export::pgcancel::tests::test_pool(1).await else {
            return;
        };
        let mut tx = pool.begin().await.unwrap();
        assert!(sqlx::query("SELECT 1/0").execute(&mut *tx).await.is_err());
        let err = tx.commit().await.expect_err("the transaction was undone");
        assert_eq!(
            crate::logx::db_err_text(&err),
            "commit unexpectedly resulted in rollback"
        );
        // The connection is usable again, and a failure a savepoint undid
        // does not count.
        let mut tx = pool.begin().await.unwrap();
        let mut inner = sqlx::Connection::begin(&mut *tx).await.unwrap();
        assert!(
            sqlx::query("SELECT 1/0")
                .execute(&mut *inner)
                .await
                .is_err()
        );
        inner.rollback().await.unwrap();
        tx.commit().await.unwrap();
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
            "network_connection"
        );
        assert_eq!(tls(rustls::Error::DecryptError), "connection_unknown");
        assert_eq!(io(ErrorKind::TimedOut.into()), "network_timeout");
        assert_eq!(io(ErrorKind::ConnectionReset.into()), "network_connection");
        assert_eq!(io(Error::from_raw_os_error(1)), "network_connection");
        assert_eq!(io(ErrorKind::UnexpectedEof.into()), "connection_unknown");
        assert_eq!(
            failure_code(&sqlx::Error::Tls("server does not support TLS".into())),
            "connection_unknown"
        );
    }
}
