//! services.MusicRequesterRetirementObserver: what the auth service calls
//! once an identity is retired (DeleteAccount, RemoveApplication), after the
//! retirement committed and the identity's sessions, sockets and voice were
//! revoked (`account::after_bound_session_revocation`, which waits for the
//! voice session to end). Go wires the music bot service in as the observer
//! (account_security_wiring.go: `WithAccountAnonymization(repo,
//! deps.MusicRetirement)`); main.rs does the same here.
//!
//! The stored queues are rewritten inside the retirement transaction
//! (anonymize.rs, anonymizeMusicRequesterTx). The observer does the rest of
//! AnonymizeMusicRequester: the copies the running server holds (live bots
//! and the paused queues loaded at startup) and a fresh `music_bot_state`
//! for each channel that showed the retired name.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;

type Observer = Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

static OBSERVER: OnceLock<Observer> = OnceLock::new();

/// Installs the observer (once, at startup).
pub fn set_observer(observer: Observer) {
    let _ = OBSERVER.set(observer);
}

/// `s.musicRequesterRetirement.AnonymizeMusicRequester(id)`: a no-op without
/// an observer, as Go's nil check. The request waits for it, as Go's does
/// (for at most the observer's own time limits, music/service.rs). It works
/// on context.Background() in Go, so nothing a client does stops it: the
/// handlers that call this run in their own task (web::gate), and the
/// observer is a task of its own besides, for any other caller.
pub async fn anonymize_music_requester(id: &str) {
    let Some(observer) = OBSERVER.get() else {
        return;
    };
    let _ = tokio::spawn(observer(id.to_owned())).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// One test owns the process-wide observer: without one the call is a
    /// no-op; with one it runs to completion with the retired id, even when
    /// the caller is dropped mid-wait.
    #[tokio::test]
    async fn observer_runs_with_the_id_and_survives_the_caller() {
        anonymize_music_requester("nobody-listens").await;

        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let started_tx = Arc::new(Mutex::new(Some(started_tx)));
        let gate = Arc::new(tokio::sync::Notify::new());
        let (s, g, st) = (seen.clone(), gate.clone(), started_tx.clone());
        set_observer(Box::new(move |id| {
            let (s, g, st) = (s.clone(), g.clone(), st.clone());
            Box::pin(async move {
                if id == "slow" {
                    if let Some(tx) = st.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    g.notified().await;
                }
                s.lock().unwrap().push(id);
            })
        }));

        anonymize_music_requester("u1").await;
        assert_eq!(*seen.lock().unwrap(), ["u1"]);

        // The caller goes away while the observer is still working.
        let caller = tokio::spawn(async { anonymize_music_requester("slow").await });
        started_rx.await.unwrap();
        caller.abort();
        let _ = caller.await;
        gate.notify_one();
        for _ in 0..200 {
            if seen.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(*seen.lock().unwrap(), ["u1", "slow"]);
    }
}
