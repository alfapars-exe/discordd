//! Single-backend ownership, mirrored from server/database/singleton.go.
//!
//! Exactly one server process may own a database. Go and Rust must take the same
//! advisory lock with the same semantics, or during cutover each could believe it
//! is the owner, or terminate the other's session:
//!
//! - `pg_try_advisory_lock(7341982, 30)` on a connection outside the pool;
//! - on success, `idle_session_timeout` 30 s on that session, so a frozen owner
//!   loses the lock instead of holding it forever;
//! - while busy: look up the holder; if it is an idle `hichat` session whose last
//!   state change is over 60 s old, terminate it and retry; else wait 5 s;
//! - after acquiring: probe once a second that this session still holds the lock,
//!   and stop the service when it does not (fail closed).

use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{Connection, PgPool};
use std::time::Duration;

const KEY_CLASS: i32 = 7_341_982;
const KEY_OBJ: i32 = 30;
const IDLE_TIMEOUT_MS: &str = "30000";
const STALE_AFTER_SECS: f64 = 60.0;
pub const RETRY: Duration = Duration::from_secs(5);
pub const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum OwnerError {
    Busy(Option<Holder>),
    Db(sqlx::Error),
}

impl std::fmt::Display for OwnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OwnerError::Busy(Some(h)) => write!(
                f,
                "single backend ownership unavailable: held by pid {} (application {:?}, client {:?}, state {:?})",
                h.pid, h.application_name, h.client_addr, h.state
            ),
            OwnerError::Busy(None) => {
                f.write_str("single backend ownership unavailable: holder not visible")
            }
            OwnerError::Db(err) => write!(f, "backend ownership check failed: {err}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Holder {
    pub pid: i32,
    pub application_name: String,
    pub client_addr: String,
    pub state: String,
}

/// One attempt. Returns the owning connection, which must be kept open for as
/// long as the service runs: closing it releases the lock.
pub async fn acquire(options: &PgConnectOptions) -> Result<PgConnection, OwnerError> {
    let mut conn = PgConnection::connect_with(options)
        .await
        .map_err(OwnerError::Db)?;
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(7341982,30)")
        .fetch_one(&mut conn)
        .await
        .map_err(OwnerError::Db)?;
    if !acquired {
        let _ = conn.close().await;
        return Err(OwnerError::Busy(None));
    }
    if let Err(err) = sqlx::query("SELECT set_config('idle_session_timeout', $1, false)")
        .bind(IDLE_TIMEOUT_MS)
        .execute(&mut conn)
        .await
    {
        let _ = sqlx::query("SELECT pg_advisory_unlock(7341982,30)")
            .execute(&mut conn)
            .await;
        let _ = conn.close().await;
        return Err(OwnerError::Db(err));
    }
    Ok(conn)
}

/// Retries while busy, reclaiming a stale idle `hichat` owner, until `max_wait`.
pub async fn wait_for(
    options: &PgConnectOptions,
    pool: &PgPool,
    max_wait: Duration,
    on_busy: impl Fn(Option<&Holder>),
) -> Result<PgConnection, OwnerError> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        match acquire(options).await {
            Ok(conn) => return Ok(conn),
            Err(OwnerError::Busy(_)) => {}
            Err(err) => return Err(err),
        }
        let holder = lookup_holder(pool).await;
        on_busy(holder.as_ref());
        if reclaim_stale(pool, holder.as_ref()).await {
            continue;
        }
        // As Go: sleep the retry interval unless the deadline comes first, and
        // then give up without a further attempt.
        if tokio::time::timeout_at(deadline, tokio::time::sleep(RETRY))
            .await
            .is_err()
        {
            return Err(OwnerError::Busy(holder));
        }
    }
}

async fn lookup_holder(pool: &PgPool) -> Option<Holder> {
    let query = sqlx::query_as::<_, (i32, Option<String>, Option<String>, Option<String>)>(
        "SELECT l.pid, a.application_name, host(a.client_addr), a.state
         FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid
         WHERE l.locktype='advisory' AND l.classid=7341982 AND l.objid=30 AND l.objsubid=2 AND l.granted
         LIMIT 1",
    )
    .fetch_one(pool);
    let (pid, app, addr, state) = tokio::time::timeout(Duration::from_secs(2), query)
        .await
        .ok()?
        .ok()?;
    Some(Holder {
        pid,
        application_name: app.unwrap_or_default(),
        client_addr: addr.unwrap_or_default(),
        state: state.unwrap_or_default(),
    })
}

async fn reclaim_stale(pool: &PgPool, holder: Option<&Holder>) -> bool {
    let Some(h) = holder else { return false };
    if h.pid == 0 || h.application_name != crate::db::APPLICATION_NAME || h.state != "idle" {
        return false;
    }
    let query = sqlx::query_scalar::<_, bool>(
        "SELECT COALESCE(bool_or(pg_terminate_backend(a.pid, 5000)), false)
         FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
         WHERE l.locktype='advisory' AND l.classid=7341982 AND l.objid=30 AND l.objsubid=2 AND l.granted
           AND a.pid = $1 AND a.application_name = 'hichat' AND a.state = 'idle'
           AND a.state_change < clock_timestamp() - make_interval(secs => $2)",
    )
    .bind(h.pid)
    .bind(STALE_AFTER_SECS)
    .fetch_one(pool);
    matches!(
        tokio::time::timeout(Duration::from_secs(5), query).await,
        Ok(Ok(true))
    )
}

/// Does this session still hold the lock? Any error counts as "no".
pub async fn still_owned(conn: &mut PgConnection) -> bool {
    let query = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND pid=pg_backend_pid() AND classid=7341982 AND objid=30 AND objsubid=2 AND granted)",
    )
    .fetch_one(conn);
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, query).await,
        Ok(Ok(true))
    )
}

/// Probes every second; returns when ownership is lost. The caller stops the process.
pub async fn watch(mut conn: PgConnection) {
    let mut ticker = tokio::time::interval(PROBE_INTERVAL);
    ticker.tick().await;
    loop {
        ticker.tick().await;
        if !still_owned(&mut conn).await {
            return;
        }
    }
}

// The key pair is fixed by the Go server; changing it breaks the handoff.
const _: () = assert!(KEY_CLASS == 7_341_982 && KEY_OBJ == 30);
