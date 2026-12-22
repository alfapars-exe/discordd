//! database/queue_wake.go: one dedicated LISTEN connection that wakes the
//! queue workers when migration 056's triggers NOTIFY hichat_queue_wake with
//! the queue table's name. A wake is only a hint: the workers keep their idle
//! poll, so a lost notification delays work but never strands it.

use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// QueueWakeChannel.
const CHANNEL: &str = "hichat_queue_wake";

/// QueueWaker: the subscribers of each queue table.
#[derive(Default, Clone)]
pub struct QueueWaker {
    subs: Arc<Mutex<HashMap<String, Vec<Arc<Notify>>>>>,
}

impl QueueWaker {
    /// Subscribe: `notify` is woken (coalescing) for each wake of `table`.
    pub fn subscribe(&self, table: &str, notify: Arc<Notify>) {
        self.lock()
            .entry(table.to_string())
            .or_default()
            .push(notify);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<Arc<Notify>>>> {
        self.subs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wake.
    pub fn wake(&self, table: &str) {
        for n in self.lock().get(table).into_iter().flatten() {
            n.notify_one();
        }
    }

    fn wake_all(&self) {
        for n in self.lock().values().flatten() {
            n.notify_one();
        }
    }

    /// Run: LISTEN until the connection fails, wake everything after every
    /// (re)connect (notifications sent while disconnected are lost), and
    /// reconnect with a backoff doubling from one second up to 32.
    /// The connection comes from its own one-connection pool with the main
    /// pool's options (TLS included), outside the main pool, as Go's
    /// QueueWakeConnector does.
    pub fn start(self, options: PgConnectOptions) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut backoff = Duration::from_secs(1);
            loop {
                if let Err(e) = self.listen(&options).await {
                    eprintln!(
                        "WARN boot queue wake listener disconnected; workers fall back to idle polling err={e}"
                    );
                    crate::logx::Rec::warn(
                        "boot",
                        "queue wake listener disconnected; workers fall back to idle polling",
                    )
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                }
                tokio::time::sleep(backoff).await;
                if backoff < Duration::from_secs(30) {
                    backoff *= 2;
                }
            }
        })
    }

    async fn listen(&self, options: &PgConnectOptions) -> Result<(), sqlx::Error> {
        let pool = crate::pgconn::validated(PgPoolOptions::new(), options)
            .max_connections(1)
            .acquire_timeout(crate::db::CONNECT_TIMEOUT)
            .connect_lazy_with(options.clone());
        let mut listener = PgListener::connect_with(&pool).await?;
        listener.listen(CHANNEL).await?;
        self.wake_all();
        loop {
            match listener.try_recv().await? {
                Some(n) => self.wake(n.payload()),
                // The connection was lost and sqlx has re-established it
                // (LISTEN included): what was sent meanwhile is lost.
                None => self.wake_all(),
            }
        }
    }
}
