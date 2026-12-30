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
//! pool cannot hold the cancel back. It names the backend by its id and its
//! start: Go's CancelRequest has a secret, and an id alone could be another
//! session's once the server has restarted. The price is one query for the
//! two (`pgconn::BACKEND`) when the server's pool opens a connection
//! (`pgconn::validated`; on any other pool, when a session takes one), and
//! the cancel's connection is a full session (it counts against
//! max_connections, where a CancelRequest does not). If it cannot connect,
//! that is logged, and the statement goes on on the server until it ends by
//! itself, while the pool already opens another connection: on a server
//! that is full, statements that wait for a lock can then add up beyond the
//! pool's size.
//!
//! A statement cut off without a session (`db::within`, a dropped request)
//! ends here as well: its connection goes back to the pool, does not answer
//! within a second and is closed the same way (`RETURN_LIMIT` in
//! `vendor/sqlx-core`). So it is cancelled a second later than Go's.

use crate::pgconn::{BACKEND, Backend};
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
    backend: Option<Backend>,
}

impl Session {
    pub(crate) fn new(pool: &PgPool) -> Session {
        Session {
            pool: pool.clone(),
            conn: None,
            backend: None,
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
        if self.backend.is_none() {
            self.backend = conn.tag();
        }
        if self.backend.is_none() {
            self.backend = Some(sqlx::query_as(BACKEND).fetch_one(&mut **conn).await?);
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
            close_abandoned(&self.pool, conn, self.backend);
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
    let (out, kept) = run_on(Session::new(pool), cancel, deadline, work).await;
    if let Some(session) = kept {
        session.finish();
    }
    out
}

/// `under` on `session`, which may already hold a connection from the call
/// before. It comes back when the call completed without an error, for the
/// next one. After an error its connection has gone back to the pool, which
/// tests it: the next call takes one from there, as each of Go's does.
async fn run_on<T, E: From<sqlx::Error>>(
    mut session: Session,
    cancel: &mut Cancel,
    deadline: Option<tokio::time::Instant>,
    work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>,
) -> (Result<Result<T, E>, String>, Option<Session>) {
    // Whether the call was begun at all: a context that has already ended
    // refuses it, and then a connection held from before is not at fault.
    let mut begun = false;
    let out = tokio::select! {
        biased;
        ended = ended(cancel, deadline) => Err(ended),
        done = async {
            begun = true;
            let conn = session.conn().await.map_err(E::from)?;
            work(conn).await
        } => Ok(done),
    };
    match out {
        Ok(Ok(done)) => (Ok(Ok(done)), Some(session)),
        Ok(Err(e)) => {
            session.finish();
            (Ok(Err(e)), None)
        }
        Err(ended) if begun => {
            let text = ended.text(session.holds());
            session.abort();
            (Err(text), None)
        }
        Err(ended) => {
            session.finish();
            (Err(ended.text(false)), None)
        }
    }
}

/// The context.WithTimeout a worker's batch runs its repository calls
/// under: the worker's context (cancelled by its stop) with a deadline.
/// Once it has ended, the call in flight fails with pgconn's text and is
/// cancelled on the server, and every later one is refused with ctx.Err().
///
/// Calls that follow each other share one connection. The connection goes back to
/// the pool when the context is dropped, when a call fails, and before
/// anything that is not a call (`release`, `alive`): Go holds none there,
/// and work that takes a second connection while holding this one could
/// starve a small pool.
pub(crate) struct CallCtx<'a> {
    pool: &'a PgPool,
    cancel: &'a mut Cancel,
    deadline: tokio::time::Instant,
    /// The connection the last call left. A call takes it out while it
    /// runs, so a call dropped halfway still aborts its session.
    kept: Option<Session>,
}

impl Drop for CallCtx<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<'a> CallCtx<'a> {
    pub(crate) fn new(pool: &'a PgPool, cancel: &'a mut Cancel, timeout: Duration) -> Self {
        CallCtx {
            pool,
            cancel,
            deadline: tokio::time::Instant::now() + timeout,
            kept: None,
        }
    }

    /// Gives the connection between two calls back to the pool. To be
    /// called before waiting for anything but the next call.
    pub(crate) fn release(&mut self) {
        if let Some(session) = self.kept.take() {
            session.finish();
        }
    }

    /// ctx.Deadline().
    pub(crate) fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    /// One repository call (`under`): Err is the text Go logs for it, the
    /// context's or the driver's (`CANCELED` exactly when the stop cut it).
    pub(crate) async fn call<T, E: From<sqlx::Error> + std::fmt::Display + 'static>(
        &mut self,
        work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>,
    ) -> Result<T, String> {
        let session = self.kept.take().unwrap_or_else(|| Session::new(self.pool));
        let (out, kept) = run_on(session, self.cancel, Some(self.deadline), work).await;
        self.kept = kept;
        out?.map_err(|e| crate::logx::err_text(&e))
    }

    /// A call that is not a statement (a send): None when the context
    /// ended first, and the call is dropped. It holds no connection.
    pub(crate) async fn alive<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        self.release();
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
/// `backend` (when known) is cancelled over a connection of its own, what
/// the server still sends is read, and the connection is closed.
fn close_abandoned(pool: &PgPool, conn: PoolConnection<Postgres>, backend: Option<Backend>) {
    close_in_background(pool.connect_options(), conn.detach(), backend);
}

/// The same for a connection that has left its pool.
pub(crate) fn close_in_background(
    options: Arc<PgConnectOptions>,
    raw: PgConnection,
    backend: Option<Backend>,
) {
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            rt.spawn(close_cancelled(CLOSE_LIMIT, options, raw, backend));
        }
        // No runtime left to run it on: the socket closes with the drop.
        Err(_) => drop(raw),
    }
}

