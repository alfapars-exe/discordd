//! auth_session_touch_writer.go: a session's last-active time is written off
//! the request's path, so a session row somebody else has locked does not
//! hold the request up. One worker, one pending touch per session, at most
//! 1024 sessions waiting, five seconds per write.

use crate::export::pgcancel::CallCtx;
use crate::logx::{Rec, Sev};
use crate::shutdown::Cancel;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// authSessionTouchQueueSize.
const QUEUE: usize = 1024;
/// authSessionTouchBudget: one write, and the whole stop.
const BUDGET: Duration = Duration::from_secs(5);

struct State {
    /// None once the writer is stopping.
    queue: Option<mpsc::Sender<String>>,
    /// By session: the user and the time.
    pending: HashMap<String, (String, i64)>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    state: Mutex<State>,
    dropped: AtomicU64,
    cancel: watch::Sender<bool>,
}

struct Writer(Arc<Shared>);

static WRITER: OnceLock<Writer> = OnceLock::new();

/// newAuthSessionTouchWriter, once per process.
pub fn start(pool: PgPool) {
    WRITER.get_or_init(|| Writer::new(pool));
}

/// Takes the touch off the caller's path. False only without a writer: a full
/// queue or a stop loses the write, but the activity was still seen.
pub fn schedule(user: &str, session: &str, at: i64) -> bool {
    let writer = WRITER.get();
    if let Some(w) = writer {
        w.enqueue(user, session, at);
    }
    writer.is_some()
}

/// The queued touches are written within five seconds; past them the write in
/// flight is cancelled and the rest dropped.
pub async fn stop() {
    if let Some(w) = WRITER.get() {
        w.stop().await;
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn report_dropped(&self) {
        let count = self.dropped.swap(0, Ordering::SeqCst);
        if count > 0 {
            Rec::info("auth-session", "auth session touches dropped")
                .str("area", "auth")
                .raw("count", count)
                .log();
        }
    }

    async fn write(&self, pool: &PgPool, cancel: &mut Cancel, session: &str) {
        let Some((user, at)) = self.state().pending.remove(session) else {
            return;
        };
        let done = CallCtx::new(pool, cancel, BUDGET)
            .call(async |c| super::repo::touch_session(c, &user, session, at).await)
            .await;
        if let Err(e) = done {
            Rec::new(
                Sev::Debug,
                "auth-session",
                "failed to update session activity",
            )
            .str("area", "auth")
            .str("user_id", &user)
            .err("err", &e)
            .log();
        }
    }

    async fn run(self: Arc<Self>, pool: PgPool, mut queue: mpsc::Receiver<String>) {
        let mut cancel = Cancel::new(self.cancel.subscribe());
        let minute = Duration::from_secs(60);
        let mut report = tokio::time::interval_at(tokio::time::Instant::now() + minute, minute);
        loop {
            let session = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                _ = report.tick() => {
                    self.report_dropped();
                    continue;
                }
                session = queue.recv() => session,
            };
            // None: the stop closed the queue and it is empty.
            let Some(session) = session else { break };
            self.write(&pool, &mut cancel, &session).await;
        }
        self.dropped.fetch_add(queue.len() as u64, Ordering::SeqCst);
        self.report_dropped();
    }
}

impl Writer {
    fn new(pool: PgPool) -> Writer {
        let (tx, rx) = mpsc::channel(QUEUE);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: Some(tx),
                pending: HashMap::new(),
                worker: None,
            }),
            dropped: AtomicU64::new(0),
            cancel: watch::Sender::new(false),
        });
        let worker = tokio::spawn(shared.clone().run(pool, rx));
        shared.state().worker = Some(worker);
        Writer(shared)
    }

    /// Never blocks. A session already waiting keeps its place and only
    /// advances its time.
    fn enqueue(&self, user: &str, session: &str, at: i64) {
        let mut state = self.0.state();
        let State { queue, pending, .. } = &mut *state;
        let Some(queue) = queue else { return };
        if let Some((_, waiting)) = pending.get_mut(session) {
            *waiting = at.max(*waiting);
        } else if queue.try_send(session.to_string()).is_ok() {
            pending.insert(session.to_string(), (user.to_string(), at));
        } else {
            self.0.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn stop(&self) {
        let worker = {
            let mut state = self.0.state();
            state.queue = None;
            state.worker.take()
        };
        let Some(mut worker) = worker else { return };
        if tokio::time::timeout(BUDGET, &mut worker).await.is_err() {
            self.0.cancel.send_replace(true);
            let _ = worker.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database that never answers holds neither the caller nor, past its
    /// budget, the stop; a session waits once, with its latest time.
    #[tokio::test]
    async fn a_silent_database_holds_nobody_up() {
        let pool = crate::db::tests::silent_postgres(false).await;
        drop(pool.acquire().await.unwrap());
        let writer = Writer::new(pool);
        for (session, at) in [("a", 1), ("b", 3), ("b", 2), ("c", 4)] {
            writer.enqueue("u", session, at);
        }
        assert_eq!(writer.0.state().pending["b"].1, 3);
        assert_eq!(writer.0.state().pending.len(), 3);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(writer.0.state().pending.len(), 2, "one is being written");
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        tokio::time::timeout(BUDGET * 4, writer.stop())
            .await
            .expect("bounded");
        assert!(start.elapsed() <= BUDGET + Duration::from_secs(1));
        writer.enqueue("u", "late", 5);
        assert!(!writer.0.state().pending.contains_key("late"));
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts() {
        let pool = crate::db::tests::silent_postgres(false).await;
        let writer = Writer::new(pool);
        // No await: the worker has not run yet.
        for i in 0..QUEUE + 2 {
            writer.enqueue("u", &i.to_string(), 1);
        }
        assert_eq!(writer.0.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(writer.0.state().pending.len(), QUEUE);
    }
}
