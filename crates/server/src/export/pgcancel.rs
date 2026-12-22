//! What Go's driver does to a statement whose context ends, for sqlx.
//!
//! Go: database/sql hands the context to pgx. When it ends while a
//! statement waits for the server, the connection's read deadline fires and
//! pgconn closes the connection in the background (`asyncClose`,
//! pgconn/pgconn.go:830-862 of pgx v5.12.0): a CancelRequest for that
//! backend on a new connection, then Terminate, then the socket, all within
//! one fifteen second deadline. On the server the statement ends at once
//! with "canceling statement due to user request"; its transaction is
//! rolled back and its locks are released. The caller has its error at
//! once (pgconn/errors.go:164-178 normalizeTimeoutError: "context canceled",
//! or "timeout: context deadline exceeded"), and database/sql drops the
//! connection from its count.
//!
//! sqlx: a dropped query future sends nothing. The connection goes back to
//! the pool through a ping that first waits for the abandoned statement's
//! answer, so a statement blocked on a lock stays blocked, and keeps its
//! transaction's locks and its pool slot until the lock is granted.
//!
//! A `Session` is the connection of one bounded piece of work. The work
//! runs its statements on `conn()`; when its bound or its context ends
//! first, the session is dropped (or `abort`ed, or `settle`d with None) and
//! its connection gets what asyncClose does. `finish` (or `settle` with
//! Some) gives a connection whose work completed back to the pool. A
//! session dropped any other way, for example because the future that owned
//! it was dropped by an outer cancellation, is aborted too: that is what
//! pgx's context watcher does when the context of a statement in flight
//! ends, whoever ended it.
//!
//! One thing is not Go's. sqlx keeps the backend's cancel key to itself
//! (sqlx-postgres-0.9.0/src/connection/mod.rs:51,56), so the CancelRequest
//! packet cannot be built here. `pg_cancel_backend(pid)` has the server
//! deliver the same signal to the same backend (both end in SIGINT to it).
//! It runs on a connection of its own, dialled for the cancel with the
//! pool's options and closed right after, as pgx dials one for its
//! CancelRequest: it does not wait for a free pool slot, so an exhausted
//! pool cannot hold the cancel back. The price is one
//! `SELECT pg_backend_pid()` when a session takes its connection, and the
//! cancel's connection is a full session (it counts against
//! max_connections, where a CancelRequest does not).

use crate::shutdown::Cancel;
use sqlx::pool::PoolConnection;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool, Postgres};
use std::sync::Arc;
use std::time::Duration;

/// asyncClose's deadline for the cancel request and the close together.
const CLOSE_LIMIT: Duration = Duration::from_secs(15);

/// ctx.Err() for a cancelled context.
pub(crate) const CANCELED: &str = "context canceled";
/// ctx.Err() for an expired deadline.
pub(crate) const EXPIRED: &str = "context deadline exceeded";

pub(crate) struct Session {
    pool: PgPool,
    conn: Option<PoolConnection<Postgres>>,
    /// The backend behind `conn`, once known.
    pid: Option<i32>,
}

impl Session {
    pub(crate) fn new(pool: &PgPool) -> Session {
        Session {
            pool: pool.clone(),
            conn: None,
            pid: None,
        }
    }

    /// The session's connection, taken from the pool at first use and kept
    /// until the session ends. A transaction begun on it and dropped
    /// unfinished rolls back with the next thing sent, as with any sqlx
    /// connection.
    pub(crate) async fn conn(&mut self) -> Result<&mut PgConnection, sqlx::Error> {
        if self.conn.is_none() {
            self.conn = Some(self.pool.acquire().await?);
        }
        let conn = self.conn.as_mut().expect("taken above");
        if self.pid.is_none() {
            self.pid = Some(
                sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut **conn)
                    .await?,
            );
        }
        Ok(conn)
    }

    /// Whether the session has a connection: the work got past waiting for
    /// one, so what it was doing when it was cut was talking to the server.
    pub(crate) fn holds(&self) -> bool {
        self.conn.is_some()
    }

    /// The work completed: the connection goes back to the pool.
    pub(crate) fn finish(mut self) {
        self.conn.take();
    }

    /// The work was abandoned where it stood: whatever statement it left
    /// running is cancelled on the server and the connection is closed, in
    /// the background, as asyncClose does. Without a connection there is
    /// nothing to do.
    pub(crate) fn abort(self) {
        drop(self);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            close_abandoned(&self.pool, conn, self.pid);
        }
    }
}

