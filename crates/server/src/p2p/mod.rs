//! services/p2p_call_service.go and p2p_callback_wiring.go: one-to-one
//! calls between friends, signalled over the WebSocket.
//!
//! Nothing is stored: a call lives in memory from `p2p_call_initiate` until
//! it is declined, ended, timed out or one party's last connection closes,
//! and is gone after a restart. The only database effects are the lookups
//! of initiate (the friendship, both users), the missed-call e-mail job of
//! a ring that nobody answered, and the log rows.
//!
//! Each op runs in the acting user's ordered hub callbacks (inbound.rs), as
//! Go's dispatchOwnedCallback orders them; the state below is shared by all
//! users and guarded by one lock that is never held across a broadcast or a
//! query.

pub mod signal;

use crate::admin::applog::{AppLog, Level};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::hub::{Frame, publish};
use signal::Signal;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// p2pRingTimeout.
const RING_TIMEOUT: Duration = Duration::from_secs(30);

/// What initCommunicationServices hands the service.
struct Deps {
    pool: PgPool,
    app_log: AppLog,
}

static DEPS: OnceLock<Deps> = OnceLock::new();
static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

/// NewP2PCallService (main.go, through initCommunicationServices).
pub fn init(pool: PgPool, app_log: AppLog) {
    let _ = DEPS.set(Deps { pool, app_log });
}

fn lock() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- state

/// models.P2PCall.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Call {
    id: String,
    caller: String,
    receiver: String,
    call_type: String,
    /// models.P2PCallStatusActive; a call that is not active is ringing.
    active: bool,
    /// Nanoseconds since the epoch (time.Now().UTC()).
    created_at: i128,
}

impl Call {
    fn other(&self, user: &str) -> &str {
        if self.caller == user {
            &self.receiver
        } else {
            &self.caller
        }
    }
}

/// p2pSignalRevision: a peer's last v1 description.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Revision {
    revision: u64,
    description_id: String,
    pending_offer: String,
}

/// Why InitiateCall could not reserve the two parties.
#[derive(Debug, PartialEq, Eq)]
enum Busy {
    Caller,
    Receiver,
}

/// What p2pCallService.mu guards.
#[derive(Default)]
struct State {
    /// activeCalls: call id -> call.
    calls: HashMap<String, Call>,
    /// userCalls: user id -> call id, for both parties from the first ring.
    user_calls: HashMap<String, String>,
    /// signals: call id -> user id -> revision.
    signals: HashMap<String, HashMap<String, Revision>>,
    /// timers: the ring deadline of each ringing call.
    timers: HashMap<String, tokio::task::AbortHandle>,
}

fn err(sentinel: Sentinel, detail: &str) -> GoError {
    GoError::new(sentinel, detail)
}

impl State {
    /// stopCallTimerLocked.
    fn stop_timer(&mut self, call_id: &str) {
        if let Some(timer) = self.timers.remove(call_id) {
            timer.abort();
        }
    }

    /// Every terminal transition but the timeout: the call, its revisions,
    /// its timer and both reservations go.
    fn remove(&mut self, call_id: &str) -> Option<Call> {
        let call = self.calls.remove(call_id)?;
        self.signals.remove(call_id);
        self.stop_timer(call_id);
        self.user_calls.remove(&call.caller);
        self.user_calls.remove(&call.receiver);
        Some(call)
    }

    /// InitiateCall's reservation: one call per user, from the first ring.
    fn reserve(
        &mut self,
        id: &str,
        caller: &str,
        receiver: &str,
        call_type: &str,
        now: i128,
    ) -> Result<Call, Busy> {
        if self.user_calls.contains_key(caller) {
            return Err(Busy::Caller);
        }
        if self.user_calls.contains_key(receiver) {
            return Err(Busy::Receiver);
        }
        let call = Call {
            id: id.to_string(),
            caller: caller.to_string(),
            receiver: receiver.to_string(),
            call_type: call_type.to_string(),
            active: false,
            created_at: now,
        };
        self.calls.insert(call.id.clone(), call.clone());
        self.user_calls.insert(call.caller.clone(), call.id.clone());
        self.user_calls
            .insert(call.receiver.clone(), call.id.clone());
        Ok(call)
    }

