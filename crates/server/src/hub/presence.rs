//! init_callbacks.go's presence callbacks and presence_debounce.go.
//!
//! The online-friend inbox notification that follows a visible online
//! transition is `notifications::online_friends`; these callbacks only tell
//! it when (after the status is persisted and broadcast).

use super::{Frame, HUB, pool, presence_json, publish};
use crate::notifications::online_friends;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// presenceOfflineGrace.
const OFFLINE_GRACE: Duration = Duration::from_secs(8);

/// services.BroadcastContext: every callback's database work is bounded.
const BROADCAST_TIMEOUT: Duration = Duration::from_secs(5);

/// presenceOfflineDebouncer: one pending offline transition per user, and a
/// generation that every schedule and cancel bumps.
#[derive(Default)]
pub(super) struct Debouncer {
    inner: Mutex<DebounceState>,
}

#[derive(Default)]
struct DebounceState {
    timers: HashMap<String, tokio::task::AbortHandle>,
    gens: HashMap<String, u64>,
    /// stopAll ran: nothing is scheduled or cancelled any more.
    stopped: bool,
}

impl Debouncer {
    fn lock(&self) -> std::sync::MutexGuard<'_, DebounceState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// schedule: replaces a pending timer for the user.
    fn schedule(&'static self, user: &str) {
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        if let Some(t) = st.timers.remove(user) {
            t.abort();
        }
        let gen_ = {
            let g = st.gens.entry(user.to_string()).or_default();
            *g += 1;
            *g
        };
        let owned = user.to_string();
        let task = tokio::spawn(async move {
            tokio::time::sleep(OFFLINE_GRACE).await;
            {
                let mut st = self.lock();
                if st.stopped || st.gens.get(&owned).copied() != Some(gen_) {
                    return;
                }
                st.timers.remove(&owned);
            }
            offline_transition(&owned, gen_).await;
        });
        st.timers.insert(user.to_string(), task.abort_handle());
    }

    fn current(&self, user: &str, gen_: u64) -> bool {
        let st = self.lock();
        !st.stopped && st.gens.get(user).copied() == Some(gen_)
    }

    /// stopAll: closes the debouncer for good and cancels every pending
    /// offline transition. A transition already under way stops at its next
    /// `current` check.
    pub(super) fn stop_all(&self) {
        let mut st = self.lock();
        st.stopped = true;
        for (_, timer) in st.timers.drain() {
            timer.abort();
        }
    }

    /// cancel: whether a timer was pending.
    fn cancel(&self, user: &str) -> bool {
        let mut st = self.lock();
        if st.stopped {
            return false;
        }
        *st.gens.entry(user.to_string()).or_default() += 1;
        match st.timers.remove(user) {
            Some(t) => {
                t.abort();
                true
            }
            None => false,
        }
    }
}

fn broadcast_presence(user: &str, status: &str, is_auto: bool) {
    publish::to_all(Frame {
        op: "presence_update",
        data: &presence_json(user, status, is_auto),
        ..Frame::default()
    });
}

async fn user_statuses(pool: &PgPool, user: &str) -> Result<Option<String>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    Ok(crate::auth::repo::user_by_id(&mut conn, user)
        .await?
        .map(|u| u.pref_status))
}

/// containsPresenceUser(hub.GetVisibleOnlineUserIDs(), user): whether the
/// user is a key of the client map and not invisible, the set that list is
/// made of, looked up without copying and sorting every online user under
/// the hub's lock. Unlike `publish::is_visible_online` (IsVisibleOnline),
/// a hub that is shutting down still lists its users here, as Go's list
/// does.
fn visibly_online(user: &str) -> bool {
    let st = super::lock();
    st.clients.contains_key(user) && !st.invisible.contains(user)
}