/// The end of a step that ran on `session`: `out` is None when the step was
/// dropped because its bound or its context ended first, and then the
/// session is aborted. Otherwise its connection goes back to the pool.
pub(crate) fn settle<T>(out: Option<T>, session: Session) -> Option<T> {
    match out {
        Some(_) => session.finish(),
        None => session.abort(),
    }
    out
}

/// One repository call under a Go context (`cancel`, with `deadline` when
/// it has one), as database/sql and pgx run it. A context that has already
/// ended is refused before a connection is taken; one that ends while the
/// call waits for a connection fails it with ctx.Err(); one that ends once
/// the call talks to the server fails it with pgconn's text and has its
/// statement cancelled on the server and its connection closed in the
/// background (`Ended::text`, `Session`). Err is that text; Ok is what the
/// call itself returned. A call that keeps one connection throughout (a
/// transaction, as database/sql's Tx does) runs whole inside `work`.
pub(crate) async fn under<T, E: From<sqlx::Error>>(
    pool: &PgPool,
    cancel: &mut Cancel,
    deadline: Option<tokio::time::Instant>,
    work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>,
) -> Result<Result<T, E>, String> {
    let mut session = Session::new(pool);
    let out = tokio::select! {
        biased;
        ended = ended(cancel, deadline) => Err(ended),
        done = async {
            let conn = session.conn().await.map_err(E::from)?;
            work(conn).await
        } => Ok(done),
    };
    match out {
        Ok(done) => {
            session.finish();
            Ok(done)
        }
        Err(ended) => {
            let text = ended.text(session.holds());
            session.abort();
            Err(text)
        }
    }
}

/// The context.WithTimeout a worker's batch runs its repository calls
/// under: the worker's context (cancelled by its stop) with a deadline.
/// Once it has ended, the call in flight fails with pgconn's text and is
/// cancelled on the server, and every later one is refused with ctx.Err().
pub(crate) struct CallCtx<'a> {
    pool: &'a PgPool,
    cancel: &'a mut Cancel,
    deadline: tokio::time::Instant,
}

impl<'a> CallCtx<'a> {
    pub(crate) fn new(pool: &'a PgPool, cancel: &'a mut Cancel, timeout: Duration) -> Self {
        CallCtx {
            pool,
            cancel,
            deadline: tokio::time::Instant::now() + timeout,
        }
    }

    /// One repository call (`under`): Err is the text Go logs for it, the
    /// context's or the driver's (`CANCELED` exactly when the stop cut it).
    pub(crate) async fn call<T, E: From<sqlx::Error> + std::fmt::Display + 'static>(
        &mut self,
        work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>,
    ) -> Result<T, String> {
        under(self.pool, self.cancel, Some(self.deadline), work)
            .await?
            .map_err(|e| crate::logx::err_text(&e))
    }

    /// A call that is not a statement (a send): None when the context
    /// ended first, and the call is dropped.
    pub(crate) async fn alive<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = ended(self.cancel, Some(self.deadline)) => None,
            done = work => Some(done),
        }
    }
}