    /// AcceptCall: the caller's id.
    fn accept(&mut self, user: &str, call_id: &str) -> Result<String, GoError> {
        let Some(call) = self.calls.get_mut(call_id) else {
            return Err(err(Sentinel::NotFound, "call not found"));
        };
        if call.receiver != user {
            return Err(err(Sentinel::Forbidden, "only receiver can accept"));
        }
        if call.active {
            return Err(err(Sentinel::BadRequest, "call is not ringing"));
        }
        call.active = true;
        let caller = call.caller.clone();
        self.user_calls
            .insert(user.to_string(), call_id.to_string());
        self.stop_timer(call_id);
        Ok(caller)
    }

    /// DeclineCall (the receiver declines, the caller cancels): the other
    /// party's id.
    fn decline(&mut self, user: &str, call_id: &str) -> Result<String, GoError> {
        let Some(call) = self.calls.get(call_id) else {
            return Err(err(Sentinel::NotFound, "call not found"));
        };
        if call.caller != user && call.receiver != user {
            return Err(err(Sentinel::Forbidden, "not part of this call"));
        }
        if call.active {
            return Err(err(Sentinel::BadRequest, "call is not ringing"));
        }
        let other = call.other(user).to_string();
        self.remove(call_id);
        Ok(other)
    }

    /// EndCall: the call id and the other party's id. An empty `expected`
    /// ends whatever call the user is in.
    fn end(&mut self, user: &str, expected: &str) -> Result<(String, String), GoError> {
        let Some(call_id) = self.user_calls.get(user).cloned() else {
            return Err(err(Sentinel::BadRequest, "not in a call"));
        };
        if !expected.is_empty() && call_id != expected {
            return Err(err(Sentinel::NotFound, "call not found"));
        }
        let Some(call) = self.remove(&call_id) else {
            return Err(err(Sentinel::NotFound, "call not found"));
        };
        Ok((call_id, call.other(user).to_string()))
    }

    /// RelaySignal's checks under the lock: membership of an active call
    /// and, for v1 descriptions, the revision and answer relations. The
    /// other party's id.
    fn relay(&mut self, sender: &str, s: &Signal) -> Result<String, GoError> {
        let call_id = s.call_id.as_str();
        let Some(call) = self.calls.get(call_id) else {
            return Err(err(Sentinel::NotFound, "call not found"));
        };
        let holds = |user: &str| self.user_calls.get(user).is_some_and(|c| c == call_id);
        if !call.active
            || (call.caller != sender && call.receiver != sender)
            || !holds(sender)
            || !holds(&call.caller)
            || !holds(&call.receiver)
        {
            return Err(err(Sentinel::Forbidden, "not an active call participant"));
        }
        let other = call.other(sender).to_string();
        if s.media_protocol == 1 {
            let peers = self.signals.get(call_id);
            let get = |user: &str| peers.and_then(|p| p.get(user)).cloned().unwrap_or_default();
            let (mut prior, mut theirs) = (get(sender), get(&other));
            if s.description_revision <= prior.revision
                || s.description_id == prior.description_id
                || s.description_id == theirs.description_id
            {
                return Err(err(Sentinel::Conflict, "stale description"));
            }
            // An answer consumes the peer's pending offer, and only that.
            let answer = s.kind == "answer";
            if answer {
                if theirs.pending_offer.is_empty()
                    || theirs.pending_offer != s.reply_to_description_id
                {
                    return Err(err(Sentinel::Conflict, "unrelated answer"));
                }
                theirs.pending_offer.clear();
            }
            prior.revision = s.description_revision;
            prior.description_id.clone_from(&s.description_id);
            prior.pending_offer = if s.kind == "offer" {
                s.description_id.clone()
            } else {
                String::new()
            };
            let peers = self.signals.entry(call_id.to_string()).or_default();
            if answer {
                peers.insert(other.clone(), theirs);
            }
            peers.insert(sender.to_string(), prior);
        } else if s.kind != "ice-candidate"
            && let Some(peers) = self.signals.get_mut(call_id)
        {
            // A legacy description replaces or consumes the pending v1
            // offer; the revision high-water marks stay.
            let actor = if s.kind == "answer" { &other } else { sender };
            peers
                .entry(actor.to_string())
                .or_default()
                .pending_offer
                .clear();
        }
        Ok(other)
    }

    /// HandleDisconnect: the call id and the other party's id.
    fn disconnect(&mut self, user: &str) -> Option<(String, String)> {
        let call_id = self.user_calls.get(user)?.clone();
        let call = self.remove(&call_id)?;
        Some((call_id, call.other(user).to_string()))
    }

