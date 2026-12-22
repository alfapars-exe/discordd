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
use crate::auth::user::User;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::hub::{Frame, publish};
use signal::Signal;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// p2pRingTimeout.
const RING_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the missed-call e-mail job may take to write
/// (expireRingingCall's context).
const ENQUEUE_TIMEOUT: Duration = Duration::from_secs(3);

/// What the service reads and writes outside its own state: Go's
/// FriendChecker, UserInfoGetter, EmailEnqueuer and P2PAppLogger. The
/// server's is `Db`; the tests put their own in its place, as Go's tests do.
trait Backend: Send + Sync + 'static {
    /// friendChecker.GetByPair and InitiateCall's status check: whether the
    /// two are accepted friends. A lookup that fails reads as "no".
    fn friends(&self, a: &str, b: &str) -> impl Future<Output = bool> + Send;
    /// userGetter.GetByID: the user, or err.Error().
    fn user(&self, id: &str) -> impl Future<Output = Result<User, String>> + Send;
    /// emailEnqueuer.Enqueue for the missed-call notice: Ok(false) when the
    /// receiver cannot be mailed, Err when the write failed.
    fn enqueue_missed_call(
        &self,
        user: &str,
        call_id: &str,
    ) -> impl Future<Output = Result<bool, String>> + Send;
    /// appLogger.Log: an error row of category voice for `user`.
    fn log_error(&self, user: &str, message: &str, metadata: &[(&str, &str)]);
}

/// p2pCallService.
struct Service<B> {
    backend: B,
    state: Mutex<State>,
    /// ringTimeout (Go's tests replace afterFunc; these replace the delay).
    ring_timeout: Duration,
}

static SERVICE: OnceLock<Arc<Service<Db>>> = OnceLock::new();

