//! One bounded quit. Port of electron/application-shutdown.ts: a second quit
//! request while the first is cleaning up changes nothing, and neither a
//! failed nor a hung owner can keep the process alive.
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

pub const LIMIT: Duration = Duration::from_secs(5);

const IDLE: u8 = 0;
const WAITING: u8 = 1;
const FINISHED: u8 = 2;

#[derive(Default)]
pub struct Shutdown(AtomicU8);

pub type Stop = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

impl Shutdown {
    /// True for the one caller that must run the cleanup.
    pub fn begin(&self) -> bool {
        self.0
            .compare_exchange(IDLE, WAITING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Whether closing means leaving, not hiding in the tray.
    pub fn quitting(&self) -> bool {
        self.0.load(Ordering::SeqCst) != IDLE
    }

    pub fn finished(&self) -> bool {
        self.0.load(Ordering::SeqCst) == FINISHED
    }

    /// Runs every owner at once and returns when all are done or time is up.
    pub async fn clean_up(&self, owners: Vec<(&'static str, Stop)>, report: impl Fn(&str, &str)) {
        let mut pending: BTreeSet<&str> = owners.iter().map(|(name, _)| *name).collect();
        let mut running = tokio::task::JoinSet::new();
        for (name, stop) in owners {
            // A panicking owner must still be named in the report.
            running.spawn(async move { (name, tokio::spawn(stop).await) });
        }
        let all = async {
            while let Some(done) = running.join_next().await {
                let Ok((name, result)) = done else { continue };
                pending.remove(name);
                if !matches!(result, Ok(Ok(()))) {
                    report(name, "failed");
                }
            }
        };
        if tokio::time::timeout(LIMIT, all).await.is_err() {
            for name in pending {
                report(name, "timeout");
            }
        }
    }

    /// The process may end. Until then the end of the last window does not end
    /// it: a waiting update still has to be started.
    pub fn finish(&self) {
        self.0.store(FINISHED, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    async fn run(owners: Vec<(&'static str, Stop)>) -> Vec<String> {
        let shutdown = Shutdown::default();
        let reports = Mutex::new(Vec::new());
        assert!(shutdown.begin());
        shutdown
            .clean_up(owners, |name, reason| {
                reports
                    .lock()
                    .expect("lock")
                    .push(format!("{name} {reason}"));
            })
            .await;
        reports.into_inner().expect("lock")
    }

    #[tokio::test]
    async fn a_repeated_quit_does_not_start_a_second_cleanup() {
        let shutdown = Shutdown::default();
        assert!(!shutdown.quitting());
        assert!(shutdown.begin());
        assert!(shutdown.quitting() && !shutdown.finished());
        assert!(!shutdown.begin());
        shutdown.clean_up(Vec::new(), |_, _| {}).await;
        assert!(
            !shutdown.finished(),
            "an update may still have to be started"
        );
        shutdown.finish();
        assert!(shutdown.finished());
        assert!(!shutdown.begin());
    }

    #[tokio::test]
    async fn failures_are_reported_and_skip_nobody() {
        let (sent, mut stopped) = tokio::sync::mpsc::unbounded_channel();
        let owners: Vec<(&'static str, Stop)> = vec![
            ("bad", Box::pin(async { Err("no".into()) })),
            (
                "panics",
                Box::pin(async { panic!("expected in this test") }),
            ),
            (
                "good",
                Box::pin(async move { sent.send(()).map_err(|e| e.to_string()) }),
            ),
        ];
        let mut reports = run(owners).await;
        reports.sort();
        assert_eq!(reports, ["bad failed", "panics failed"]);
        assert!(stopped.try_recv().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_names_only_the_owner_that_hangs() {
        let started = tokio::time::Instant::now();
        let owners: Vec<(&'static str, Stop)> = vec![
            ("done", Box::pin(async { Ok(()) })),
            ("hangs", Box::pin(std::future::pending())),
        ];
        let reports = run(owners).await;
        assert_eq!(reports, ["hangs timeout"]);
        assert_eq!(started.elapsed(), LIMIT);
    }
}