    /// expireRingingCall: the call, if it is still ringing.
    fn expire(&mut self, call_id: &str) -> Option<Call> {
        if self.calls.get(call_id)?.active {
            return None;
        }
        // The timer is the caller of this function: it is forgotten, not
        // stopped.
        self.timers.remove(call_id);
        self.remove(call_id)
    }
}

// ---------------------------------------------------------------- frames

fn call_id_json(call_id: &str) -> String {
    Obj::new().str("call_id", call_id).finish()
}

/// `map[string]string{"call_id": …, "reason": …}`.
fn end_json(call_id: &str, reason: &str) -> String {
    Obj::new()
        .str("call_id", call_id)
        .str("reason", reason)
        .finish()
}

fn send(user: &str, op: &str, data: &str) {
    publish::to_user(
        user,
        Frame {
            op,
            data,
            ..Frame::default()
        },
    );
}

/// buildBroadcast + json.Marshal(models.P2PCallBroadcast).
fn broadcast_json(
    call: &Call,
    caller: &crate::auth::user::User,
    receiver: &crate::auth::user::User,
) -> String {
    Obj::new()
        .str("id", &call.id)
        .str("caller_id", &call.caller)
        .str("caller_username", &caller.username)
        .opt_str("caller_display_name", caller.display_name.as_deref())
        .opt_str("caller_avatar", caller.avatar_url.as_deref())
        .str("receiver_id", &call.receiver)
        .str("receiver_username", &receiver.username)
        .opt_str("receiver_display_name", receiver.display_name.as_deref())
        .opt_str("receiver_avatar", receiver.avatar_url.as_deref())
        .str("call_type", &call.call_type)
        .str("status", if call.active { "active" } else { "ringing" })
        .str("created_at", &crate::gotime::rfc3339_nanos(call.created_at))
        .finish()
}

// ---------------------------------------------------------------- logs

/// hubLogger.Error("p2p … failed", "area", "p2p", …, "err", pkg.ErrText(err)).
fn failed(message: &str, attrs: &[(&str, &str)], err: &str) {
    crate::logx::Rec::error("server", message)
        .str("area", "p2p")
        .strs(attrs)
        .err("err", err)
        .log();
}

/// p2pCallService.logError: an AppLogger row (error, category voice).
fn log_error(user: &str, message: &str, metadata: &[(&str, &str)]) {
    let Some(deps) = DEPS.get() else { return };
    let meta: BTreeMap<String, String> = metadata
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    deps.app_log
        .log(Level::Error, "voice", Some(user), None, message, &meta, "");
}

// ---------------------------------------------------------------- service

/// userGetter.GetByID: the user, or the error text Go's repository returns.
async fn user_by_id(
    conn: &mut sqlx::PgConnection,
    id: &str,
) -> Result<crate::auth::user::User, String> {
    match crate::auth::repo::user_by_id(conn, id).await {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(GoError::bare(Sentinel::NotFound).message()),
        Err(e) => Err(format!(
            "failed to get user by id: {}",
            crate::logx::db_err_text(&e)
        )),
    }
}