/// The whole close sequence under one deadline, as asyncClose sets one
/// deadline before its CancelRequest and lets everything after it fall
/// through to the socket's close when it passes.
async fn close_cancelled(
    limit: Duration,
    options: Arc<PgConnectOptions>,
    mut conn: PgConnection,
    backend: Option<Backend>,
) {
    let deadline = tokio::time::Instant::now() + limit;
    let mut canceller = None;
    if let Some(backend) = backend {
        match cancel_backend(deadline, &options, backend).await {
            Ok(c) => canceller = Some(c),
            // Printed only: a row in app_logs could be the next statement
            // to be cut off.
            Err(code) => crate::logx::line(
                crate::logx::Sev::Warn,
                "database",
                &format!("statement cut off but not cancelled on the server code={code}"),
            ),
        }
    }
    let close = async {
        if let Some(c) = canceller {
            let _ = c.close().await;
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
    };
    let _ = tokio::time::timeout_at(deadline, close).await;
}

/// CancelRequest's stand-in: pg_cancel_backend on a connection dialled for
/// it, which is returned to be closed. A backend that is gone needs none.
/// The error is a fixed category, without the driver's text.
async fn cancel_backend(
    deadline: tokio::time::Instant,
    options: &PgConnectOptions,
    (pid, started): Backend,
) -> Result<PgConnection, &'static str> {
    let cancel = async {
        let mut c = PgConnection::connect_with(options).await?;
        sqlx::query(
            "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
             WHERE pid = $1 AND (extract(epoch FROM backend_start) * 1000000)::bigint = $2",
        )
        .bind(pid)
        .bind(started)
        .execute(&mut c)
        .await?;
        Ok(c)
    };
    crate::db::by(deadline, sqlx::Error::PoolTimedOut, cancel)
        .await
        .map_err(|e| crate::db::failure_code(&e))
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
pub(crate) mod tests {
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
    /// included, on a server that takes the login and then says nothing.
    /// The cancel that did not get through says why.
    #[tokio::test]
    async fn the_close_sequence_is_bounded_as_a_whole() {
        let (failed, took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let options = pool.connect_options();
            let conn = pool.acquire().await.unwrap().detach();
            close_cancelled(CLOSE_LIMIT, options.clone(), conn, Some((1, 1))).await;
            let now = tokio::time::Instant::now();
            cancel_backend(now + CLOSE_LIMIT, &options, (1, 1)).await
        })
        .await;
        assert_eq!(failed.err(), Some("network_timeout"));
        assert_eq!(took.as_secs(), 30);
        tokio::time::resume();
        let nobody = PgConnectOptions::new().host("127.0.0.1").port(1);
        let soon = tokio::time::Instant::now() + CLOSE_LIMIT;
        let failed = cancel_backend(soon, &nobody, (1, 1)).await;
        assert_eq!(failed.err(), Some("network_connection"));
    }

    /// The cancel is for one backend, not for whoever has its id now.
    #[tokio::test]
    async fn a_cancel_does_not_hit_a_backend_with_the_same_id() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let mut session = Session::new(&pool);
        session.conn().await.unwrap();
        let (pid, started) = session.backend.unwrap();
        let running = tokio::spawn(async move {
            let conn = session.conn().await.unwrap();
            let done = sqlx::query("SELECT pg_sleep(60)").execute(conn).await;
            session.finish();
            done.map_err(|e| crate::logx::db_err_text(&e))
        });
        let options = pool.connect_options();
        let mut observer = PgConnection::connect_with(&options).await.unwrap();
        let sleeps = format!(
            "SELECT count(*) FROM pg_stat_activity WHERE pid = {pid} AND wait_event = 'PgSleep'"
        );
        crate::db::tests::until(&mut observer, &sleeps, 1).await;
        let soon = || tokio::time::Instant::now() + CLOSE_LIMIT;
        let other = (pid, started - 1);
        cancel_backend(soon(), &options, other).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished());
        cancel_backend(soon(), &options, (pid, started))
            .await
            .unwrap();
        assert_eq!(
            running.await.unwrap().err().as_deref(),
            Some("ERROR: canceling statement due to user request (SQLSTATE 57014)")
        );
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
    pub(crate) async fn test_pool(max: u32) -> Option<PgPool> {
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
                began.elapsed() < Duration::from_secs(30),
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
        // CLOSE_LIMIT would have closed the socket only.
        assert!(took < Duration::from_secs(10), "cancelled after {took:?}");
        // The abandoned connection left the pool's count: the pool can
        // open another one while the old one closes.
        let again: i32 = tokio::time::timeout(
            Duration::from_secs(20),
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

    /// The calls of one batch follow each other on one connection and ask
    /// for its backend's id once: the id's prepared statement has run once
    /// when the third call looks. (With a session per call it has run three
    /// times.) A pool of one shows who holds the connection: the batch
    /// between two calls, nobody once it is released or dropped.
    #[tokio::test]
    async fn a_batch_asks_for_its_backend_once_and_lets_go_between_other_work() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        // Only a connection that is never given back takes this long.
        let limit = Duration::from_secs(20);
        let mut never = Cancel::never();
        let mut ctx = CallCtx::new(&pool, &mut never, Duration::from_secs(60));
        let one = async |c: &mut PgConnection| {
            sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(c).await
        };
        assert_eq!(ctx.call(one).await, Ok(1));
        assert_eq!(ctx.call(one).await, Ok(1));
        let lookups: i64 = ctx
            .call(async |c| {
                sqlx::query_scalar(
                    "SELECT (generic_plans + custom_plans)::bigint FROM pg_prepared_statements
                     WHERE statement = $1",
                )
                .bind(BACKEND)
                .fetch_one(c)
                .await
            })
            .await
            .unwrap();
        assert_eq!(lookups, 1);
        // A send holds no connection, and neither does released time.
        let free = ctx
            .alive(async { tokio::time::timeout(limit, pool.acquire()).await.is_ok() })
            .await;
        assert_eq!(free, Some(true));
        assert_eq!(ctx.call(one).await, Ok(1));
        ctx.release();
        assert!(tokio::time::timeout(limit, pool.acquire()).await.is_ok());
        // A failed call gives its connection back too.
        assert_eq!(ctx.call(one).await, Ok(1));
        let failed = ctx
            .call(async |c| sqlx::query("SELECT 1/0").execute(c).await)
            .await;
        assert_eq!(
            failed.err().as_deref(),
            Some("ERROR: division by zero (SQLSTATE 22012)")
        );
        assert!(tokio::time::timeout(limit, pool.acquire()).await.is_ok());
        // The end of the batch: the connection is healthy, so it goes back
        // and is not closed.
        let pid = async |c: &mut PgConnection| {
            sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() + 0")
                .fetch_one(c)
                .await
        };
        let mine = ctx.call(pid).await.unwrap();
        drop(ctx);
        let mut next = tokio::time::timeout(limit, pool.acquire())
            .await
            .expect("the batch's connection")
            .unwrap();
        assert_eq!(pid(&mut next).await.unwrap(), mine);
    }

    /// A call refused because its context had ended is ctx.Err() as it is,
    /// also when the batch still holds the last call's connection: nothing
    /// was in flight, so there is no "timeout: ", and the connection is
    /// kept whole.
    #[tokio::test]
    async fn a_refused_call_is_not_one_in_flight() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let mut never = Cancel::never();
        let mut ctx = CallCtx::new(&pool, &mut never, Duration::from_secs(5));
        let pid = async |c: &mut PgConnection| {
            sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() + 0")
                .fetch_one(c)
                .await
        };
        let mine = ctx.call(pid).await.unwrap();
        ctx.deadline = tokio::time::Instant::now();
        assert_eq!(ctx.call(pid).await, Err(EXPIRED.to_string()));
        ctx.deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        assert_eq!(ctx.call(pid).await, Ok(mine));
        // One that is in flight has the prefix.
        ctx.deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let cut = ctx
            .call(async |c| sqlx::query("SELECT pg_sleep(20)").execute(c).await)
            .await;
        assert_eq!(cut.err(), Some(format!("timeout: {EXPIRED}")));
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

    /// The backend of the pool's one connection.
    pub(crate) async fn backend_of(pool: &PgPool) -> i32 {
        sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// The patch in vendor/sqlx-core: a connection with nothing under way is
    /// back in the pool the moment it is dropped, and any other is tested
    /// first: one whose statement failed, one whose transaction was dropped
    /// open and one that is gone.
    #[tokio::test]
    async fn only_a_settled_connection_goes_back_at_once() {
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let before = backend_of(&pool).await;
        assert_eq!(pool.num_idle(), 1);

        let mut conn = pool.acquire().await.unwrap();
        let failed = sqlx::query("SELECT 1/0").execute(&mut *conn).await;
        assert!(failed.is_err());
        drop(conn);
        assert_eq!(pool.num_idle(), 0, "the server has more to say");
        assert_eq!(backend_of(&pool).await, before);

        let mut conn = pool.acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("CREATE TEMP TABLE left_open (n int)")
            .execute(&mut *tx)
            .await
            .unwrap();
        drop(tx);
        drop(conn);
        assert_eq!(pool.num_idle(), 0, "the ROLLBACK is still to be sent");
        let left: Option<String> = sqlx::query_scalar("SELECT to_regclass('left_open')::text")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, None);
        assert_eq!(backend_of(&pool).await, before);

        let mut conn = pool.acquire().await.unwrap();
        let gone = sqlx::query("SELECT pg_terminate_backend(pg_backend_pid())");
        assert!(gone.execute(&mut *conn).await.is_err());
        drop(conn);
        assert_ne!(backend_of(&pool).await, before);
    }
}