/// NewP2PCallService (main.go, through initCommunicationServices).
pub fn init(pool: PgPool, app_log: AppLog) {
    let _ = SERVICE.set(Arc::new(Service::new(Db { pool, app_log }, RING_TIMEOUT)));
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
fn broadcast_json(call: &Call, caller: &User, receiver: &User) -> String {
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

/// p2pLogger.Info: the service's own lines. They are below the level the
/// application log takes, on both servers.
fn info(message: &str, attrs: &[(&str, &str)]) {
    let line: String = attrs.iter().map(|(k, v)| format!(" {k}={v:?}")).collect();
    eprintln!("INFO service.p2p_call {message}{line}");
}

// ---------------------------------------------------------------- database

/// The server's backend: the repositories and services Go's main hands
/// NewP2PCallService.
struct Db {
    pool: PgPool,
    app_log: AppLog,
}

/// "failed to get user by id: %w" (repository GetByID's wrap).
fn user_lookup_error(e: &sqlx::Error) -> String {
    format!("failed to get user by id: {}", crate::logx::db_err_text(e))
}

/// friendChecker.GetByPair with InitiateCall's status check. Only an
/// accepted friendship may ring: a block on either side sorts first in
/// GetByPair, and a failed lookup is "not friends".
async fn accepted_friends(pool: &PgPool, a: &str, b: &str) -> bool {
    let Ok(mut conn) = pool.acquire().await else {
        return false;
    };
    matches!(
        crate::social::repo::by_pair(&mut conn, a, b).await,
        Ok(Some(f)) if f.status == "accepted"
    )
}

/// userGetter.GetByID: the user, or the error text Go's repository returns.
async fn user_by_id(pool: &PgPool, id: &str) -> Result<User, String> {
    let mut conn = pool.acquire().await.map_err(|e| user_lookup_error(&e))?;
    match crate::auth::repo::user_by_id(&mut conn, id).await {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(GoError::bare(Sentinel::NotFound).message()),
        Err(e) => Err(user_lookup_error(&e)),
    }
}

impl Backend for Db {
    // Each read takes its own pooled connection, as each repository call
    // does in Go: a pool that fails after the friendship was read fails the
    // user lookup, with the cleanup and the row that go with it.
    async fn friends(&self, a: &str, b: &str) -> bool {
        accepted_friends(&self.pool, a, b).await
    }

    async fn user(&self, id: &str) -> Result<User, String> {
        user_by_id(&self.pool, id).await
    }

    /// EmailDeliveryService.Enqueue → EnqueueIfEligible: nothing is written
    /// for a receiver who cannot be mailed (no verified address, a bot,
    /// deleted, disabled, the category turned off).
    async fn enqueue_missed_call(&self, user: &str, call_id: &str) -> Result<bool, String> {
        let text = |e: sqlx::Error| crate::logx::db_err_text(&e);
        let row: Option<(Option<String>, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT u.email,u.email_verified_at,p.data FROM users u LEFT JOIN user_preferences p ON p.user_id=u.id \
             WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 \
             AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
        )
        .bind(user)
        .fetch_optional(&self.pool)
        .await
        .map_err(text)?;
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
        .execute(&self.pool)
        .await
        .map_err(text)?;
        Ok(done.rows_affected() > 0)
    }

    /// p2pCallService.logError.
    fn log_error(&self, user: &str, message: &str, metadata: &[(&str, &str)]) {
        let meta: BTreeMap<String, String> = metadata
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.app_log
            .log(Level::Error, "voice", Some(user), None, message, &meta, "");
    }
}

// ---------------------------------------------------------------- service

/// How a ring deadline ended (expireRingingCall).
#[derive(Debug, PartialEq, Eq)]
enum Expiry {
    /// Another transition won: the call was answered, declined, ended or
    /// its party left.
    Stale,
    /// Both parties were told; the missed-call job was written or was not
    /// due.
    Ended,
    /// Both parties were told, and the missed-call job could not be written
    /// (reported).
    EnqueueFailed,
}

impl<B: Backend> Service<B> {
    fn new(backend: B, ring_timeout: Duration) -> Self {
        Service {
            backend,
            state: Mutex::new(State::default()),
            ring_timeout,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// InitiateCall: Err is err.Error().
    async fn initiate_call(
        self: &Arc<Self>,
        caller: &str,
        receiver: &str,
        call_type: &str,
    ) -> Result<(), String> {
        if caller == receiver {
            return Err(err(Sentinel::BadRequest, "cannot call yourself").message());
        }
        if !self.backend.friends(caller, receiver).await {
            return Err(err(Sentinel::Forbidden, "not friends").message());
        }

        let id = uuid::Uuid::new_v4().to_string();
        let reserved =
            self.lock()
                .reserve(&id, caller, receiver, call_type, crate::gotime::now_nanos());
        match reserved {
            Ok(_) => {}
            Err(Busy::Caller) => {
                return Err(err(Sentinel::BadRequest, "already in a call").message());
            }
            Err(Busy::Receiver) => {
                send(
                    caller,
                    "p2p_call_busy",
                    &Obj::new().str("receiver_id", receiver).finish(),
                );
                return Err(err(Sentinel::BadRequest, "user is busy").message());
            }
        }
        info(
            "call initiated",
            &[
                ("caller_id", caller),
                ("receiver_id", receiver),
                ("call_type", call_type),
                ("call_id", &id),
            ],
        );

        let caller_user = match self.backend.user(caller).await {
            Ok(user) => user,
            Err(e) => {
                self.lock().remove(&id);
                self.backend.log_error(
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
        let receiver_user = match self.backend.user(receiver).await {
            Ok(user) => user,
            Err(e) => {
                self.lock().remove(&id);
                self.backend.log_error(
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

        // The call may have ended while the users were read (a disconnect,
        // a hang-up from another device).
        let broadcast = match self.lock().calls.get(&id) {
            Some(current) => broadcast_json(current, &caller_user, &receiver_user),
            None => {
                return Err(err(Sentinel::NotFound, "call ended during initialization").message());
            }
        };
        send(receiver, "p2p_call_initiate", &broadcast);
        send(caller, "p2p_call_initiate", &broadcast);

        // The server owns the ring deadline; it starts once the invite is
        // out and only while the call still rings.
        let mut st = self.lock();
        if st.calls.get(&id).is_some_and(|c| !c.active) {
            let (service, timed) = (self.clone(), id.clone());
            let timer = tokio::spawn(async move {
                tokio::time::sleep(service.ring_timeout).await;
                service.expire_ringing_call(&timed).await;
            });
            st.timers.insert(id, timer.abort_handle());
        }
        Ok(())
    }

    /// expireRingingCall: the one no-answer transition. Both parties hear
    /// the end, the caller first; the receiver gets the missed-call e-mail
    /// job.
    async fn expire_ringing_call(&self, call_id: &str) -> Expiry {
        let Some(call) = self.lock().expire(call_id) else {
            return Expiry::Stale;
        };
        let end = end_json(call_id, "no_answer");
        send(&call.caller, "p2p_call_end", &end);
        send(&call.receiver, "p2p_call_end", &end);
        let enqueued = tokio::time::timeout(
            ENQUEUE_TIMEOUT,
            self.backend.enqueue_missed_call(&call.receiver, call_id),
        )
        .await;
        if matches!(enqueued, Ok(Ok(_))) {
            return Expiry::Ended;
        }
        crate::logx::Rec::error("service.p2p_call", "missed call email enqueue failed")
            .str("category", "communication")
            .log();
        Expiry::EnqueueFailed
    }

    /// AcceptCall: the caller hears it first, then every device of the
    /// receiver (the ones that did not answer stop ringing on it).
    fn accept_call(&self, user: &str, call_id: &str) -> Result<(), GoError> {
        let caller = self.lock().accept(user, call_id)?;
        info("call accepted", &[("user_id", user), ("call_id", call_id)]);
        let data = call_id_json(call_id);
        send(&caller, "p2p_call_accept", &data);
        send(user, "p2p_call_accept", &data);
        Ok(())
    }

    /// DeclineCall: only the other party is told.
    fn decline_call(&self, user: &str, call_id: &str) -> Result<(), GoError> {
        let other = self.lock().decline(user, call_id)?;
        info("call declined", &[("user_id", user), ("call_id", call_id)]);
        send(&other, "p2p_call_decline", &call_id_json(call_id));
        Ok(())
    }

    /// EndCall: only the other party is told.
    fn end_call(&self, user: &str, expected_call_id: &str) -> Result<(), GoError> {
        let (call_id, other) = self.lock().end(user, expected_call_id)?;
        info("call ended", &[("user_id", user), ("call_id", &call_id)]);
        send(&other, "p2p_call_end", &call_id_json(&call_id));
        Ok(())
    }

    /// RelaySignal: a validated signal goes to the other party of the
    /// sender's active call.
    fn relay_signal(&self, sender: &str, s: &Signal) -> Result<(), GoError> {
        if !s.valid() {
            return Err(err(Sentinel::BadRequest, "invalid signal"));
        }
        let other = self.lock().relay(sender, s)?;
        send(&other, "p2p_signal", &s.to_json());
        Ok(())
    }

    /// HandleDisconnect: the user's last connection closed. The call ends
    /// for the other party with reason "disconnect".
    fn handle_disconnect(&self, user: &str) {
        let ended = self.lock().disconnect(user);
        let Some((call_id, other)) = ended else {
            return;
        };
        info(
            "call ended due to disconnect",
            &[("user_id", user), ("call_id", &call_id)],
        );
        self.backend.log_error(
            user,
            "P2P call ended due to WS disconnect",
            &[("call_id", &call_id)],
        );
        send(&other, "p2p_call_end", &end_json(&call_id, "disconnect"));
    }
}

// ---------------------------------------------------------------- callbacks

/// OnP2PCallInitiate.
pub async fn initiate(caller: String, receiver: String, call_type: String) {
    let Some(service) = SERVICE.get() else { return };
    if let Err(e) = service.initiate_call(&caller, &receiver, &call_type).await {
        failed(
            "p2p call initiate failed",
            &[("caller_id", &caller), ("receiver_id", &receiver)],
            &e,
        );
    }
}

/// OnP2PCallAccept.
pub async fn accept(user: String, call_id: String) {
    let Some(service) = SERVICE.get() else { return };
    if let Err(e) = service.accept_call(&user, &call_id) {
        failed(
            "p2p call accept failed",
            &[("user_id", &user), ("call_id", &call_id)],
            &e.message(),
        );
    }
}

/// OnP2PCallDecline.
pub async fn decline(user: String, call_id: String) {
    let Some(service) = SERVICE.get() else { return };
    if let Err(e) = service.decline_call(&user, &call_id) {
        failed(
            "p2p call decline failed",
            &[("user_id", &user), ("call_id", &call_id)],
            &e.message(),
        );
    }
}

/// OnP2PCallEnd.
pub async fn end(user: String, expected_call_id: String) {
    let Some(service) = SERVICE.get() else { return };
    if let Err(e) = service.end_call(&user, &expected_call_id) {
        failed("p2p call end failed", &[("user_id", &user)], &e.message());
    }
}

/// OnP2PSignal.
pub async fn relay(sender: String, s: Signal) {
    let Some(service) = SERVICE.get() else { return };
    if let Err(e) = service.relay_signal(&sender, &s) {
        failed(
            "p2p signal relay failed",
            &[("sender_id", &sender), ("call_id", &s.call_id)],
            &e.message(),
        );
    }
}

/// userFullyDisconnectedCallback's last step.
pub async fn handle_disconnect(user: &str) {
    if let Some(service) = SERVICE.get() {
        service.handle_disconnect(user);
    }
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

    // ------------------------------------------------ the service, end to end
    //
    // The state machine above is the synchronous half. These run the
    // service itself (the reads, the frames, the ring deadline, the
    // disconnect) against a backend of the test's own, as Go's
    // p2p_call_timeout_test.go does with p2pFriendLookup, p2pUserLookup and
    // stubEmailEnqueuer, and against the real hub: each "device" is a
    // registered connection, so the audiences are the ones a socket sees.

    use std::time::Instant;

    /// One logged row: the user, the message, the metadata.
    type Logged = (String, String, Vec<(String, String)>);

    #[derive(Default)]
    struct Fake {
        /// GetByPair finds no accepted friendship.
        strangers: bool,
        /// user id -> GetByID's error.
        failing: HashMap<String, String>,
        /// GetByID waits for a permit when set.
        gate: Option<tokio::sync::Semaphore>,
        enqueue_fails: bool,
        lookups: Mutex<Vec<String>>,
        enqueued: Mutex<Vec<(String, String)>>,
        logged: Mutex<Vec<Logged>>,
    }

    impl Backend for Fake {
        async fn friends(&self, _: &str, _: &str) -> bool {
            !self.strangers
        }

        async fn user(&self, id: &str) -> Result<User, String> {
            self.lookups.lock().unwrap().push(id.to_string());
            if let Some(gate) = &self.gate {
                gate.acquire().await.unwrap().forget();
            }
            match self.failing.get(id) {
                Some(e) => Err(e.clone()),
                None => Ok(User {
                    id: id.to_string(),
                    username: format!("name of {id}"),
                    ..User::default()
                }),
            }
        }

        async fn enqueue_missed_call(&self, user: &str, call_id: &str) -> Result<bool, String> {
            if self.enqueue_fails {
                return Err("boom".into());
            }
            self.enqueued
                .lock()
                .unwrap()
                .push((user.to_string(), call_id.to_string()));
            Ok(true)
        }

        fn log_error(&self, user: &str, message: &str, metadata: &[(&str, &str)]) {
            let metadata = metadata
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            self.logged
                .lock()
                .unwrap()
                .push((user.to_string(), message.to_string(), metadata));
        }
    }

    fn service(backend: Fake, ring: Duration) -> Arc<Service<Fake>> {
        Arc::new(Service::new(backend, ring))
    }

    /// A deadline no test reaches.
    const NEVER: Duration = Duration::from_secs(3600);

    /// One received frame: the hub's seq, the op and `d` as it was sent.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Got {
        seq: i64,
        op: String,
        d: String,
    }

    /// A connection registered with the hub.
    struct Device {
        client: Arc<crate::hub::Client>,
        rx: tokio::sync::mpsc::Receiver<Arc<str>>,
    }

    fn device(user: &str) -> Device {
        let (client, rx) = crate::hub::Client::new(user.to_string(), String::new(), false);
        assert!(crate::hub::add_client(&client, Vec::new(), "", None));
        Device { client, rx }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            crate::hub::remove_client(&self.client);
        }
    }

    /// `{"op":"…","d":…,"seq":N}`; other tests' presence frames are skipped.
    fn parse(frame: &str) -> Option<Got> {
        let rest = frame.strip_prefix(r#"{"op":"p2p_"#)?;
        let (op, rest) = rest.split_once(r#"","d":"#)?;
        let (d, seq) = rest.rsplit_once(r#","seq":"#)?;
        Some(Got {
            seq: seq.strip_suffix('}')?.parse().ok()?,
            op: format!("p2p_{op}"),
            d: d.to_string(),
        })
    }

    impl Device {
        /// The P2P frames that have arrived.
        fn take(&mut self) -> Vec<Got> {
            let mut out = Vec::new();
            while let Ok(frame) = self.rx.try_recv() {
                out.extend(parse(&frame));
            }
            out
        }

        /// The next P2P frame, waiting for it.
        async fn next(&mut self) -> Got {
            let wait = async {
                loop {
                    let frame = self.rx.recv().await.expect("connection closed");
                    if let Some(got) = parse(&frame) {
                        return got;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(20), wait)
                .await
                .expect("no frame")
        }
    }

    fn call_of(service: &Service<Fake>, user: &str) -> Option<Call> {
        let st = service.lock();
        st.user_calls.get(user).map(|id| st.calls[id].clone())
    }

    #[tokio::test]
    async fn a_ring_reaches_every_device_and_ends_unanswered_at_the_deadline() {
        // TestP2PCallRingTimeoutEndsBothPartiesAndEnqueuesGenericMissedCall,
        // with two devices a side and a real timer.
        const RING: Duration = Duration::from_millis(400);
        let svc = service(Fake::default(), RING);
        let (mut a1, mut a2) = (device("ring-a"), device("ring-a"));
        let (mut b1, mut b2) = (device("ring-b"), device("ring-b"));
        let mut outsider = device("ring-c");

        let rung = Instant::now();
        svc.initiate_call("ring-a", "ring-b", "video")
            .await
            .unwrap();
        let call = call_of(&svc, "ring-a").expect("ringing call");
        assert_eq!(call_of(&svc, "ring-b"), Some(call.clone()));
        assert!(!call.active && call.call_type == "video");
        // GetByID for the caller, then the receiver.
        assert_eq!(*svc.backend.lookups.lock().unwrap(), ["ring-a", "ring-b"]);

        // One frame for the receiver, then one for the caller, each on all
        // of that user's connections.
        let (to_b, to_a) = (b1.take(), a1.take());
        assert_eq!((to_a.len(), to_b.len()), (1, 1));
        assert_eq!((a2.take(), b2.take()), (to_a.clone(), to_b.clone()));
        assert!(to_b[0].seq < to_a[0].seq);
        let user = |id: &str| User {
            username: format!("name of {id}"),
            ..User::default()
        };
        let announced = broadcast_json(&call, &user("ring-a"), &user("ring-b"));
        for got in [&to_a[0], &to_b[0]] {
            assert_eq!((got.op.as_str(), &got.d), ("p2p_call_initiate", &announced));
        }
        assert!(svc.lock().timers.contains_key(&call.id));

        // The deadline: the caller hears it first, then the receiver.
        let (end_a, end_b) = (a1.next().await, b1.next().await);
        assert!(rung.elapsed() >= RING, "ended after {:?}", rung.elapsed());
        assert!(end_a.seq < end_b.seq);
        let ended = end_json(&call.id, "no_answer");
        for got in [&end_a, &end_b] {
            assert_eq!((got.op.as_str(), &got.d), ("p2p_call_end", &ended));
        }
        assert_eq!((a2.next().await, b2.next().await), (end_a, end_b));

        // The missed-call job is the receiver's; both are free again.
        for _ in 0..200 {
            if !svc.backend.enqueued.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *svc.backend.enqueued.lock().unwrap(),
            [("ring-b".to_string(), call.id.clone())]
        );
        {
            let st = svc.lock();
            assert!(st.calls.is_empty() && st.user_calls.is_empty() && st.timers.is_empty());
        }
        assert!(svc.backend.logged.lock().unwrap().is_empty());
        assert!(outsider.take().is_empty());
        svc.initiate_call("ring-b", "ring-a", "voice")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_answer_on_one_device_reaches_all_and_outlives_the_deadline() {
        const RING: Duration = Duration::from_millis(300);
        let svc = service(Fake::default(), RING);
        let (mut a1, mut a2) = (device("answer-a"), device("answer-a"));
        let (mut b1, mut b2) = (device("answer-b"), device("answer-b"));
        svc.initiate_call("answer-a", "answer-b", "voice")
            .await
            .unwrap();
        let id = call_of(&svc, "answer-a").unwrap().id;
        for d in [&mut a1, &mut a2, &mut b1, &mut b2] {
            assert_eq!(d.take().len(), 1);
        }

        assert_eq!(
            svc.accept_call("answer-a", &id).unwrap_err().message(),
            "forbidden: only receiver can accept"
        );
        svc.accept_call("answer-b", &id).unwrap();
        // The caller first; then every device of the receiver, the one that
        // did not answer included ("answered elsewhere").
        let (to_a, to_b) = (a1.take(), b1.take());
        assert_eq!((to_a.len(), to_b.len()), (1, 1));
        assert_eq!((a2.take(), b2.take()), (to_a.clone(), to_b.clone()));
        assert!(to_a[0].seq < to_b[0].seq);
        for got in [&to_a[0], &to_b[0]] {
            assert_eq!(
                (got.op.as_str(), got.d.clone()),
                ("p2p_call_accept", call_id_json(&id))
            );
        }
        assert!(svc.lock().timers.is_empty());

        // The ring deadline passes: nothing ends, nothing is mailed.
        tokio::time::sleep(RING * 3).await;
        assert!(call_of(&svc, "answer-b").is_some_and(|c| c.active));
        for d in [&mut a1, &mut a2, &mut b1, &mut b2] {
            assert!(d.take().is_empty());
        }
        assert!(svc.backend.enqueued.lock().unwrap().is_empty());
        assert_eq!(svc.expire_ringing_call(&id).await, Expiry::Stale);

        // A signal goes to the other party's devices only.
        svc.relay_signal("answer-a", &legacy_for(&id, "offer"))
            .unwrap();
        let relayed = b1.take();
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].op, "p2p_signal");
        assert_eq!(relayed[0].d, legacy_for(&id, "offer").to_json());
        assert_eq!(b2.take(), relayed);
        assert!(a1.take().is_empty() && a2.take().is_empty());

        // The hang-up too.
        svc.end_call("answer-b", &id).unwrap();
        let ended = a1.take();
        assert_eq!(ended.len(), 1);
        assert_eq!(
            (ended[0].op.as_str(), ended[0].d.clone()),
            ("p2p_call_end", call_id_json(&id))
        );
        assert_eq!(a2.take(), ended);
        assert!(b1.take().is_empty() && b2.take().is_empty());
        assert!(svc.lock().calls.is_empty());
    }

    fn legacy_for(call_id: &str, kind: &str) -> Signal {
        Signal {
            call_id: call_id.into(),
            ..legacy(kind)
        }
    }

    #[tokio::test]
    async fn decline_and_cancel_stop_the_ring_for_the_other_party_only() {
        const RING: Duration = Duration::from_millis(300);
        let svc = service(Fake::default(), RING);
        let (mut a1, mut a2) = (device("decline-a"), device("decline-a"));
        let (mut b1, mut b2) = (device("decline-b"), device("decline-b"));
        for by in ["decline-b", "decline-a"] {
            svc.initiate_call("decline-a", "decline-b", "voice")
                .await
                .unwrap();
            let id = call_of(&svc, "decline-a").unwrap().id;
            for d in [&mut a1, &mut a2, &mut b1, &mut b2] {
                assert_eq!(d.take().len(), 1);
            }
            svc.decline_call(by, &id).unwrap();
            let (to_a, to_b) = (a1.take(), b1.take());
            assert_eq!((a2.take(), b2.take()), (to_a.clone(), to_b.clone()));
            // The receiver's other device is not told by a decline, nor the
            // caller's by a cancel.
            let (told, silent) = if by == "decline-b" {
                (to_a, to_b)
            } else {
                (to_b, to_a)
            };
            assert!(silent.is_empty(), "{by}");
            assert_eq!(told.len(), 1, "{by}");
            assert_eq!(
                (told[0].op.as_str(), told[0].d.clone()),
                ("p2p_call_decline", call_id_json(&id))
            );
            assert!(svc.lock().timers.is_empty());
        }
        // Neither ring times out afterwards.
        tokio::time::sleep(RING * 3).await;
        for d in [&mut a1, &mut a2, &mut b1, &mut b2] {
            assert!(d.take().is_empty());
        }
        assert!(svc.backend.enqueued.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_party_whose_last_device_left_ends_the_call_for_the_other() {
        const RING: Duration = Duration::from_millis(300);
        let svc = service(Fake::default(), RING);
        let (mut b1, mut b2) = (device("left-b"), device("left-b"));
        let mut rows = Vec::new();
        // The caller leaves a ringing call; the receiver leaves an active
        // one; in both the other party is connected on two devices.
        for (leaver, answered) in [("left-a", false), ("left-b", true), ("left-a", true)] {
            let (mut a1, mut a2) = (device("left-a"), device("left-a"));
            svc.initiate_call("left-a", "left-b", "voice")
                .await
                .unwrap();
            let id = call_of(&svc, "left-a").unwrap().id;
            if answered {
                svc.accept_call("left-b", &id).unwrap();
            }
            for d in [&mut a1, &mut a2, &mut b1, &mut b2] {
                d.take();
            }

            svc.handle_disconnect("left-nobody");
            assert!(call_of(&svc, leaver).is_some());
            svc.handle_disconnect(leaver);
            rows.push((
                leaver.to_string(),
                "P2P call ended due to WS disconnect".to_string(),
                vec![("call_id".to_string(), id.clone())],
            ));
            let (to_a, to_b) = (a1.take(), b1.take());
            assert_eq!((a2.take(), b2.take()), (to_a.clone(), to_b.clone()));
            let (told, silent) = if leaver == "left-a" {
                (to_b, to_a)
            } else {
                (to_a, to_b)
            };
            assert!(silent.is_empty(), "{leaver}");
            assert_eq!(told.len(), 1, "{leaver}");
            assert_eq!(
                (told[0].op.as_str(), told[0].d.clone()),
                ("p2p_call_end", end_json(&id, "disconnect"))
            );
            {
                let st = svc.lock();
                assert!(st.calls.is_empty() && st.user_calls.is_empty() && st.timers.is_empty());
            }
            // Leaving again ends nothing more.
            svc.handle_disconnect(leaver);
            svc.handle_disconnect("left-b");
        }
        assert_eq!(*svc.backend.logged.lock().unwrap(), rows);
        // The ring of the first call does not time out afterwards.
        tokio::time::sleep(RING * 3).await;
        assert!(b1.take().is_empty() && b2.take().is_empty());
        assert!(svc.backend.enqueued.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn who_may_ring_whom() {
        let svc = service(Fake::default(), NEVER);
        let (mut a, mut b, mut c1, mut c2) = (
            device("busy-a"),
            device("busy-b"),
            device("busy-c"),
            device("busy-c"),
        );
        assert_eq!(
            svc.initiate_call("busy-a", "busy-a", "voice").await,
            Err("bad request: cannot call yourself".into())
        );
        svc.initiate_call("busy-a", "busy-b", "voice")
            .await
            .unwrap();
        let ringing = (a.take(), b.take());
        // Either party of a ringing call is busy for a third user, who is
        // told so on every device, and neither can start another call.
        for busy in ["busy-a", "busy-b"] {
            assert_eq!(
                svc.initiate_call("busy-c", busy, "voice").await,
                Err("bad request: user is busy".into())
            );
            let told = c1.take();
            assert_eq!(told.len(), 1);
            assert_eq!(
                (told[0].op.as_str(), told[0].d.clone()),
                (
                    "p2p_call_busy",
                    Obj::new().str("receiver_id", busy).finish()
                )
            );
            assert_eq!(c2.take(), told);
            assert_eq!(
                svc.initiate_call(busy, "busy-c", "voice").await,
                Err("bad request: already in a call".into())
            );
        }
        assert!(a.take().is_empty() && b.take().is_empty() && c1.take().is_empty());
        assert_eq!(svc.lock().calls.len(), 1);
        assert_eq!((ringing.0.len(), ringing.1.len()), (1, 1));

        // No accepted friendship: nothing is reserved and nobody is read.
        let svc = service(
            Fake {
                strangers: true,
                ..Fake::default()
            },
            NEVER,
        );
        assert_eq!(
            svc.initiate_call("busy-a", "busy-b", "voice").await,
            Err("forbidden: not friends".into())
        );
        assert!(svc.lock().user_calls.is_empty());
        assert!(svc.backend.lookups.lock().unwrap().is_empty());
        assert!(a.take().is_empty() && b.take().is_empty());
    }

    #[tokio::test]
    async fn a_failed_user_lookup_frees_both_parties_and_is_logged() {
        let (mut a, mut b) = (device("lookup-a"), device("lookup-b"));
        for (failing, text, message, lookups) in [
            (
                "lookup-a",
                "failed to get user by id: boom password=hunter2",
                "P2P call initiate: caller lookup failed",
                vec!["lookup-a"],
            ),
            (
                "lookup-b",
                "not found",
                "P2P call initiate: receiver lookup failed",
                vec!["lookup-a", "lookup-b"],
            ),
        ] {
            let svc = service(
                Fake {
                    failing: HashMap::from([(failing.to_string(), text.to_string())]),
                    ..Fake::default()
                },
                Duration::from_millis(100),
            );
            // The error is GetByID's own.
            assert_eq!(
                svc.initiate_call("lookup-a", "lookup-b", "voice").await,
                Err(text.to_string())
            );
            assert_eq!(*svc.backend.lookups.lock().unwrap(), lookups);
            {
                let st = svc.lock();
                assert!(st.calls.is_empty() && st.user_calls.is_empty() && st.timers.is_empty());
            }
            // The row is the caller's, with the call that was given up and
            // pkg.ErrText of the error.
            let logged = svc.backend.logged.lock().unwrap().clone();
            assert_eq!(logged.len(), 1, "{failing}");
            let (user, logged_message, metadata) = &logged[0];
            assert_eq!(
                (user.as_str(), logged_message.as_str()),
                ("lookup-a", message)
            );
            let keys: Vec<&str> = metadata.iter().map(|(k, _)| k.as_str()).collect();
            let redacted = crate::redact::redact_secrets(text);
            if failing == "lookup-a" {
                assert_eq!(keys, ["call_id", "error"]);
                assert_eq!(redacted, "failed to get user by id: boom password=***");
            } else {
                assert_eq!(keys, ["call_id", "receiver_id", "error"]);
                assert_eq!(metadata[1].1, "lookup-b");
            }
            assert_eq!(metadata.last().unwrap().1, redacted);
            assert_eq!(metadata[0].1.len(), 36);
            // Nobody was rung, and no deadline is left behind.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(a.take().is_empty() && b.take().is_empty());
            assert!(svc.backend.enqueued.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_call_that_ends_while_its_users_are_read_is_not_announced() {
        let svc = service(
            Fake {
                gate: Some(tokio::sync::Semaphore::new(0)),
                ..Fake::default()
            },
            Duration::from_millis(100),
        );
        let (mut a, mut b) = (device("early-a"), device("early-b"));
        let starting = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.initiate_call("early-a", "early-b", "voice").await })
        };
        // Both are reserved before the users are read.
        for _ in 0..500 {
            if !svc.backend.lookups.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = call_of(&svc, "early-b").expect("reserved").id;
        // The receiver's last device closes meanwhile.
        svc.handle_disconnect("early-b");
        svc.backend.gate.as_ref().unwrap().add_permits(2);
        assert_eq!(
            starting.await.unwrap(),
            Err("not found: call ended during initialization".into())
        );
        // The caller heard the end of a call that was never announced; no
        // invite and no deadline follow.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let told = a.take();
        assert_eq!(told.len(), 1);
        assert_eq!(
            (told[0].op.as_str(), told[0].d.clone()),
            ("p2p_call_end", end_json(&id, "disconnect"))
        );
        assert!(b.take().is_empty());
        assert!(svc.lock().timers.is_empty());
        assert!(svc.backend.enqueued.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_deadline_ends_a_ringing_call_once_and_reports_a_job_that_was_not_written() {
        for enqueue_fails in [false, true] {
            let svc = service(
                Fake {
                    enqueue_fails,
                    ..Fake::default()
                },
                NEVER,
            );
            let (mut a, mut b) = (device("expire-a"), device("expire-b"));
            svc.initiate_call("expire-a", "expire-b", "voice")
                .await
                .unwrap();
            let id = call_of(&svc, "expire-a").unwrap().id;
            let timer = svc.lock().timers[&id].clone();
            a.take();
            b.take();
            // expireRingingCall, as the timer calls it.
            let expected = if enqueue_fails {
                Expiry::EnqueueFailed
            } else {
                Expiry::Ended
            };
            assert_eq!(svc.expire_ringing_call(&id).await, expected);
            let (to_a, to_b) = (a.take(), b.take());
            assert_eq!((to_a.len(), to_b.len()), (1, 1));
            assert!(to_a[0].seq < to_b[0].seq);
            assert_eq!(to_b[0].d, end_json(&id, "no_answer"));
            assert_eq!(
                svc.backend.enqueued.lock().unwrap().len(),
                usize::from(!enqueue_fails)
            );
            // The deadline forgot its timer without stopping it, and a
            // second firing finds nothing.
            assert!(svc.lock().timers.is_empty());
            assert!(!timer.is_finished());
            timer.abort();
            assert_eq!(svc.expire_ringing_call(&id).await, Expiry::Stale);
            assert!(a.take().is_empty() && b.take().is_empty());
        }
    }

    /// An accept and the ring deadline at the same instant: exactly one
    /// wins, as p2pCallService.mu orders AcceptCall and expireRingingCall
    /// (p2p_call_service.go): either the call is active and the deadline
    /// finds it stale, or it ended unanswered and the accept is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_accept_racing_the_deadline_has_one_winner() {
        let svc = service(Fake::default(), NEVER);
        let (mut a, mut b) = (device("race-a"), device("race-b"));
        let (mut accepted, mut expired) = (0, 0);
        for _ in 0..200 {
            svc.initiate_call("race-a", "race-b", "voice")
                .await
                .unwrap();
            let id = call_of(&svc, "race-a").unwrap().id;
            svc.lock().timers.remove(&id).unwrap().abort();
            a.take();
            b.take();
            let gate = Arc::new(tokio::sync::Barrier::new(2));
            let (s1, g1, i1) = (svc.clone(), gate.clone(), id.clone());
            let accept = tokio::spawn(async move {
                g1.wait().await;
                s1.accept_call("race-b", &i1)
            });
            let (s2, g2, i2) = (svc.clone(), gate.clone(), id.clone());
            let expire = tokio::spawn(async move {
                g2.wait().await;
                s2.expire_ringing_call(&i2).await
            });
            let (accept, expire) = (accept.await.unwrap(), expire.await.unwrap());
            let ops = |frames: Vec<Got>| {
                frames
                    .into_iter()
                    .map(|g| g.op)
                    .collect::<Vec<String>>()
                    .join(",")
            };
            let (to_a, to_b) = (ops(a.take()), ops(b.take()));
            match (accept, expire) {
                (Ok(()), Expiry::Stale) => {
                    accepted += 1;
                    assert_eq!(
                        (to_a, to_b),
                        ("p2p_call_accept".to_string(), "p2p_call_accept".to_string())
                    );
                    svc.end_call("race-a", &id).unwrap();
                    b.take();
                }
                (Err(e), Expiry::Ended) => {
                    expired += 1;
                    assert_eq!(e.message(), "not found: call not found");
                    assert_eq!(
                        (to_a, to_b),
                        ("p2p_call_end".to_string(), "p2p_call_end".to_string())
                    );
                }
                other => panic!("both or neither won: {other:?}"),
            }
            assert!(call_of(&svc, "race-a").is_none() && call_of(&svc, "race-b").is_none());
        }
        // Which side wins is the scheduler's; both are expected to occur.
        eprintln!("accept won {accepted}, deadline won {expired}");
        assert_eq!(accepted + expired, 200);
    }

    #[tokio::test]
    async fn a_read_without_a_pool_connection_fails_as_gos_does() {
        // What this covers: the error each of Db's reads gives when the
        // pool cannot hand out a connection. Nothing listens on port 1: the
        // friendship read is "not friends" and a user read is GetByID's own
        // error, which InitiateCall cleans up after and logs. It does not
        // count acquires: that Db takes one connection per read is in its
        // code (Db::friends and Db::user each pass the pool), not proved
        // here.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        assert!(!accepted_friends(&pool, "a", "b").await);
        let text = user_by_id(&pool, "a").await.unwrap_err();
        assert!(
            text.starts_with("failed to get user by id: ") && text.len() > 26,
            "{text}"
        );
    }
}