/// InitiateCall: Err is err.Error().
async fn initiate_call(caller: &str, receiver: &str, call_type: &str) -> Result<(), String> {
    if caller == receiver {
        return Err(err(Sentinel::BadRequest, "cannot call yourself").message());
    }
    let not_friends = || err(Sentinel::Forbidden, "not friends").message();
    let deps = DEPS.get().ok_or_else(not_friends)?;
    // Only an accepted friendship may ring: a block on either side sorts
    // first in GetByPair, and any lookup failure reads as "not friends".
    let mut conn = deps.pool.acquire().await.map_err(|_| not_friends())?;
    match crate::social::repo::by_pair(&mut conn, caller, receiver).await {
        Ok(Some(f)) if f.status == "accepted" => {}
        _ => return Err(not_friends()),
    }

    let id = uuid::Uuid::new_v4().to_string();
    let reserved = lock().reserve(&id, caller, receiver, call_type, crate::gotime::now_nanos());
    match reserved {
        Ok(_) => {}
        Err(Busy::Caller) => return Err(err(Sentinel::BadRequest, "already in a call").message()),
        Err(Busy::Receiver) => {
            send(
                caller,
                "p2p_call_busy",
                &Obj::new().str("receiver_id", receiver).finish(),
            );
            return Err(err(Sentinel::BadRequest, "user is busy").message());
        }
    }
    eprintln!(
        "INFO service.p2p_call call initiated caller_id={caller} receiver_id={receiver} call_type={call_type:?} call_id={id}"
    );

    let caller_user = match user_by_id(&mut conn, caller).await {
        Ok(user) => user,
        Err(e) => {
            lock().remove(&id);
            log_error(
                caller,
                "P2P call initiate: caller lookup failed",
                &[
                    ("call_id", &id),
                    ("error", &crate::redact::redact_secrets(&e)),
                ],
            );
            return Err(e);
        }
    };
    let receiver_user = match user_by_id(&mut conn, receiver).await {
        Ok(user) => user,
        Err(e) => {
            lock().remove(&id);
            log_error(
                caller,
                "P2P call initiate: receiver lookup failed",
                &[
                    ("call_id", &id),
                    ("receiver_id", receiver),
                    ("error", &crate::redact::redact_secrets(&e)),
                ],
            );
            return Err(e);
        }
    };
    drop(conn);

    // The call may have ended while the users were read (a disconnect, a
    // hang-up from another device).
    let broadcast = match lock().calls.get(&id) {
        Some(current) => broadcast_json(current, &caller_user, &receiver_user),
        None => {
            return Err(err(Sentinel::NotFound, "call ended during initialization").message());
        }
    };
    send(receiver, "p2p_call_initiate", &broadcast);
    send(caller, "p2p_call_initiate", &broadcast);

    // The server owns the ring deadline; it starts once the invite is out
    // and only while the call still rings.
    let mut st = lock();
    if st.calls.get(&id).is_some_and(|c| !c.active) {
        let timed = id.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(RING_TIMEOUT).await;
            expire_ringing_call(timed).await;
        });
        st.timers.insert(id, timer.abort_handle());
    }
    Ok(())
}

/// expireRingingCall: the one no-answer transition. Both parties hear the
/// end, the caller first; the receiver gets the missed-call e-mail job.
async fn expire_ringing_call(call_id: String) {
    let Some(call) = lock().expire(&call_id) else {
        return;
    };
    let end = end_json(&call_id, "no_answer");
    send(&call.caller, "p2p_call_end", &end);
    send(&call.receiver, "p2p_call_end", &end);
    let Some(deps) = DEPS.get() else { return };
    let enqueued = tokio::time::timeout(
        Duration::from_secs(3),
        enqueue_missed_call(&deps.pool, &call.receiver, &call_id),
    )
    .await;
    if !matches!(enqueued, Ok(Ok(_))) {
        crate::logx::Rec::error("service.p2p_call", "missed call email enqueue failed")
            .str("category", "communication")
            .log();
    }
}