/// userRepo.UpdateStatus: Ok(false) is pkg.ErrNotFound (no row changed).
async fn update_status(pool: &PgPool, user: &str, status: &str) -> Result<bool, sqlx::Error> {
    let sql = if status == "offline" {
        "UPDATE users SET status = $1, last_seen_at = CURRENT_TIMESTAMP WHERE id = $2"
    } else {
        "UPDATE users SET status = $1 WHERE id = $2 AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=users.id AND disabled_at IS NOT NULL)"
    };
    let done = sqlx::query(sql)
        .bind(status)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// userRepo.UpdateManualPresence.
async fn update_manual_presence(
    pool: &PgPool,
    user: &str,
    status: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE users SET status = $1, pref_status = $2, \
         last_seen_at = CASE WHEN $3 = 'offline' THEN CURRENT_TIMESTAMP ELSE last_seen_at END \
         WHERE id = $4 AND deleted_at IS NULL \
         AND ($5 = 'offline' OR NOT EXISTS (SELECT 1 FROM account_lifecycle WHERE user_id = users.id AND disabled_at IS NOT NULL))",
    )
    .bind(status)
    .bind(status)
    .bind(status)
    .bind(user)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// userFirstConnectCallback.
pub(super) async fn first_connect(user: String, _status: String) {
    // A first connection inside the offline grace is a reconnect: the
    // pending offline transition is dropped and friends are not told again.
    let was_reconnect = HUB.debouncer.cancel(&user);
    let Some(pool) = pool() else { return };
    // true once a visible status was persisted and broadcast; the status
    // is kept for the closing line.
    let mut announced: Option<String> = None;
    let run = async {
        let pref = match user_statuses(&pool, &user).await {
            Ok(Some(p)) => p,
            other => {
                eprintln!(
                    "ERROR server failed to get user for first-connect presence area=presence user_id={user}"
                );
                let err = match &other {
                    Err(e) => crate::logx::db_err_text(e),
                    _ => "not found".to_string(),
                };
                crate::logx::Rec::error("server", "failed to get user for first-connect presence")
                    .str("area", "presence")
                    .str("user_id", &user)
                    .err("err", &err)
                    .forward();
                return false;
            }
        };
        let target = if pref.is_empty() {
            "online".to_string()
        } else {
            pref
        };
        if target == "offline" {
            broadcast_presence(&user, "offline", false);
            // init_callbacks.go:175.
            eprintln!(
                "INFO server user connected as invisible (pref_status=offline) area=presence user_id={user}"
            );
            return false;
        }
        match update_status(&pool, &user, &target).await {
            Ok(true) => {}
            other => {
                eprintln!(
                    "ERROR server failed to update status on first connect area=presence user_id={user}"
                );
                let err = match &other {
                    Err(e) => crate::logx::db_err_text(e),
                    _ => "not found".to_string(),
                };
                crate::logx::Rec::error("server", "failed to update status on first connect")
                    .str("area", "presence")
                    .str("user_id", &user)
                    .err("err", &err)
                    .forward();
                return false;
            }
        }
        broadcast_presence(&user, &target, false);
        announced.replace(target);
        true
    };
    let visible = tokio::time::timeout(BROADCAST_TIMEOUT, run)
        .await
        .unwrap_or(false);
    if visible && !was_reconnect && visibly_online(&user) {
        online_friends::notify_online_presence(&pool, &user, visibly_online).await;
    }
    // init_callbacks.go:199, after the notifier.
    if let Some(status) = announced {
        eprintln!(
            "INFO server user connected with status from pref_status area=presence user_id={user} status={status}"
        );
    }
}

/// userFullyDisconnectedCallback: the debounced offline transition, a
/// stream that ends with its socket (the voice session itself stays until
/// voice_leave or the orphan sweep), and the user's P2P call, which ends
/// with the signalling connection.
pub(super) async fn fully_disconnected(user: String) {
    HUB.debouncer.schedule(&user);
    if let Some(v) = crate::voice::get()
        && v.user_state(&user).is_some_and(|s| s.is_streaming)
        && let Err(e) = v.update_state(&user, None, None, Some(false)).await
    {
        eprintln!(
            "ERROR ws.hub failed to clear streaming on disconnect area=voice user_id={user} err={:?}",
            e.message()
        );
        crate::logx::Rec::error("server", "failed to clear streaming on disconnect")
            .str("area", "voice")
            .str("user_id", &user)
            .err("err", &e.message())
            .forward();
    }
    crate::p2p::handle_disconnect(&user).await;
}

/// offlinePresenceTransition.
async fn offline_transition(user: &str, gen_: u64) {
    if publish::online_user_ids().iter().any(|u| u == user) {
        return;
    }
    if !HUB.debouncer.current(user, gen_) {
        return;
    }
    let Some(pool) = pool() else { return };
    let persisted = matches!(
        tokio::time::timeout(BROADCAST_TIMEOUT, update_status(&pool, user, "offline")).await,
        Ok(Ok(true))
    );
    if !HUB.debouncer.current(user, gen_) {
        let _ = tokio::time::timeout(BROADCAST_TIMEOUT, update_status(&pool, user, "online")).await;
        return;
    }
    // A persisted offline status ends the online-friend epoch: the next
    // visible connection notifies friends again.
    if persisted {
        online_friends::observe_offline(user).await;
    }
    broadcast_presence(user, "offline", false);
}

/// presenceUpdateCallback (manual updates and the automatic aggregate of a
/// tab connecting, disconnecting or going idle).
pub(super) async fn manual_update(user: String, status: String, is_auto: bool) {
    let was_invisible = publish::is_invisible(&user);
    if is_auto && was_invisible && status != "offline" {
        return;
    }
    let Some(pool) = pool() else { return };
    let persisted = tokio::time::timeout(BROADCAST_TIMEOUT, async {
        if is_auto {
            match user_statuses(&pool, &user).await {
                Ok(Some(p)) if p.is_empty() || p == "online" => {}
                Ok(Some(_)) => return false,
                other => {
                    eprintln!(
                        "ERROR server failed to load preferred status for auto presence area=presence user_id={user}"
                    );
                    let err = match &other {
                        Err(e) => crate::logx::db_err_text(e),
                        _ => "not found".to_string(),
                    };
                    crate::logx::Rec::error(
                        "server",
                        "failed to load preferred status for auto presence",
                    )
                    .str("area", "presence")
                    .str("user_id", &user)
                    .err("err", &err)
                    .forward();
                    return false;
                }
            }
            matches!(update_status(&pool, &user, &status).await, Ok(true))
        } else {
            matches!(update_manual_presence(&pool, &user, &status).await, Ok(true))
        }
    })
    .await
    .unwrap_or(false);
    if !persisted {
        return;
    }
    if !is_auto && !super::commit_presence_visibility(&user, &status) {
        return;
    }
    broadcast_presence(&user, &status, is_auto);
    // notifyManualPresenceUpdate: only manual changes, after the commit and
    // the broadcast. Going invisible ends the epoch; any visible status
    // (online, idle or dnd) notifies friends not yet told in this epoch.
    if !is_auto {
        if status == "offline" {
            online_friends::observe_offline(&user).await;
        } else if visibly_online(&user) {
            online_friends::notify_online_presence(&pool, &user, visibly_online).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// presenceOfflineDebouncer.stopAll: pending transitions are dropped,
    /// and schedule, cancel and current are dead afterwards.
    #[tokio::test]
    async fn stop_all_drops_pending_transitions_for_good() {
        let d: &'static Debouncer = Box::leak(Box::new(Debouncer::default()));
        d.schedule("u1");
        d.schedule("u2");
        assert_eq!(d.lock().timers.len(), 2);
        assert!(d.current("u1", 1));
        // A reconnect cancels one of them.
        assert!(d.cancel("u2"));
        assert!(!d.cancel("u2"));
        let pending = d.lock().timers["u1"].clone();
        d.stop_all();
        assert!(d.lock().timers.is_empty());
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            pending.is_finished(),
            "the pending transition was cancelled"
        );
        // Stopped for good.
        assert!(!d.current("u1", 1));
        d.schedule("u3");
        assert!(d.lock().timers.is_empty());
        assert!(!d.cancel("u1"));
        assert_eq!(
            d.lock().gens.get("u1"),
            Some(&1),
            "cancel after the stop changes nothing"
        );
    }
}
