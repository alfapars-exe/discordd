//! Single-backend ownership, mirrored from server/database/singleton.go.
//!
//! Exactly one server process may own a database. Go and Rust must take the same
//! advisory lock with the same semantics, or during cutover each could believe it
//! is the owner, or terminate the other's session:
//!
//! - `pg_try_advisory_lock(7341982, 30)` on a connection checked out of the
//!   pool for good (`db.Conn(ctx)`): it counts against POSTGRES_MAX_OPEN_CONNS,
//!   and a busy attempt gives it back to the pool;
//! - on success, `idle_session_timeout` 30 s on that session, so a frozen owner
//!   loses the lock instead of holding it forever;
//! - while busy: look up the holder; if it is an idle `hichat` session whose last
//!   state change is over 60 s old, terminate it and retry; else wait 5 s;
//! - after acquiring: probe once a second that this session still holds the lock,
//!   and stop the service when it does not (fail closed).

use sqlx::PgPool;
use sqlx::postgres::PgConnection;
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
    Busy(Option<Box<Holder>>),
    /// db.Conn's own error, unwrapped.
    Conn(sqlx::Error),
    /// The pg_try_advisory_lock query failed.
    Check(sqlx::Error),
    /// set_config('idle_session_timeout', …) failed.
    IdleLimit(sqlx::Error),
    /// Go's acquire context ran out before an attempt finished (with
    /// HICHAT_BACKEND_OWNER_WAIT=0, before the first one).
    Deadline,
}

impl std::fmt::Display for OwnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OwnerError::Busy(Some(h)) => write!(
                f,
                "single backend ownership unavailable: held by pid {} (application {}, client {}, state {}, since {}, last change {})",
                h.pid,
                crate::social::go_quote(&h.application_name),
                crate::social::go_quote(&h.client_addr),
                crate::social::go_quote(&h.state),
                h.since,
                h.last_change
            ),
            OwnerError::Busy(None) => {
                f.write_str("single backend ownership unavailable: holder not visible")
            }
            OwnerError::Conn(err) => f.write_str(&crate::logx::db_err_text(err)),
            OwnerError::Check(err) => write!(
                f,
                "backend ownership check failed: {}",
                crate::logx::db_err_text(err)
            ),
            OwnerError::IdleLimit(err) => write!(
                f,
                "backend ownership idle limit failed: {}",
                crate::logx::db_err_text(err)
            ),
            OwnerError::Deadline => f.write_str("context deadline exceeded"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Holder {
    pub pid: i32,
    pub application_name: String,
    pub client_addr: String,
    pub state: String,
    /// backend_start and state_change as Go prints them (RFC 3339, UTC,
    /// seconds; the zero time when not visible).
    pub since: String,
    pub last_change: String,
}

/// The owning connection: a pool connection that never goes back.
pub type Owner = crate::db::Conn;

/// AcquireBackendOwner (singleton.go:44-66): one attempt on a pool
/// connection. Returns it while it holds the lock; it must stay checked out
/// for as long as the service runs. A busy or failed attempt hands the
/// connection back to the pool (sql.Conn.Close).
pub async fn acquire(pool: &PgPool) -> Result<Owner, OwnerError> {
    let mut conn = pool.acquire().await.map_err(OwnerError::Conn)?;
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(7341982,30)")
        .fetch_one(&mut *conn)
        .await
        .map_err(OwnerError::Check)?;
    if !acquired {
        return Err(OwnerError::Busy(None));
    }
    if let Err(err) = sqlx::query("SELECT set_config('idle_session_timeout', $1, false)")
        .bind(IDLE_TIMEOUT_MS)
        .execute(&mut *conn)
        .await
    {
        let _ = sqlx::query("SELECT pg_advisory_unlock(7341982,30)")
            .execute(&mut *conn)
            .await;
        return Err(OwnerError::IdleLimit(err));
    }
    Ok(conn)
}

/// Retries while busy, reclaiming a stale idle `hichat` owner, until `max_wait`
/// (WaitForBackendOwner under main.go's acquire context: an attempt that
/// cannot finish before the deadline, or any attempt at all with a zero wait,
/// fails with the context's error).
pub async fn wait_for(
    pool: &PgPool,
    max_wait: Duration,
    on_busy: impl Fn(Option<&Holder>),
    on_reclaim: impl Fn(&Holder),
) -> Result<Owner, OwnerError> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(OwnerError::Deadline);
        }
        match tokio::time::timeout_at(deadline, acquire(pool)).await {
            Err(_) => return Err(OwnerError::Deadline),
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(OwnerError::Busy(_))) => {}
            Ok(Err(err)) => return Err(err),
        }
        let holder = lookup_holder(pool, deadline).await;
        on_busy(holder.as_ref());
        if reclaim_stale(pool, holder.as_ref(), deadline).await {
            if let Some(h) = &holder {
                on_reclaim(h);
            }
            continue;
        }
        // As Go: sleep the retry interval unless the deadline comes first, and
        // then give up without a further attempt.
        if tokio::time::timeout_at(deadline, tokio::time::sleep(RETRY))
            .await
            .is_err()
        {
            return Err(OwnerError::Busy(holder.map(Box::new)));
        }
    }
}

