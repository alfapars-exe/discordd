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
    Busy(Option<Box<Holder>>),
    Db(sqlx::Error),
    /// Go's acquire context ran out before an attempt finished (with
    /// HICHAT_BACKEND_OWNER_WAIT=0, before the first one).
    Deadline,
}

impl std::fmt::Display for OwnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OwnerError::Busy(Some(h)) => write!(
                f,
                "single backend ownership unavailable: held by pid {} (application {:?}, client {:?}, state {:?}, since {}, last change {})",
                h.pid, h.application_name, h.client_addr, h.state, h.since, h.last_change
            ),
            OwnerError::Busy(None) => {
                f.write_str("single backend ownership unavailable: holder not visible")
            }
            OwnerError::Db(err) => write!(f, "backend ownership check failed: {err}"),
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

/// Retries while busy, reclaiming a stale idle `hichat` owner, until `max_wait`
/// (WaitForBackendOwner under main.go's acquire context: an attempt that
/// cannot finish before the deadline, or any attempt at all with a zero wait,
/// fails with the context's error).
pub async fn wait_for(
    options: &PgConnectOptions,
    pool: &PgPool,
    max_wait: Duration,
    on_busy: impl Fn(Option<&Holder>),
    on_reclaim: impl Fn(&Holder),
) -> Result<PgConnection, OwnerError> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(OwnerError::Deadline);
        }
        match tokio::time::timeout_at(deadline, acquire(options)).await {
            Err(_) => return Err(OwnerError::Deadline),
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(OwnerError::Busy(_))) => {}
            Ok(Err(err)) => return Err(err),
        }
        let holder = lookup_holder(pool, deadline).await;
        on_busy(holder.as_ref());
        if reclaim_stale(pool, holder.as_ref()).await {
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

/// One boot-component record on stderr: `LEVEL boot message key=value...`,
/// a value quoted the way slog's text handler does when it is empty or holds
/// a space, `=`, `"` or a control character.
pub fn log_line(level: &str, message: &str, attrs: &[(&str, String)]) {
    eprintln!("{}", format_line(level, message, attrs));
}

fn format_line(level: &str, message: &str, attrs: &[(&str, String)]) -> String {
    let mut line = format!("{level} boot {message}");
    for (key, value) in attrs {
        let quote = value.is_empty()
            || value
                .chars()
                .any(|c| c == ' ' || c == '=' || c == '"' || c.is_control());
        if quote {
            line.push_str(&format!(" {key}={value:?}"));
        } else {
            line.push_str(&format!(" {key}={value}"));
        }
    }
    line
}

// The key pair is fixed by the Go server; changing it breaks the handoff.
const _: () = assert!(KEY_CLASS == 7_341_982 && KEY_OBJ == 30);

#[cfg(test)]
mod tests {
    use super::*;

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
    fn log_lines_quote_like_slog_text() {
        let err = OwnerError::Busy(Some(Box::new(holder()))).to_string();
        assert_eq!(
            format_line(
                "ERROR",
                "another backend owns this database",
                &[("err", err)]
            ),
            r#"ERROR boot another backend owns this database err="single backend ownership unavailable: held by pid 206 (application \"hichat\", client \"172.17.0.1\", state \"idle\", since 2026-12-21T16:55:54Z, last change 2026-12-21T16:56:01Z)""#
        );
        assert_eq!(
            format_line(
                "WARN",
                "m",
                &[
                    ("max_wait", "3m0s".into()),
                    ("holder_client", String::new())
                ]
            ),
            r#"WARN boot m max_wait=3m0s holder_client="""#
        );
    }

    // HICHAT_BACKEND_OWNER_WAIT=0: Go's acquire context is already over, so
    // db.Conn fails before any attempt even when nobody holds the lock.
    #[tokio::test]
    async fn zero_wait_fails_before_connecting() {
        let options = PgConnectOptions::new().host("127.0.0.1").port(9);
        let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options.clone());
        let started = std::time::Instant::now();
        let result = wait_for(
            &options,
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
