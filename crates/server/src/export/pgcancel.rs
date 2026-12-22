//! What Go's driver does to a statement whose context ends, for sqlx.
//!
//! Go: database/sql hands the context to pgx. When it ends while a
//! statement waits for the server, the connection's read deadline fires and
//! pgconn closes the connection in the background (`asyncClose`,
//! pgconn/pgconn.go:830-866 of pgx v5.12.0): a CancelRequest for that
//! backend on a new connection, then Terminate, then the socket, all within
//! fifteen seconds. On the server the statement ends at once with "canceling
//! statement due to user request"; its transaction is rolled back and its
//! locks are released.
//!
//! sqlx: a dropped query future sends nothing. The connection goes back to
//! the pool through a ping that first waits for the abandoned statement's
//! answer, so a statement blocked on a lock stays blocked, and keeps its
//! transaction's locks and its pool slot until the lock is granted.
//!
//! A `Session` is the connection of one bounded piece of work. The work
//! runs its statements on `conn()`; when its bound or its context ends
//! first, `abort` does to that connection what asyncClose does.
//!
//! One thing is not Go's. sqlx keeps the backend's cancel key to itself, so
//! the CancelRequest packet cannot be built here. `pg_cancel_backend(pid)`
//! on another pool connection has the server deliver the same signal to the
//! same backend (both end in SIGINT to it); the price is one
//! `SELECT pg_backend_pid()` when a session takes its connection.

use sqlx::pool::PoolConnection;
use sqlx::{Connection, PgConnection, PgPool, Postgres};
use std::time::Duration;

/// asyncClose's deadline for the cancel request and the close together.
const CLOSE_LIMIT: Duration = Duration::from_secs(15);

pub(crate) struct Session {
    pool: PgPool,
    conn: Option<PoolConnection<Postgres>>,
    /// The backend behind `conn`.
    pid: i32,
}

impl Session {
    pub(crate) fn new(pool: &PgPool) -> Session {
        Session {
            pool: pool.clone(),
            conn: None,
            pid: 0,
        }
    }

    /// The session's connection, taken from the pool at first use and kept
    /// until the session ends. A transaction begun on it and dropped
    /// unfinished rolls back with the next thing sent, as with any sqlx
    /// connection.
    pub(crate) async fn conn(&mut self) -> Result<&mut PgConnection, sqlx::Error> {
        if self.conn.is_none() {
            let mut conn = self.pool.acquire().await?;
            self.pid = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *conn)
                .await?;
            self.conn = Some(conn);
        }
        Ok(self.conn.as_mut().expect("taken above"))
    }

    /// The work was abandoned where it stood: whatever statement it left
    /// running is cancelled on the server and the connection is closed, in
    /// the background, as asyncClose does. Without a connection there is
    /// nothing to do.
    pub(crate) fn abort(mut self) {
        if let Some(conn) = self.conn.take() {
            tokio::spawn(close_cancelled(self.pool.clone(), conn, self.pid));
        }
    }
}

/// The end of a step that ran on `session`: `out` is None when the step was
/// dropped because its bound or its context ended first, and then the
/// session is aborted. Otherwise its connection goes back to the pool.
pub(crate) fn settle<T>(out: Option<T>, session: Session) -> Option<T> {
    if out.is_none() {
        session.abort();
    }
    out
}

async fn close_cancelled(pool: PgPool, mut conn: PoolConnection<Postgres>, pid: i32) {
    let _ = tokio::time::timeout(CLOSE_LIMIT, async {
        let _ = sqlx::query("SELECT pg_cancel_backend($1)")
            .bind(pid)
            .execute(&pool)
            .await;
        // Read what the cancelled statement and the queued ROLLBACK answer
        // before closing: a socket closed over unread data is reset, not
        // closed (pgx drains the connection for the same reason). The first
        // ping stops at the cancelled statement's error.
        for _ in 0..3 {
            if conn.ping().await.is_ok() {
                break;
            }
        }
    })
    .await;
    // Terminate, then the socket. The pool may open a replacement.
    let _ = conn.close().await;
}
