//! main.go step 19, the start of the graceful stop: `signal.Notify(done,
//! os.Interrupt, syscall.SIGTERM)`.
//!
//! Which events that is:
//!
//! - **Unix**: SIGINT and SIGTERM. A container stop sends SIGTERM.
//! - **Windows**: Go's runtime turns the console control events into
//!   signals (runtime/os_windows.go ctrlHandler): CTRL_C_EVENT and
//!   CTRL_BREAK_EVENT are SIGINT, which os.Interrupt is; CTRL_CLOSE_EVENT,
//!   CTRL_LOGOFF_EVENT and CTRL_SHUTDOWN_EVENT are SIGTERM. For the last
//!   three the handler then never returns, because Windows ends the process
//!   as soon as it does; the server gets the time Windows allows (about five
//!   seconds for a closed console) to stop on its own. tokio's handler does
//!   the same while a listener for the event exists.
//!
//! A later event during the stop is not acted on in Go: the channel holds
//! one signal and nobody reads it again, and the handler stays registered,
//! so the default action (ending the process) never runs. The same holds
//! here for as long as the `Signals` value lives, so `main` keeps it until
//! the process exits: on Windows a dropped listener would hand the next
//! event to the default handler, which ends the process at once.

use std::io;

/// What arrived, by Go's name for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    /// os.Interrupt.
    Interrupt,
    /// syscall.SIGTERM.
    Terminate,
}

#[cfg(unix)]
pub struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    /// signal.Notify: from here on neither signal ends the process.
    pub fn install() -> io::Result<Signals> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Signals {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// `<-done`: the next signal.
    pub async fn recv(&mut self) -> Signal {
        tokio::select! {
            _ = self.interrupt.recv() => Signal::Interrupt,
            _ = self.terminate.recv() => Signal::Terminate,
        }
    }
}

#[cfg(windows)]
pub struct Signals {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    ctrl_close: tokio::signal::windows::CtrlClose,
    ctrl_logoff: tokio::signal::windows::CtrlLogoff,
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl Signals {
    /// signal.Notify: from here on none of the five console events ends the
    /// process by default.
    pub fn install() -> io::Result<Signals> {
        use tokio::signal::windows;
        Ok(Signals {
            ctrl_c: windows::ctrl_c()?,
            ctrl_break: windows::ctrl_break()?,
            ctrl_close: windows::ctrl_close()?,
            ctrl_logoff: windows::ctrl_logoff()?,
            ctrl_shutdown: windows::ctrl_shutdown()?,
        })
    }

    /// `<-done`: the next event, as the signal Go makes of it.
    pub async fn recv(&mut self) -> Signal {
        tokio::select! {
            _ = self.ctrl_c.recv() => Signal::Interrupt,
            _ = self.ctrl_break.recv() => Signal::Interrupt,
            _ = self.ctrl_close.recv() => Signal::Terminate,
            _ = self.ctrl_logoff.recv() => Signal::Terminate,
            _ = self.ctrl_shutdown.recv() => Signal::Terminate,
        }
    }
}

/// A Go context's cancellation as a worker sees it: the stop its owner
/// called. `never` is context.Background().
#[derive(Clone)]
pub struct Cancel(Option<tokio::sync::watch::Receiver<bool>>);

impl Cancel {
    pub fn never() -> Cancel {
        Cancel(None)
    }

    pub fn new(stopped: tokio::sync::watch::Receiver<bool>) -> Cancel {
        Cancel(Some(stopped))
    }

    /// ctx.Err() != nil.
    pub fn is_cancelled(&self) -> bool {
        self.0.as_ref().is_some_and(|stopped| *stopped.borrow())
    }

    /// <-ctx.Done().
    pub async fn cancelled(&mut self) {
        if let Some(stopped) = &mut self.0
            && stopped.wait_for(|s| *s).await.is_ok()
        {
            return;
        }
        std::future::pending::<()>().await;
    }

    /// One await under the context: None when the stop came first (the
    /// work is abandoned where it was).
    pub async fn alive<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            done = work => Some(done),
        }
    }
}

/// A background worker's task and the way Go's stop function ends it.
///
/// - `new`: the task is aborted at its current await and waited for. Used
///   for the workers whose Go loop writes no record when its context is
///   cancelled mid-batch (main.rs names the Go lines at each start), so
///   cutting the task short leaves the same trace.
/// - `cooperative`: the worker gets a `Cancel` (its context) and ends on
///   its own; stop cancels it and waits, as Go's `cancel(); <-done`. The
///   batch in flight fails through its normal error path, and the record
///   Go writes for it is written before stop returns.
/// - `cancel_only`: as `cooperative`, but stop does not wait, as Go's
///   `func() { once.Do(cancel) }` (email_delivery.go:311). Also for a loop
///   that looks at its stop only between rounds, as Go's
///   `func() { close(stop) }` (maintenance.go:227): the round in hand goes on.
pub struct Worker {
    task: Option<tokio::task::JoinHandle<()>>,
    cancel: Option<tokio::sync::watch::Sender<bool>>,
    wait: bool,
}

impl Worker {
    pub fn new(task: tokio::task::JoinHandle<()>) -> Worker {
        Worker {
            task: Some(task),
            cancel: None,
            wait: true,
        }
    }