async fn lookup_holder(pool: &PgPool, deadline: tokio::time::Instant) -> Option<Holder> {
    type Row = (
        i32,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let query = sqlx::query_as::<_, Row>(
        "SELECT l.pid, a.application_name, host(a.client_addr), a.state,
                COALESCE(to_char(a.backend_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '0001-01-01T00:00:00Z'),
                COALESCE(to_char(a.state_change AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '0001-01-01T00:00:00Z')
         FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid
         WHERE l.locktype='advisory' AND l.classid=7341982 AND l.objid=30 AND l.objsubid=2 AND l.granted
         LIMIT 1",
    )
    .fetch_one(pool);
    // A 2 s budget inside the acquire context.
    let limit = deadline.min(tokio::time::Instant::now() + Duration::from_secs(2));
    let (pid, app, addr, state, since, last_change) =
        tokio::time::timeout_at(limit, query).await.ok()?.ok()?;
    Some(Holder {
        pid,
        application_name: app.unwrap_or_default(),
        client_addr: addr.unwrap_or_default(),
        state: state.unwrap_or_default(),
        since,
        last_change,
    })
}

async fn reclaim_stale(
    pool: &PgPool,
    holder: Option<&Holder>,
    deadline: tokio::time::Instant,
) -> bool {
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
    // A 5 s budget inside the acquire context.
    let limit = deadline.min(tokio::time::Instant::now() + Duration::from_secs(5));
    matches!(tokio::time::timeout_at(limit, query).await, Ok(Ok(true)))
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

/// Probes every second; returns when ownership is lost. The caller stops the
/// process. time.NewTicker drops the ticks a slow probe misses rather than
/// firing them back to back (singleton.go:187), hence Skip.
pub async fn watch(conn: &mut PgConnection) {
    let mut ticker =
        tokio::time::interval_at(tokio::time::Instant::now() + PROBE_INTERVAL, PROBE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        if !still_owned(conn).await {
            return;
        }
    }
}

// The key pair is fixed by the Go server; changing it breaks the handoff.
const _: () = assert!(KEY_CLASS == 7_341_982 && KEY_OBJ == 30);

#[cfg(test)]
mod tests {
    use super::*;

    /// pg_terminate_backend gets what is left of the acquire context.
    #[tokio::test]
    async fn a_reclaim_ends_with_the_wait() {
        let left = Duration::from_secs(1);
        let (reclaimed, took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let deadline = tokio::time::Instant::now() + left;
            reclaim_stale(&pool, Some(&holder()), deadline).await
        })
        .await;
        assert!(!reclaimed);
        assert!(took < left * 2, "{took:?}");
    }

    fn holder() -> Holder {
        Holder {
            pid: 206,
            application_name: "hichat".into(),
            client_addr: "172.17.0.1".into(),
            state: "idle".into(),
            since: "2026-12-21T16:55:54Z".into(),
            last_change: "2026-12-21T16:56:01Z".into(),
        }
    }

    // describeBackendOwnerHolder, wrapped in ErrBackendOwnerBusy.
    #[test]
    fn busy_error_reads_like_go() {
        assert_eq!(
            OwnerError::Busy(Some(Box::new(holder()))).to_string(),
            r#"single backend ownership unavailable: held by pid 206 (application "hichat", client "172.17.0.1", state "idle", since 2026-12-21T16:55:54Z, last change 2026-12-21T16:56:01Z)"#
        );
        assert_eq!(
            OwnerError::Busy(None).to_string(),
            "single backend ownership unavailable: holder not visible"
        );
        assert_eq!(
            OwnerError::Deadline.to_string(),
            "context deadline exceeded"
        );
    }

    #[test]
    fn holder_text_quotes_like_go() {
        let mut h = holder();
        h.application_name = "psql \u{1}ş".into();
        assert_eq!(
            OwnerError::Busy(Some(Box::new(h))).to_string(),
            r#"single backend ownership unavailable: held by pid 206 (application "psql \x01ş", client "172.17.0.1", state "idle", since 2026-12-21T16:55:54Z, last change 2026-12-21T16:56:01Z)"#
        );
    }

    // HICHAT_BACKEND_OWNER_WAIT=0: Go's acquire context is already over, so
    // db.Conn fails before any attempt even when nobody holds the lock.
    #[tokio::test]
    async fn zero_wait_fails_before_connecting() {
        let options = sqlx::postgres::PgConnectOptions::new()
            .host("127.0.0.1")
            .port(9);
        let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options);
        let started = std::time::Instant::now();
        let result = wait_for(
            &pool,
            Duration::ZERO,
            |_| panic!("busy"),
            |_| panic!("reclaim"),
        )
        .await;
        assert!(matches!(result, Err(OwnerError::Deadline)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