/// asyncClose for a pool connection whose statement was abandoned: it
/// leaves the pool's count at once (database/sql discards a bad connection
/// the same way), and in the background, within fifteen seconds in all,
/// the backend `pid` (when known) is cancelled over a connection of its
/// own, what the server still sends is read, and the connection is closed.
pub(crate) fn close_abandoned(pool: &PgPool, conn: PoolConnection<Postgres>, pid: Option<i32>) {
    let raw = conn.detach();
    let options = pool.connect_options();
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            rt.spawn(bounded(CLOSE_LIMIT, close_cancelled(options, raw, pid)));
        }
        // No runtime left to run it on: the socket closes with the drop.
        Err(_) => drop(raw),
    }
}

/// The whole close sequence under one deadline, as asyncClose sets one
/// deadline before its CancelRequest and lets everything after it fall
/// through to the socket's close when it passes.
async fn bounded(limit: Duration, work: impl Future<Output = ()>) {
    let _ = tokio::time::timeout(limit, work).await;
}

async fn close_cancelled(options: Arc<PgConnectOptions>, mut conn: PgConnection, pid: Option<i32>) {
    if let Some(pid) = pid {
        cancel_backend(&options, pid).await;
    }
    // Read what the cancelled statement and the queued ROLLBACK answer
    // before closing: a socket closed over unread data is reset, not
    // closed (pgx drains the connection for the same reason). The first
    // ping stops at the cancelled statement's error.
    for _ in 0..3 {
        if conn.ping().await.is_ok() {
            break;
        }
    }
    // Terminate, then the socket.
    let _ = conn.close().await;
}

/// CancelRequest's stand-in: pg_cancel_backend on a connection dialled
/// for it, closed once the server has answered.
async fn cancel_backend(options: &PgConnectOptions, pid: i32) {
    if let Ok(mut c) = PgConnection::connect_with(options).await {
        let _ = sqlx::query("SELECT pg_cancel_backend($1)")
            .bind(pid)
            .execute(&mut c)
            .await;
        let _ = c.close().await;
    }
}

/// Why a statement run under a Go context was cut off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Canceled,
    Expired,
}

impl Ended {
    /// The error the caller sees. Before the statement reached the server
    /// (database/sql waiting for a connection, or refusing a context that
    /// has already ended) it is ctx.Err() as it is; once the statement is
    /// in flight it is pgconn's normalizeTimeoutError, which keeps a
    /// cancellation's text and gives a deadline the "timeout: " prefix.
    pub(crate) fn text(self, in_flight: bool) -> String {
        match (self, in_flight) {
            (Ended::Canceled, _) => CANCELED.to_string(),
            (Ended::Expired, false) => EXPIRED.to_string(),
            (Ended::Expired, true) => format!("timeout: {EXPIRED}"),
        }
    }
}

