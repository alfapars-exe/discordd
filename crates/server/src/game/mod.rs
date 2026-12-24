//! WebSocket game activity and game join (services/game_activity_*.go,
//! game_join_service.go, game_join_policy.go, models/game_join_recipe.go,
//! game_activity_callback_wiring.go, game_join_offer_adapter.go).
//!
//! Everything is transient and per physical connection, as in Go: a
//! connection reports the game it runs (`game_activity_update`), the
//! service selects the newest live source per user, and publishes it only
//! to the viewers the privacy policy allows (accepted friends in the global
//! context, fellow members per server), revoking with `game: null` when a
//! grant ends. A host connection may offer a CS2 lobby (`game_join_offer`),
//! which viewers turn into one-use tickets over /api/game-join/*.
//!
//! The hub calls `hub_connect`, `hub_update`, `hub_disconnect`,
//! `hub_snapshot` and `hub_offer` in the user's ordered callback chain; the
//! domains call the invalidation hooks (`policy_changed`,
//! `relationship_changed`, `membership_added`, `membership_removed`,
//! `server_deleted`). Before `start` every hook does nothing.

pub mod activity;
pub mod join;
pub mod privacy;
pub mod recipe;
pub mod wire;

use crate::goresp::{GoError, Sentinel};
use crate::web::App;
use sqlx::PgPool;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

struct Game {
    pool: PgPool,
    app: Arc<App>,
}

static GAME: OnceLock<Game> = OnceLock::new();

/// NewGameActivityService + Start (registerGameActivityCallbacks): installs
/// the service and its 10 s expiry/reconcile worker.
pub fn start(pool: PgPool, app: Arc<App>) {
    if GAME.set(Game { pool, app }).is_ok() {
        let worker = tokio::spawn(async {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                activity::expire_and_reconcile(Cx::callback()).await;
            }
        });
        *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
    }
}

static WORKER: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>> = std::sync::Mutex::new(None);

/// GameActivityService.Stop: the expiry worker is cancelled and waited for.
pub async fn stop() {
    let worker = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(worker) = worker {
        worker.abort();
        let _ = worker.await;
    }
}

fn pool() -> Option<PgPool> {
    GAME.get().map(|g| g.pool.clone())
}

fn app() -> Option<Arc<App>> {
    GAME.get().map(|g| g.app.clone())
}

/// The game activity epoch (the hub's, shown in `ready`).
fn epoch() -> &'static str {
    crate::hub::game_activity_epoch()
}

/// A context.Context's deadline: BroadcastContext (5 s) for the hub
/// callbacks and the worker, none for an HTTP request.
#[derive(Clone, Copy)]
pub struct Cx {
    until: Option<tokio::time::Instant>,
}

impl Cx {
    pub fn callback() -> Cx {
        Cx {
            until: Some(tokio::time::Instant::now() + Duration::from_secs(5)),
        }
    }
    pub fn request() -> Cx {
        Cx { until: None }
    }
    /// ctx.Err() != nil.
    fn err(&self) -> bool {
        self.until.is_some_and(|u| tokio::time::Instant::now() >= u)
    }
    /// A database read under the context: past the deadline it fails, the
    /// wait for a pool connection included. The caller goes on as Go does
    /// after such a failure (an update still withdraws what was published).
    async fn read<T>(&self, work: impl Future<Output = Result<T, GoError>>) -> Result<T, GoError> {
        match self.until {
            None => work.await,
            Some(_) if self.err() => Err(deadline()),
            Some(until) => tokio::time::timeout_at(until, work)
                .await
                .unwrap_or_else(|_| Err(deadline())),
        }
    }
}

/// context.DeadlineExceeded.
fn deadline() -> GoError {
    GoError::chain(Sentinel::Internal, "context deadline exceeded")
}

/// targetLocks: 64 FNV-32a stripes that serialize one target's updates,
/// reconciliations and join admissions (held across database reads).
static TARGET_LOCKS: LazyLock<[tokio::sync::Mutex<()>; 64]> =
    LazyLock::new(|| std::array::from_fn(|_| tokio::sync::Mutex::new(())));

async fn lock_target(user: &str) -> tokio::sync::MutexGuard<'static, ()> {
    let mut h: u32 = 0x811c_9dc5;
    for b in user.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    TARGET_LOCKS[(h % 64) as usize].lock().await
}

/// lockTargetContext: None once the context has ended. Only the worker's
/// pass gives up on a lock; Go's other callers wait for it as `lock_target`.
async fn lock_target_until(cx: Cx, user: &str) -> Option<tokio::sync::MutexGuard<'static, ()>> {
    let guard = match cx.until {
        None => lock_target(user).await,
        Some(until) => tokio::time::timeout_at(until, lock_target(user))
            .await
            .ok()?,
    };
    (!cx.err()).then_some(guard)
}

