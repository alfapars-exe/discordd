//! The voice service of services/voice_*.go: in-memory voice sessions, the
//! LiveKit tokens and RoomService calls, the WebSocket voice ops, the
//! LiveKit webhook and the background voice jobs.

pub mod collector;
pub mod entrance;
pub mod fanout;
pub mod handlers;
pub mod lifecycle;
pub mod livekit;
pub mod localtime;
pub mod metrics;
pub mod ops;
pub mod repo;
pub mod state;
pub mod stream;
pub mod token;
pub mod webhook;
pub mod wire;

use sqlx::PgPool;
use std::sync::{Arc, Mutex, OnceLock};

/// The process-wide configuration and handles of the voice service.
pub struct Voice {
    pub pool: PgPool,
    pub key: [u8; 32],
    /// cfg.LiveKit (the group-call LiveKit).
    pub livekit_url: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    /// cfg.AllowLiveKitInstanceCreation.
    pub allow_instance_creation: bool,
    pub audit: crate::audit::Audit,
    pub app_log: crate::admin::applog::AppLog,
    /// voiceService.mu and what it guards.
    st: Mutex<state::State>,
}

impl Voice {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool: PgPool,
        key: [u8; 32],
        livekit_url: String,
        livekit_key: String,
        livekit_secret: String,
        allow_instance_creation: bool,
        audit: crate::audit::Audit,
        app_log: crate::admin::applog::AppLog,
    ) -> Voice {
        Voice {
            pool,
            key,
            livekit_url,
            livekit_key,
            livekit_secret,
            allow_instance_creation,
            audit,
            app_log,
            st: Mutex::new(state::State::default()),
        }
    }
}

static VOICE: OnceLock<Arc<Voice>> = OnceLock::new();

/// Installs the voice service (once, at startup) and starts its workers:
/// the state fanout, the activity writer, the orphan sweep (5 s) and the
/// AFK checker (30 s).
pub fn init(voice: Voice) -> Arc<Voice> {
    let v = Arc::new(voice);
    if VOICE.set(v.clone()).is_ok() {
        fanout::start(v.pool.clone());
        ops::start_activity_writer(v.clone());
        let sweeps = vec![
            lifecycle::start_orphan_sweep(v.clone()),
            lifecycle::start_afk_checker(v.clone()),
        ];
        *MAINTENANCE.lock().unwrap_or_else(|e| e.into_inner()) = sweeps;
    }
    v
}

/// The orphan sweep and the AFK checker.
static MAINTENANCE: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

/// StopMaintenance: both sweeps are cancelled, then both are waited for.
/// Sessions in rooms are untouched.
pub async fn stop_maintenance() {
    let sweeps = std::mem::take(&mut *MAINTENANCE.lock().unwrap_or_else(|e| e.into_inner()));
    for sweep in &sweeps {
        sweep.abort();
    }
    for sweep in sweeps {
        let _ = sweep.await;
    }
}

/// registerVoiceCallbacks' stop function: the voice activity writer drains.
pub async fn stop_activity_writer() {
    ops::stop_activity_writer().await;
}

/// ShutdownVoiceStateFanout.
pub async fn shutdown_fanout() {
    fanout::shutdown().await;
}

/// ShutdownUsageProducers.
pub async fn shutdown_usage_producers() {
    lifecycle::usage_producers_wait().await;
}

/// ShutdownVoiceSessions, on a graceful stop: StopMaintenance and
/// ShutdownUsageProducers again (both are no-ops by then), then every
/// remaining session is credited and evicted.
pub async fn shutdown() {
    stop_maintenance().await;
    shutdown_usage_producers().await;
    if let Some(v) = get() {
        v.shutdown().await;
    }
}

/// GetScreenShareStats: (streamers, viewers).
pub fn screen_share_stats() -> (usize, usize) {
    get().map(|v| v.screen_share_stats()).unwrap_or((0, 0))
}

/// The music bot's identity in LiveKit rooms (musicBotIdentity).
pub const MUSIC_BOT_USER_ID: &str = "__music_bot__";

type ChannelHook = Box<dyn Fn(&str) + Send + Sync>;
static MUSIC_STOP: OnceLock<ChannelHook> = OnceLock::new();

/// Installs the music bot's StopAllForChannel (the music port owns it).
pub fn set_music_stop_hook(hook: ChannelHook) {
    let _ = MUSIC_STOP.set(hook);
}

/// musicStopper.StopAllForChannel when the last listener leaves.
pub fn music_stop_all_for_channel(channel: &str) {
    if let Some(hook) = MUSIC_STOP.get() {
        hook(channel);
    }
}

/// The PermissionInvalidator call sites (InvalidateUser / InvalidateAll):
/// the channel and server permission caches are dropped first, then the
/// channel cache's afterInvalidation hook (recheckVoiceAccess) runs; Go runs
/// both synchronously inside the request that changed roles, membership or
/// ownership. An empty user is InvalidateAll and rechecks every session.
pub async fn permissions_invalidated(user: &str) {
    crate::permcache::invalidate_permissions(user);
    if let Some(v) = get() {
        v.recheck_access(user, "").await;
    }
}

/// `permissions_invalidated` for a caller that still holds a pooled
/// connection: the recheck reads on that connection instead of taking a
/// second one from the pool. In Go the caller's statement has already given
/// its connection back when the invalidation runs, so a request never needs
/// two at once; here eight such requests would each wait for a ninth
/// connection, starve the pool for the acquire timeout and then skip the
/// recheck. The connection must not be inside a transaction.
pub async fn permissions_invalidated_on(conn: &mut sqlx::PgConnection, user: &str) {
    crate::permcache::invalidate_permissions(user);
    if let Some(v) = get() {
        v.recheck_access_on(conn, user, "").await;
    }
}

/// The voice service, when started.
pub fn get() -> Option<Arc<Voice>> {
    VOICE.get().cloned()
}

/// strconv.ParseBool after TrimSpace, with the fallback for an empty or
/// invalid value (getBoolEnv).
pub fn env_bool(raw: Option<String>, fallback: bool) -> bool {
    let Some(raw) = raw else { return fallback };
    match raw.trim() {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
        "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
        _ => fallback,
    }
}