/// `<-ctx.Done()` for a context that is `cancel` with an optional
/// deadline: which of the two ended it (the cancel when both have).
pub(crate) async fn ended(cancel: &mut Cancel, deadline: Option<tokio::time::Instant>) -> Ended {
    if cancel.is_cancelled() {
        return Ended::Canceled;
    }
    if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
        return Ended::Expired;
    }
    let expiry = async {
        match deadline {
            Some(d) => tokio::time::sleep_until(d).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Ended::Canceled,
        _ = expiry => Ended::Expired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_texts_are_pgx_and_database_sql() {
        assert_eq!(Ended::Canceled.text(false), "context canceled");
        assert_eq!(Ended::Canceled.text(true), "context canceled");
        assert_eq!(Ended::Expired.text(false), "context deadline exceeded");
        assert_eq!(
            Ended::Expired.text(true),
            "timeout: context deadline exceeded"
        );
    }

    /// asyncClose's one deadline covers the whole sequence, the close
    /// included: a step that never ends is cut at the limit.
    #[tokio::test]
    async fn the_close_sequence_is_bounded_as_a_whole() {
        let began = Instant::now();
        bounded(Duration::from_millis(100), std::future::pending::<()>()).await;
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(100) && took < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn ended_tells_which_came_first() {
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let mut cancel = Cancel::new(stopped);
        let soon = tokio::time::Instant::now() + Duration::from_millis(30);
        assert_eq!(ended(&mut cancel, Some(soon)).await, Ended::Expired);
        assert_eq!(ended(&mut cancel, Some(soon)).await, Ended::Expired);
        stop.send_replace(true);
        assert_eq!(ended(&mut cancel, Some(soon)).await, Ended::Canceled);
        assert_eq!(ended(&mut cancel, None).await, Ended::Canceled);
    }

    /// The test database of the parity harness (HICHAT_E2E_POSTGRES_DSN),
    /// or None when it is not set: the tests below then pass without
    /// running. They use advisory locks under a random key only, so they
    /// leave nothing behind.
    async fn test_pool(max: u32) -> Option<PgPool> {
        let dsn = std::env::var("HICHAT_E2E_POSTGRES_DSN").ok()?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(max)
                .acquire_timeout(Duration::from_secs(30))
                .connect(&dsn)
                .await
                .expect("the test database"),
        )
    }

    fn key() -> i64 {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        i64::try_from(n % (1 << 40)).unwrap() + 7_000_000_000_000
    }

    /// Backends of this database waiting for the advisory lock `key`.
    async fn waiting(dsn_conn: &mut PgConnection, key: i64) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND NOT granted
             AND (classid::bigint << 32) | objid::bigint = $1",
        )
        .bind(key)
        .fetch_one(dsn_conn)
        .await
        .unwrap()
    }

    async fn until_waiting(observer: &mut PgConnection, key: i64, want: i64) -> Duration {
        let began = Instant::now();
        while waiting(observer, key).await != want {
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "still not {want} waiting for the lock"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        began.elapsed()
    }

    /// A session whose owner is dropped by an outer cancellation (here a
    /// timeout around the whole piece of work) while its statement waits
    /// for a lock: the statement is cancelled on the server, as pgx's
    /// context watcher cancels it. The pool has a single connection, and
    /// the abandoned session holds it: the cancel cannot wait for a pool
    /// slot and must still land at once.
    #[tokio::test]
    async fn a_dropped_session_is_cancelled_even_with_the_pool_exhausted() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let dsn = std::env::var("HICHAT_E2E_POSTGRES_DSN").unwrap();
        let mut holder = PgConnection::connect(&dsn).await.unwrap();
        let mut observer = PgConnection::connect(&dsn).await.unwrap();
        let key = key();
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(key)
            .execute(&mut holder)
            .await
            .unwrap();
        let work = {
            let pool = pool.clone();
            async move {
                let mut session = Session::new(&pool);
                let conn = session.conn().await?;
                sqlx::query("SELECT pg_advisory_lock($1)")
                    .bind(key)
                    .execute(conn)
                    .await?;
                session.finish();
                Ok::<(), sqlx::Error>(())
            }
        };
        let outer = tokio::spawn(work);
        until_waiting(&mut observer, key, 1).await;
        outer.abort();
        let _ = outer.await;
        let took = until_waiting(&mut observer, key, 0).await;
        assert!(took < Duration::from_secs(3), "cancelled after {took:?}");
        // The abandoned connection left the pool's count: the pool can
        // open another one while the old one closes.
        let again: i32 = tokio::time::timeout(
            Duration::from_secs(5),
            sqlx::query_scalar("SELECT 1").fetch_one(&pool),
        )
        .await
        .expect("a fresh pool connection")
        .unwrap();
        assert_eq!(again, 1);
        sqlx::query("SELECT pg_advisory_unlock_all()")
            .execute(&mut holder)
            .await
            .unwrap();
    }

    /// A session that completed goes back to the pool untouched: the next
    /// checkout gets the same backend.
    #[tokio::test]
    async fn a_finished_session_returns_its_connection() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let mut session = Session::new(&pool);
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(session.conn().await.unwrap())
            .await
            .unwrap();
        settle(Some(()), session);
        let next: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(pid, next);
    }
}