fn now() -> i128 {
    crate::gotime::now_nanos()
}

// ---------------------------------------------------------------- hub side

/// OnGameActivityConnect.
pub async fn hub_connect(user: String, connection: u64) {
    if GAME.get().is_some() {
        activity::connect(&user, connection).await;
    }
}

/// OnGameActivityUpdate (sequence from the connection's activity counter).
pub async fn hub_update(
    user: String,
    connection: u64,
    sequence: u64,
    game: Option<wire::ClientGame>,
) {
    if GAME.get().is_some() {
        activity::update(Cx::callback(), &user, connection, sequence, game).await;
    }
}

/// OnGameActivityDisconnect.
pub async fn hub_disconnect(user: String, connection: u64) {
    if GAME.get().is_some() {
        activity::disconnect(Cx::callback(), &user, connection).await;
    }
}

/// OnGameActivitySnapshot (after `ready`).
pub async fn hub_snapshot(user: String) {
    if GAME.get().is_some() {
        activity::snapshot(Cx::callback(), &user).await;
    }
}

/// gameJoinOfferCallback's decode (server/game_join_offer_adapter.go:19-28):
/// json.Marshal of the frame's `d`, at most 2048 bytes, decoded strictly.
/// None means no answer. It walks the whole client-supplied `d`, so the hub
/// runs it where the frame was read and queues only its result.
pub fn decode_offer_data(data: Option<&str>) -> Option<wire::OfferInput> {
    let normalized = wire::remarshal(data)?;
    wire::decode_offer(&normalized)
}

/// OnGameJoinOffer through gameJoinOfferCallback, with the input
/// `decode_offer_data` read: the `game_join_offer_state` data, or None for
/// no answer.
pub async fn hub_offer(user: String, connection: u64, input: wire::OfferInput) -> Option<String> {
    GAME.get()?;
    Some(join::set_offer(Cx::callback(), &user, connection, input).await)
}

// ---------------------------------------------------------------- invalidation

/// GameActivityService.PolicyChanged (preferences, presence visibility).
pub async fn policy_changed(user: &str, cx: Cx) {
    if GAME.get().is_some() {
        activity::reconcile_target(cx, user).await;
    }
}

/// GameActivityService.RelationshipChanged.
pub async fn relationship_changed(a: String, b: String) {
    if GAME.get().is_none() {
        return;
    }
    let cx = Cx::request();
    if !a.is_empty() {
        activity::reconcile_target(cx, &a).await;
    }
    if !b.is_empty() && b != a {
        activity::reconcile_target(cx, &b).await;
    }
}

/// GameActivityService.MembershipAdded.
pub async fn membership_added(server: String, user: String) {
    if GAME.get().is_some() {
        activity::membership_added(Cx::request(), &server, &user).await;
    }
}

/// GameActivityService.MembershipRemoved.
pub async fn membership_removed(server: String, user: String) {
    if GAME.get().is_some() {
        activity::membership_removed(Cx::request(), &server, &user).await;
    }
}

/// GameActivityService.ServerDeleted.
pub async fn server_deleted(server: String) {
    if GAME.get().is_some() {
        activity::server_deleted(&server).await;
    }
}

/// Runs a hook in the background, where Go runs it inline in a request
/// whose code here cannot wait (the hub seams are synchronous).
pub fn spawn(job: impl std::future::Future<Output = ()> + Send + 'static) {
    if GAME.get().is_some() && tokio::runtime::Handle::try_current().is_ok() {
        tokio::spawn(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One deadline for every read of a callback, and for the worker's wait
    /// for a target; a request has none of its own.
    #[tokio::test(start_paused = true)]
    async fn a_callback_has_one_deadline() {
        let start = tokio::time::Instant::now();
        let cx = Cx::callback();
        let never = || std::future::pending::<Result<(), GoError>>();
        assert!(cx.read(never()).await.is_err());
        assert!(cx.read(never()).await.is_err());
        assert!(cx.read(async { Ok(()) }).await.is_err());
        let _held = lock_target("deadline-test").await;
        assert!(lock_target_until(cx, "deadline-test").await.is_none());
        assert!(start.elapsed() < Duration::from_millis(5050));

        let free = Cx::request();
        let request = free.read(never());
        let hour = Duration::from_secs(3600);
        assert!(tokio::time::timeout(hour, request).await.is_err());
    }
}