    /// A worker started under a context of its own.
    pub fn cooperative(start: impl FnOnce(Cancel) -> tokio::task::JoinHandle<()>) -> Worker {
        let (cancel, stopped) = tokio::sync::watch::channel(false);
        Worker {
            task: Some(start(Cancel::new(stopped))),
            cancel: Some(cancel),
            wait: true,
        }
    }

    /// A worker whose stop only cancels its context.
    pub fn cancel_only(start: impl FnOnce(Cancel) -> tokio::task::JoinHandle<()>) -> Worker {
        Worker {
            wait: false,
            ..Worker::cooperative(start)
        }
    }

    /// The stop function `Start` returned.
    pub async fn stop(&mut self) {
        let Some(task) = self.task.take() else { return };
        match self.cancel.take() {
            None => {
                task.abort();
                let _ = task.await;
            }
            Some(cancel) => {
                cancel.send_replace(true);
                // The value stays `true` for the worker once the sender is
                // gone (watch keeps the last value).
                if self.wait {
                    let _ = task.await;
                }
            }
        }
    }
}

impl From<tokio::task::JoinHandle<()>> for Worker {
    fn from(task: tokio::task::JoinHandle<()>) -> Worker {
        Worker::new(task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn a_cancel_follows_its_stop() {
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let mut cancel = Cancel::new(stopped);
        assert!(!cancel.is_cancelled());
        assert_eq!(cancel.alive(async { 7 }).await, Some(7));
        let mut waiting = cancel.clone();
        let waiter = tokio::spawn(async move {
            waiting
                .alive(tokio::time::sleep(Duration::from_secs(30)))
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.send_replace(true);
        assert_eq!(waiter.await.unwrap(), None);
        assert!(cancel.is_cancelled());
        assert_eq!(cancel.alive(async { 7 }).await, None);
        // context.Background() is never done, and a stop that was dropped
        // without being called is not one.
        let mut never = Cancel::never();
        assert!(!never.is_cancelled());
        assert_eq!(never.alive(async { 1 }).await, Some(1));
        let (unused, stopped) = tokio::sync::watch::channel(false);
        drop(unused);
        assert_eq!(Cancel::new(stopped).alive(async { 2 }).await, Some(2));
    }

    #[tokio::test]
    async fn stopping_a_worker_cancels_it_and_waits() {
        let steps = Arc::new(AtomicUsize::new(0));
        let seen = steps.clone();
        let mut worker = Worker::new(tokio::spawn(async move {
            loop {
                seen.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
        tokio::time::sleep(Duration::from_millis(40)).await;
        worker.stop().await;
        let at_stop = steps.load(Ordering::SeqCst);
        assert!(at_stop > 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(steps.load(Ordering::SeqCst), at_stop, "no step after stop");
        // A second stop does nothing.
        worker.stop().await;
    }

    /// A cooperative worker sees its context end and finishes the step in
    /// hand (here: writes what Go would log) before stop returns.
    #[tokio::test]
    async fn a_cooperative_worker_finishes_its_record_before_stop_returns() {
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = records.clone();
        let mut worker = Worker::cooperative(|mut cancel| {
            tokio::spawn(async move {
                let cut = cancel
                    .alive(tokio::time::sleep(Duration::from_secs(30)))
                    .await
                    .is_none();
                if cut {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    seen.lock()
                        .unwrap()
                        .push("batch incomplete: context canceled");
                }
            })
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        worker.stop().await;
        assert_eq!(
            *records.lock().unwrap(),
            ["batch incomplete: context canceled"]
        );
        worker.stop().await;
    }

    /// A cancel-only worker: stop returns at once; the worker sees the
    /// cancel and ends on its own afterwards.
    #[tokio::test]
    async fn a_cancel_only_stop_does_not_wait() {
        let (ended, mut ended_rx) = tokio::sync::oneshot::channel();
        let mut worker = Worker::cancel_only(|mut cancel| {
            tokio::spawn(async move {
                cancel.cancelled().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                let _ = ended.send(());
            })
        });
        let began = std::time::Instant::now();
        worker.stop().await;
        assert!(began.elapsed() < Duration::from_millis(150));
        assert!(ended_rx.try_recv().is_err());
        tokio::time::timeout(Duration::from_secs(2), &mut ended_rx)
            .await
            .expect("ends on its own")
            .unwrap();
    }

    /// Both signals of `signal.Notify(done, os.Interrupt, syscall.SIGTERM)`
    /// reach `recv`, and a signal that arrives after the first one neither
    /// ends the process nor is lost to a later `recv`.
    /// Not run on Windows (no way to raise an event at one process from a
    /// test); contract/parity/shutdown.mjs covers Windows end to end.
    #[cfg(unix)]
    #[tokio::test]
    async fn both_unix_signals_are_received() {
        let mut signals = Signals::install().unwrap();
        let raise = |name: &str| {
            let status = std::process::Command::new("kill")
                .args([format!("-{name}"), std::process::id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        };
        raise("TERM");
        let got = tokio::time::timeout(Duration::from_secs(5), signals.recv()).await;
        assert_eq!(got, Ok(Signal::Terminate));
        raise("INT");
        let got = tokio::time::timeout(Duration::from_secs(5), signals.recv()).await;
        assert_eq!(got, Ok(Signal::Interrupt));
        // A second SIGTERM while nothing waits: the process lives on.
        raise("TERM");
        raise("TERM");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let got = tokio::time::timeout(Duration::from_secs(5), signals.recv()).await;
        assert_eq!(got, Ok(Signal::Terminate));
    }
}
