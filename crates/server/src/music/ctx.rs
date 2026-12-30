//! The caller's context.Context as the music work sees it: a cancel function
//! with its Done channel, and an optional deadline.

use super::lk::pump::CtxErr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// A context's cancel function and Done channel.
#[derive(Clone, Default)]
pub struct CancelToken {
    own: Arc<Flag>,
    parent: Option<Arc<Flag>>,
}

#[derive(Default)]
struct Flag(AtomicBool, Notify);

impl Flag {
    async fn raised(&self) {
        loop {
            let notified = self.1.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.0.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

impl CancelToken {
    /// context.WithCancel(parent): over with the parent, at once, and by
    /// itself. One level: `self` has no parent of its own.
    pub(super) fn child(&self) -> CancelToken {
        debug_assert!(self.parent.is_none());
        CancelToken {
            own: Arc::default(),
            parent: Some(self.own.clone()),
        }
    }
    pub fn cancel(&self) {
        self.own.0.store(true, Ordering::SeqCst);
        self.own.1.notify_waiters();
    }
    pub fn is_cancelled(&self) -> bool {
        let over = |f: &Flag| f.0.load(Ordering::SeqCst);
        over(&self.own) || self.parent.as_deref().is_some_and(over)
    }
    pub async fn cancelled(&self) {
        match &self.parent {
            None => self.own.raised().await,
            Some(parent) => tokio::select! {
                _ = self.own.raised() => {}
                _ = parent.raised() => {}
            },
        }
    }
}

/// The caller's context.Context as the music work sees it: cancellation
/// and an optional deadline. HTTP calls carry none of their own (a handler
/// runs to its end, web::detached); reconnect recovery carries Go's 12 s
/// (music_bot_service.go:1060).
#[derive(Clone, Default)]
pub struct CallerCtx {
    pub cancel: CancelToken,
    pub deadline: Option<tokio::time::Instant>,
}

impl CallerCtx {
    /// context.WithTimeout(context.Background(), d).
    pub fn with_timeout(d: Duration) -> CallerCtx {
        CallerCtx {
            cancel: CancelToken::default(),
            deadline: Some(tokio::time::Instant::now() + d),
        }
    }

    /// context.WithTimeout(ctx, d).
    pub(super) fn within(&self, d: Duration) -> CallerCtx {
        let end = tokio::time::Instant::now() + d;
        CallerCtx {
            cancel: self.cancel.clone(),
            deadline: Some(self.deadline.map_or(end, |have| have.min(end))),
        }
    }

    /// ctx.Err(): None while the context is live.
    pub fn err(&self) -> Option<CtxErr> {
        if self.cancel.is_cancelled() {
            Some(CtxErr::Canceled)
        } else if self
            .deadline
            .is_some_and(|d| tokio::time::Instant::now() >= d)
        {
            Some(CtxErr::DeadlineExceeded)
        } else {
            None
        }
    }

    /// <-ctx.Done(), then ctx.Err().
    pub async fn done(&self) -> CtxErr {
        let deadline = async {
            match self.deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = self.cancel.cancelled() => CtxErr::Canceled,
            _ = deadline => CtxErr::DeadlineExceeded,
        }
    }

    /// beginMusicWork's context (music_worker_lifecycle.go:11-23):
    /// context.WithCancel(parent) cancelled as well when `owner` (the music
    /// lifetime, ended by StopAll) ends. The guard stops the forwarding.
    pub(super) fn child_of(&self, owner: &CancelToken) -> (CallerCtx, ForwardGuard) {
        let child = CallerCtx {
            cancel: CancelToken::default(),
            deadline: self.deadline,
        };
        let (parent, owner, to) = (self.cancel.clone(), owner.clone(), child.cancel.clone());
        let forward = tokio::spawn(async move {
            tokio::select! {
                _ = parent.cancelled() => {}
                _ = owner.cancelled() => {}
            }
            to.cancel();
        });
        (child, ForwardGuard(forward.abort_handle()))
    }
}

/// context.AfterFunc's stop: the forwarding task of [`CallerCtx::child_of`].
pub(super) struct ForwardGuard(tokio::task::AbortHandle);

impl Drop for ForwardGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::CancelToken;
    use std::time::Duration;

    #[tokio::test]
    async fn a_child_ends_with_its_parent_and_alone() {
        let parent = CancelToken::default();
        let (a, b) = (parent.child(), parent.child());
        a.cancel();
        assert!(a.is_cancelled() && !b.is_cancelled() && !parent.is_cancelled());
        a.cancelled().await;
        let waiting = {
            let b = b.clone();
            tokio::spawn(async move { b.cancelled().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        parent.cancel();
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the parent's end must reach the child")
            .unwrap();
        assert!(b.is_cancelled() && parent.child().is_cancelled());
    }
}