/// EmailDeliveryService.Enqueue → EnqueueIfEligible for the missed-call
/// notice: Ok(false) when the receiver cannot be mailed (no verified
/// address, a bot, deleted, disabled, the category turned off).
async fn enqueue_missed_call(pool: &PgPool, user: &str, call_id: &str) -> sqlx::Result<bool> {
    let row: Option<(Option<String>, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT u.email,u.email_verified_at,p.data FROM users u LEFT JOIN user_preferences p ON p.user_id=u.id \
         WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(user)
    .fetch_optional(pool)
    .await?;
    let Some((address, verified, raw)) = row else {
        return Ok(false);
    };
    if address.is_none_or(|a| a.is_empty()) || verified.is_none() {
        return Ok(false);
    }
    if !crate::email::category_allowed(raw.as_deref(), "communication") {
        return Ok(false);
    }
    let done = sqlx::query(
        "INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html,server_event_id,server_event_starts_at) \
         VALUES($1,$2,'communication',$3,$4,$5,NULL,NULL) ON CONFLICT(user_id,category,dedupe_key) DO NOTHING",
    )
    .bind(crate::auth::repo::random_hex(8))
    .bind(user)
    .bind(format!("missed-call:{call_id}"))
    .bind("You missed a HiChat call")
    .bind("<p>You have a missed HiChat call. Open HiChat to see your recent activity.</p>")
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

// ---------------------------------------------------------------- callbacks

/// OnP2PCallInitiate.
pub async fn initiate(caller: String, receiver: String, call_type: String) {
    if let Err(e) = initiate_call(&caller, &receiver, &call_type).await {
        failed(
            "p2p call initiate failed",
            &[("caller_id", &caller), ("receiver_id", &receiver)],
            &e,
        );
    }
}

/// OnP2PCallAccept: the caller hears it first, then every device of the
/// receiver (the ones that did not answer stop ringing on it).
pub async fn accept(user: String, call_id: String) {
    let accepted = lock().accept(&user, &call_id);
    match accepted {
        Ok(caller) => {
            eprintln!("INFO service.p2p_call call accepted user_id={user} call_id={call_id}");
            let data = call_id_json(&call_id);
            send(&caller, "p2p_call_accept", &data);
            send(&user, "p2p_call_accept", &data);
        }
        Err(e) => failed(
            "p2p call accept failed",
            &[("user_id", &user), ("call_id", &call_id)],
            &e.message(),
        ),
    }
}

/// OnP2PCallDecline: only the other party is told.
pub async fn decline(user: String, call_id: String) {
    let declined = lock().decline(&user, &call_id);
    match declined {
        Ok(other) => {
            eprintln!("INFO service.p2p_call call declined user_id={user} call_id={call_id}");
            send(&other, "p2p_call_decline", &call_id_json(&call_id));
        }
        Err(e) => failed(
            "p2p call decline failed",
            &[("user_id", &user), ("call_id", &call_id)],
            &e.message(),
        ),
    }
}

/// OnP2PCallEnd: only the other party is told.
pub async fn end(user: String, expected_call_id: String) {
    let ended = lock().end(&user, &expected_call_id);
    match ended {
        Ok((call_id, other)) => {
            eprintln!("INFO service.p2p_call call ended user_id={user} call_id={call_id}");
            send(&other, "p2p_call_end", &call_id_json(&call_id));
        }
        Err(e) => failed("p2p call end failed", &[("user_id", &user)], &e.message()),
    }
}

/// OnP2PSignal → RelaySignal: a validated signal goes to the other party
/// of the sender's active call.
pub async fn relay(sender: String, s: Signal) {
    let relayed = if s.valid() {
        lock().relay(&sender, &s)
    } else {
        Err(err(Sentinel::BadRequest, "invalid signal"))
    };
    match relayed {
        Ok(other) => send(&other, "p2p_signal", &s.to_json()),
        Err(e) => failed(
            "p2p signal relay failed",
            &[("sender_id", &sender), ("call_id", &s.call_id)],
            &e.message(),
        ),
    }
}

/// HandleDisconnect: the user's last connection closed. The call ends for
/// the other party with reason "disconnect".
pub async fn handle_disconnect(user: &str) {
    let ended = lock().disconnect(user);
    let Some((call_id, other)) = ended else {
        return;
    };
    eprintln!(
        "INFO service.p2p_call call ended due to disconnect user_id={user} call_id={call_id}"
    );
    log_error(
        user,
        "P2P call ended due to WS disconnect",
        &[("call_id", &call_id)],
    );
    send(&other, "p2p_call_end", &end_json(&call_id, "disconnect"));
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID1: &str = "00000000-0000-4000-8000-000000000001";
    const ID2: &str = "00000000-0000-4000-8000-000000000002";
    const ID3: &str = "00000000-0000-4000-8000-000000000003";
    const ID4: &str = "00000000-0000-4000-8000-000000000004";
    const ID5: &str = "00000000-0000-4000-8000-000000000005";
    const ID6: &str = "00000000-0000-4000-8000-000000000006";

    fn ringing(st: &mut State) -> String {
        st.reserve("call", "a", "b", "voice", 0).unwrap().id
    }

    /// activeSignalService: a and b in an accepted call.
    fn active() -> State {
        let mut st = State::default();
        let id = ringing(&mut st);
        st.accept("b", &id).unwrap();
        st
    }

    fn message<T: std::fmt::Debug>(r: Result<T, GoError>) -> String {
        r.unwrap_err().message()
    }

    fn legacy(kind: &str) -> Signal {
        Signal {
            call_id: "call".into(),
            kind: kind.into(),
            sdp: "v=0".into(),
            ..Signal::default()
        }
    }

    /// signalOffer.
    fn offer(revision: u64, id: &str) -> Signal {
        Signal {
            media_protocol: 1,
            description_id: id.into(),
            description_revision: revision,
            ..legacy("offer")
        }
    }

    fn answer(revision: u64, id: &str, reply: &str) -> Signal {
        Signal {
            kind: "answer".into(),
            reply_to_description_id: reply.into(),
            ..offer(revision, id)
        }
    }

    #[test]
    fn one_call_per_user_from_the_first_ring() {
        let mut st = State::default();
        let call = st.reserve("c1", "a", "b", "video", 7).unwrap();
        assert_eq!(
            (call.caller.as_str(), call.receiver.as_str(), call.active),
            ("a", "b", false)
        );
        assert_eq!(st.reserve("c2", "a", "c", "voice", 0), Err(Busy::Caller));
        assert_eq!(st.reserve("c2", "b", "c", "voice", 0), Err(Busy::Caller));
        assert_eq!(st.reserve("c2", "c", "a", "voice", 0), Err(Busy::Receiver));
        assert_eq!(st.reserve("c2", "c", "b", "voice", 0), Err(Busy::Receiver));
        // The caller's own state is looked at first.
        assert_eq!(st.reserve("c2", "a", "b", "voice", 0), Err(Busy::Caller));
        assert!(st.reserve("c2", "c", "d", "voice", 0).is_ok());
        assert_eq!(st.calls.len(), 2);
    }

    #[test]
    fn accept_is_for_the_receiver_of_a_ringing_call() {
        let mut st = State::default();
        let id = ringing(&mut st);
        assert_eq!(
            message(st.accept("b", "missing")),
            "not found: call not found"
        );
        assert_eq!(
            message(st.accept("a", &id)),
            "forbidden: only receiver can accept"
        );
        assert_eq!(
            message(st.accept("c", &id)),
            "forbidden: only receiver can accept"
        );
        assert_eq!(st.accept("b", &id).unwrap(), "a");
        assert!(st.calls[&id].active);
        assert_eq!(
            message(st.accept("b", &id)),
            "bad request: call is not ringing"
        );
    }

    #[test]
    fn a_late_decline_keeps_the_accepted_call() {
        // TestP2PCallLateDeclinePreservesAcceptedCall.
        let mut st = State::default();
        let id = ringing(&mut st);
        assert_eq!(
            message(st.end("a", "previous-call")),
            "not found: call not found"
        );
        st.accept("b", &id).unwrap();
        assert_eq!(
            message(st.decline("b", &id)),
            "bad request: call is not ringing"
        );
        assert_eq!(
            message(st.decline("a", &id)),
            "bad request: call is not ringing"
        );
        for user in ["a", "b"] {
            assert_eq!(st.user_calls.get(user), Some(&id));
        }
        assert!(st.calls[&id].active);
    }

    #[test]
    fn decline_and_cancel_tell_the_other_party() {
        let mut st = State::default();
        let id = ringing(&mut st);
        assert_eq!(
            message(st.decline("c", &id)),
            "forbidden: not part of this call"
        );
        assert_eq!(
            message(st.decline("b", "nope")),
            "not found: call not found"
        );
        assert_eq!(st.decline("b", &id).unwrap(), "a");
        assert!(st.calls.is_empty() && st.user_calls.is_empty());
        let id = ringing(&mut st);
        assert_eq!(st.decline("a", &id).unwrap(), "b");
        assert!(st.calls.is_empty() && st.user_calls.is_empty());
        assert_eq!(message(st.decline("a", &id)), "not found: call not found");
    }

    #[test]
    fn end_takes_the_users_call_or_the_named_one() {
        let mut st = State::default();
        assert_eq!(message(st.end("a", "")), "bad request: not in a call");
        let id = ringing(&mut st);
        assert_eq!(message(st.end("c", &id)), "bad request: not in a call");
        assert_eq!(message(st.end("b", "other")), "not found: call not found");
        // While ringing, by the receiver, with the id.
        assert_eq!(st.end("b", &id).unwrap(), (id.clone(), "a".to_string()));
        assert!(st.calls.is_empty() && st.user_calls.is_empty());
        // Active, by the caller, without an id.
        let mut st = active();
        st.relay("a", &offer(1, ID1)).unwrap();
        assert_eq!(
            st.end("a", "").unwrap(),
            ("call".to_string(), "b".to_string())
        );
        assert!(st.signals.is_empty(), "ended call revisions retained");
        assert_eq!(
            message(st.relay("a", &offer(4, ID4))),
            "not found: call not found"
        );
    }

    #[test]
    fn a_disconnect_ends_the_call_in_any_state() {
        let mut st = State::default();
        assert_eq!(st.disconnect("a"), None);
        let id = ringing(&mut st);
        assert_eq!(st.disconnect("c"), None);
        assert_eq!(st.disconnect("b"), Some((id.clone(), "a".to_string())));
        assert_eq!(st.disconnect("a"), None);
        let mut st = active();
        assert_eq!(
            st.disconnect("a"),
            Some(("call".to_string(), "b".to_string()))
        );
        assert!(st.calls.is_empty() && st.user_calls.is_empty() && st.signals.is_empty());
    }

    #[test]
    fn only_a_ringing_call_expires() {
        // TestP2PCallTerminalActionsCancelRingTimer: a timer that fires
        // after a terminal action finds nothing to expire.
        let mut st = State::default();
        let id = ringing(&mut st);
        let call = st.expire(&id).unwrap();
        assert_eq!((call.caller.as_str(), call.receiver.as_str()), ("a", "b"));
        assert!(st.calls.is_empty() && st.user_calls.is_empty());
        assert_eq!(st.expire(&id), None);

        let mut st = active();
        assert_eq!(st.expire("call"), None);
        assert!(st.calls["call"].active);
        assert_eq!(
            message(st.accept("b", "missing")),
            "not found: call not found"
        );

        for action in ["decline", "end", "disconnect"] {
            let mut st = State::default();
            let id = ringing(&mut st);
            match action {
                "decline" => drop(st.decline("b", &id).unwrap()),
                "end" => drop(st.end("a", "").unwrap()),
                _ => drop(st.disconnect("b").unwrap()),
            }
            assert_eq!(st.expire(&id), None, "{action}");
        }
    }

    #[tokio::test]
    async fn terminal_actions_stop_the_ring_timer() {
        for action in ["accept", "decline", "end", "disconnect"] {
            let mut st = State::default();
            let id = ringing(&mut st);
            let timer = tokio::spawn(std::future::pending::<()>());
            st.timers.insert(id.clone(), timer.abort_handle());
            match action {
                "accept" => drop(st.accept("b", &id).unwrap()),
                "decline" => drop(st.decline("b", &id).unwrap()),
                "end" => drop(st.end("a", "").unwrap()),
                _ => drop(st.disconnect("b").unwrap()),
            }
            assert!(st.timers.is_empty(), "{action}");
            assert!(timer.await.unwrap_err().is_cancelled(), "{action}");
        }
        // The timeout itself forgets its timer without cancelling it.
        let mut st = State::default();
        let id = ringing(&mut st);
        let timer = tokio::spawn(async {});
        st.timers.insert(id.clone(), timer.abort_handle());
        timer.await.unwrap();
        assert!(st.expire(&id).is_some());
        assert!(st.timers.is_empty());
    }

    #[test]
    fn signals_need_an_active_call_and_its_members() {
        // TestP2PSignalActiveMembershipAndLegacy.
        let mut st = active();
        let ice = Signal {
            call_id: "call".into(),
            kind: "ice-candidate".into(),
            candidate: Some(r#"{"candidate":"","sdpMid":null}"#.into()),
            ..Signal::default()
        };
        for s in [legacy("offer"), legacy("answer"), ice] {
            assert_eq!(st.relay("a", &s).unwrap(), "b");
        }
        assert_eq!(st.relay("b", &legacy("offer")).unwrap(), "a");
        st.calls.get_mut("call").unwrap().active = false;
        assert_eq!(
            message(st.relay("a", &offer(1, ID1))),
            "forbidden: not an active call participant"
        );
        st.calls.get_mut("call").unwrap().active = true;
        st.user_calls.remove("b");
        assert_eq!(
            message(st.relay("a", &offer(1, ID1))),
            "forbidden: not an active call participant"
        );
        st.user_calls.insert("b".into(), "call".into());
        assert_eq!(
            message(st.relay("outsider", &offer(1, ID1))),
            "forbidden: not an active call participant"
        );
        let mut wrong = offer(1, ID1);
        wrong.call_id = "wrong".into();
        assert_eq!(message(st.relay("a", &wrong)), "not found: call not found");
        assert!(st.signals.is_empty(), "a refused signal left a revision");
    }

    #[test]
    fn v1_revisions_and_answer_relations() {
        // TestP2PSignalRevisionAndAnswerRelation.
        let mut st = active();
        st.relay("a", &offer(1, ID1)).unwrap();
        assert_eq!(
            message(st.relay("a", &offer(1, ID1))),
            "conflict: stale description"
        );
        assert_eq!(
            message(st.relay("b", &answer(1, ID2, ID6))),
            "conflict: unrelated answer"
        );
        st.relay("b", &answer(1, ID2, ID1)).unwrap();
        assert_eq!(
            message(st.relay("b", &answer(2, ID3, ID1))),
            "conflict: unrelated answer"
        );
        st.relay("a", &offer(2, ID4)).unwrap();
        assert_eq!(
            message(st.relay("b", &answer(3, ID5, ID1))),
            "conflict: unrelated answer"
        );
        st.relay("b", &answer(3, ID5, ID4)).unwrap();
        // The peer's last description id cannot be reused, nor a revision
        // that is not above the sender's last.
        assert_eq!(
            message(st.relay("a", &offer(3, ID5))),
            "conflict: stale description"
        );
        assert_eq!(
            message(st.relay("a", &offer(2, ID6))),
            "conflict: stale description"
        );
        assert_eq!(st.signals["call"]["a"].revision, 2);
        assert_eq!(st.signals["call"]["b"].revision, 3);
    }

    #[test]
    fn a_legacy_description_drops_the_pending_v1_offer() {
        // TestP2PSignalLegacyDescriptionInvalidatesPendingV1Relation.
        for kind in ["offer", "answer"] {
            let mut st = active();
            st.relay("a", &offer(1, ID1)).unwrap();
            let actor = if kind == "answer" { "b" } else { "a" };
            st.relay(actor, &legacy(kind)).unwrap();
            assert_eq!(
                message(st.relay("b", &answer(1, ID2, ID1))),
                "conflict: unrelated answer",
                "{kind}"
            );
            // The high-water mark stays.
            assert_eq!(st.signals["call"]["a"].revision, 1);
            assert_eq!(
                message(st.relay("a", &offer(1, ID3))),
                "conflict: stale description"
            );
        }
        // An ICE candidate leaves the relation alone.
        let mut st = active();
        st.relay("a", &offer(1, ID1)).unwrap();
        let ice = Signal {
            call_id: "call".into(),
            kind: "ice-candidate".into(),
            candidate: Some(r#"{"candidate":""}"#.into()),
            ..Signal::default()
        };
        st.relay("a", &ice).unwrap();
        st.relay("b", &ice).unwrap();
        st.relay("b", &answer(1, ID2, ID1)).unwrap();
    }

    #[test]
    fn a_glare_answer_supersedes_the_senders_own_offer() {
        // TestP2PSignalGlareAnswerSupersedesOwnPendingOffer.
        let mut st = active();
        st.relay("a", &offer(1, ID1)).unwrap();
        st.relay("b", &offer(1, ID2)).unwrap();
        st.relay("a", &answer(2, ID3, ID2)).unwrap();
        assert_eq!(
            message(st.relay("b", &answer(2, ID4, ID1))),
            "conflict: unrelated answer"
        );
        assert_eq!(st.signals["call"]["a"].pending_offer, "");
    }

    #[test]
    fn frames_are_the_go_structs() {
        let user =
            |name: &str, display: Option<&str>, avatar: Option<&str>| crate::auth::user::User {
                username: name.into(),
                display_name: display.map(str::to_string),
                avatar_url: avatar.map(str::to_string),
                ..crate::auth::user::User::default()
            };
        let call = Call {
            id: "c".into(),
            caller: "u1".into(),
            receiver: "u2".into(),
            call_type: "video".into(),
            active: false,
            created_at: 1_700_000_000_123_456_700,
        };
        assert_eq!(
            broadcast_json(
                &call,
                &user("alice", None, None),
                &user("bob", Some("B <b>"), Some("/a.png"))
            ),
            "{\"id\":\"c\",\"caller_id\":\"u1\",\"caller_username\":\"alice\",\"caller_display_name\":null,\"caller_avatar\":null,\
             \"receiver_id\":\"u2\",\"receiver_username\":\"bob\",\"receiver_display_name\":\"B \\u003cb\\u003e\",\"receiver_avatar\":\"/a.png\",\
             \"call_type\":\"video\",\"status\":\"ringing\",\"created_at\":\"2023-11-14T22:13:20.1234567Z\"}"
        );
        assert_eq!(call_id_json("c"), r#"{"call_id":"c"}"#);
        assert_eq!(
            end_json("c", "no_answer"),
            r#"{"call_id":"c","reason":"no_answer"}"#
        );
    }
}
