//! services/music_bot_service.go, music_bot_queue.go, music_control.go,
//! music_restored_queue.go, music_access_scope.go, music_audience.go,
//! music_requester_privacy.go, music_bot_clock.go, music_worker_lifecycle.go
//! and the control flow of music_bot_pipeline.go (playLoop, nextTrack,
//! repeat, seek replay, idle leave). The LiveKit connect and the per-track
//! audio pipeline are the [`MusicMedia`] boundary.
//!
//! Locks follow Go's order: the channel lifecycle stripe, then the bot's
//! session lock, then its state lock (`st`, never held across an await);
//! the service maps lock is never held together with a bot state lock
//! except where Go holds both (publisher ownership checks).

use super::metadata::{self, Failure, Reason};
use super::repo::{self, Commit, Operation};
use super::{
    ConnectRequest, Head, MAX_QUEUE_LEN, MediaRoom, MusicErr, MusicMedia, MusicVoice, Session,
    State, Track, VoiceState, go_uuid_parse, new_uuid,
};
use crate::goresp::{Sentinel, json_string};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, SystemTime};
use tokio::sync::{Notify, OwnedMutexGuard};

/// idleLeaveAfter.
const IDLE_LEAVE_AFTER: Duration = Duration::from_secs(5 * 60);
/// sessionRepoTimeout.
const SESSION_REPO_TIMEOUT: Duration = Duration::from_secs(5);
/// maxConcurrentMusicExtractions.
const MAX_EXTRACTIONS: usize = 4;
/// maxConsecutiveTrackFailures.
const MAX_TRACK_FAILURES: u32 = 3;
#[allow(dead_code)]
const DELETED_REQUESTER: &str = "Deleted User";

fn errf(s: Sentinel, detail: &str) -> MusicErr {
    MusicErr::new(s, detail)
}

/// errBotStoppedExplicitly.
fn stopped_explicitly() -> MusicErr {
    errf(Sentinel::BadRequest, "music bot was stopped")
}

/// errBotStopping.
fn bot_stopping() -> MusicErr {
    MusicErr::Internal("music bot is stopping".into())
}

fn is_bot_stopping(e: &MusicErr) -> bool {
    matches!(e, MusicErr::Internal(m) if m.ends_with("music bot is stopping"))
}

// ---------------------------------------------------------------- cancellation

/// A context's cancel function and Done channel.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<(AtomicBool, Notify)>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.0.store(true, Ordering::SeqCst);
        self.0.1.notify_waiters();
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.0.load(Ordering::SeqCst)
    }
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.1.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

// ---------------------------------------------------------------- the call context

/// The trusted per-request values Go carries in a context.Context: the
/// access re-check (WithMusicAccessCheck), a pending guarded play, the
/// reconnect marker and the bot this attempt created.
#[derive(Clone, Default)]
pub struct Call {
    pub access: Option<Arc<AccessScope>>,
    pub pending: Option<Arc<Pending>>,
    pub reconnect: bool,
}

pub type AccessCheck = Box<dyn Fn() -> super::BoxFut<'static, Result<(), MusicErr>> + Send + Sync>;

pub struct AccessScope {
    check: AccessCheck,
    created: Mutex<Option<Weak<Bot>>>,
}

impl AccessScope {
    pub fn new(check: AccessCheck) -> Arc<AccessScope> {
        Arc::new(AccessScope {
            check,
            created: Mutex::new(None),
        })
    }
}

/// musicPendingCommand.
pub struct Pending {
    pub op: Operation,
    pub result: Mutex<Option<String>>,
}

impl Call {
    /// RecheckMusicAccess.
    pub async fn recheck(&self) -> Result<(), MusicErr> {
        let Some(scope) = &self.access else {
            return Ok(());
        };
        match tokio::time::timeout(SESSION_REPO_TIMEOUT, (scope.check)()).await {
            Ok(r) => r,
            Err(_) => Err(MusicErr::Internal("context deadline exceeded".into())),
        }
    }
    fn mark_created(&self, bot: &Arc<Bot>) {
        if let Some(scope) = &self.access {
            *scope.created.lock().unwrap() = Some(Arc::downgrade(bot));
        }
    }
    fn owns(&self, bot: &Arc<Bot>) -> bool {
        self.access.as_ref().is_some_and(|s| {
            s.created
                .lock()
                .unwrap()
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|b| Arc::ptr_eq(&b, bot))
        })
    }
}

// ---------------------------------------------------------------- the bot

/// botInstance.
pub struct Bot {
    pub channel_id: String,
    pub server_id: String,
    pub room_name: String,
    session: Arc<tokio::sync::Mutex<()>>,
    publication: tokio::sync::Mutex<()>,
    published_active: AtomicBool,
    st: Mutex<BotState>,
    /// None until connectBotToRoom finished; then its result.
    ready: tokio::sync::watch::Sender<Option<Result<(), MusicErr>>>,
    stopping: AtomicBool,
    explicit_stop: AtomicBool,
}

#[derive(Default)]
struct BotState {
    room: Option<Arc<dyn MediaRoom>>,
    /// The last requester (id, name).
    user: Option<(String, String)>,
    queue: Vec<Track>,
    session_id: String,
    revision: u64,
    repeat_mode: String,
    current: Option<Track>,
    started_at: Option<SystemTime>,
    elapsed: Duration,
    is_paused: bool,
    loop_running: bool,
    cancel: Option<CancelToken>,
    skip_flag: bool,
    seek_requested: bool,
    seek_target: Duration,
    playback_offset: Duration,
    stop_flag: bool,
    idle_gen: u64,
    idle_task: Option<tokio::task::AbortHandle>,
}

impl BotState {
    /// killRequestedLocked.
    fn kill_requested(&self, stopping: bool) -> bool {
        self.skip_flag || self.seek_requested || self.stop_flag || stopping
    }
    /// cancelIdleTimer.
    fn cancel_idle_timer(&mut self) {
        self.idle_gen += 1;
        if let Some(t) = self.idle_task.take() {
            t.abort();
        }
    }
    /// Skip/Seek/Stop's kill of the running pipeline.
    fn kill_pipeline(&self) {
        if let Some(c) = &self.cancel {
            c.cancel();
        }
    }
}

impl Bot {
    fn new(channel_id: &str, server_id: &str) -> Bot {
        Bot {
            channel_id: channel_id.into(),
            server_id: server_id.into(),
            room_name: format!("{server_id}:{channel_id}"),
            session: Arc::new(tokio::sync::Mutex::new(())),
            publication: tokio::sync::Mutex::new(()),
            published_active: AtomicBool::new(false),
            st: Mutex::new(BotState {
                repeat_mode: "off".into(),
                ..BotState::default()
            }),
            ready: tokio::sync::watch::channel(None).0,
            stopping: AtomicBool::new(false),
            explicit_stop: AtomicBool::new(false),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, BotState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// waitReady.
    async fn wait_ready(&self) -> Result<(), MusicErr> {
        let mut rx = self.ready.subscribe();
        loop {
            if let Some(r) = rx.borrow_and_update().clone() {
                return r;
            }
            if rx.changed().await.is_err() {
                return Err(bot_stopping());
            }
        }
    }

    /// snapshotLocked.
    fn snapshot(&self, st: &BotState) -> State {
        State {
            session_id: st.session_id.clone(),
            channel_id: self.channel_id.clone(),
            server_id: self.server_id.clone(),
            is_active: st.room.is_some(),
            current_track: st.current.clone(),
            queue: st.queue.clone(),
            is_paused: st.is_paused,
            // Go marshals time.Now() with the local zone offset; this is UTC.
            started_at: st.started_at.map(|t| {
                crate::gotime::rfc3339_nanos(
                    t.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos() as i128),
                )
            }),
            elapsed_seconds: st.elapsed.as_secs_f64(),
            revision: st.revision,
            repeat_mode: st.repeat_mode.clone(),
        }
    }
}

/// The handle a [`MediaRoom`] gets for one track: cancellation, the pause
/// gate and the delivery clock (musicSampleController).
// Driven by a MusicMedia's audio pipeline; NoMedia never plays.
#[allow(dead_code)]
pub struct PlaybackCtl {
    pub cancel: CancelToken,
    bot: Arc<Bot>,
    service: Weak<Service>,
    next: Option<std::time::Instant>,
}

#[allow(dead_code)]
impl PlaybackCtl {
    /// musicSampleController.WriteSample: waits for the next frame slot,
    /// holding samples while paused or while `ready` is false, then calls
    /// `write`. Err(None) is a cancellation (Skip/Seek/Stop).
    pub async fn write_sample(
        &mut self,
        duration: Duration,
        ready: impl Fn() -> bool,
        write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), Option<String>> {
        let mut write = Some(write);
        loop {
            if self.cancel.is_cancelled() {
                return Err(None);
            }
            let step = {
                let mut st = self.bot.st();
                if st.kill_requested(self.bot.stopping()) {
                    return Err(None);
                }
                let paused = st.is_paused;
                let is_ready = ready();
                let now = std::time::Instant::now();
                if paused || !is_ready {
                    self.next = None;
                }
                let until = self
                    .next
                    .map(|n| n.saturating_duration_since(now))
                    .unwrap_or_default();
                if !paused && is_ready && until.is_zero() {
                    let deadline = match self.next {
                        Some(n) if now.saturating_duration_since(n) < duration => n,
                        _ => now,
                    };
                    let result = (write.take().expect("one write"))();
                    let first = st.started_at.is_none();
                    if result.is_ok() {
                        if first {
                            st.started_at = Some(SystemTime::now());
                        }
                        st.elapsed += duration;
                        self.next = Some(deadline + duration);
                    }
                    Err((result, first))
                } else if paused || !is_ready || until > Duration::from_millis(20) {
                    Ok(Duration::from_millis(20))
                } else {
                    Ok(until)
                }
            };
            let delay = match step {
                Ok(delay) => delay,
                Err((result, first)) => {
                    if result.is_ok()
                        && first
                        && let Some(svc) = self.service.upgrade()
                    {
                        svc.broadcast_state(&self.bot).await;
                    }
                    return result.map_err(Some);
                }
            };
            tokio::select! {
                _ = self.cancel.cancelled() => return Err(None),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    pub fn paused(&self) -> bool {
        self.bot.st().is_paused
    }
}

// ---------------------------------------------------------------- the service

struct Maps {
    bots: HashMap<String, Arc<Bot>>,
    restored: HashMap<String, Session>,
    shutting_down: bool,
}

/// The guarded (protocol 2) command (MusicCommand).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Command {
    pub session_id: String,
    pub request_id: String,
    pub expected_revision: Option<u64>,
    pub expected_queue_item_id: Option<String>,
    pub action: String,
    pub url: String,
    pub queue_item_id: String,
    pub queue_item_ids: Option<Vec<String>>,
    pub mode: String,
    pub seconds: i64,
}

impl Command {
    /// json.Marshal(struct{Action string; Command MusicCommand}).
    pub fn canonical(&self) -> String {
        let mut c = format!(
            "{{\"session_id\":{},\"request_id\":{},\"expected_revision\":",
            json_string(&self.session_id),
            json_string(&self.request_id)
        );
        match self.expected_revision {
            Some(r) => c.push_str(&r.to_string()),
            None => c.push_str("null"),
        }
        if let Some(q) = &self.expected_queue_item_id {
            c.push_str(&format!(",\"expected_queue_item_id\":{}", json_string(q)));
        }
        if !self.url.is_empty() {
            c.push_str(&format!(",\"url\":{}", json_string(&self.url)));
        }
        if !self.queue_item_id.is_empty() {
            c.push_str(&format!(
                ",\"queue_item_id\":{}",
                json_string(&self.queue_item_id)
            ));
        }
        if let Some(ids) = self.queue_item_ids.as_ref().filter(|v| !v.is_empty()) {
            let parts: Vec<String> = ids.iter().map(|i| json_string(i)).collect();
            c.push_str(&format!(",\"queue_item_ids\":[{}]", parts.join(",")));
        }
        if !self.mode.is_empty() {
            c.push_str(&format!(",\"mode\":{}", json_string(&self.mode)));
        }
        if self.seconds != 0 {
            c.push_str(&format!(",\"seconds\":{}", self.seconds));
        }
        c.push('}');
        format!(
            "{{\"Action\":{},\"Command\":{c}}}",
            json_string(&self.action)
        )
    }
}

/// musicBotService.
pub struct Service {
    pool: PgPool,
    voice: Arc<dyn MusicVoice>,
    media: Arc<dyn MusicMedia>,
    maps: RwLock<Maps>,
    lifecycle: Vec<tokio::sync::Mutex<()>>,
    publication: tokio::sync::RwLock<()>,
    extract_slots: AtomicUsize,
    request_locks: Mutex<HashMap<[u8; 32], RequestEntry>>,
    work: AtomicUsize,
    work_done: Notify,
    lifetime: CancelToken,
    me: Weak<Service>,
    idle_after: Duration,
    reconnect_delays: Vec<Duration>,
}

/// A request identity's lock and its waiter count.
type RequestEntry = (Arc<tokio::sync::Mutex<()>>, usize);

/// A unit of accepted music work (beginMusicWork); StopAll waits for all.
struct Work(Arc<Service>);

impl Drop for Work {
    fn drop(&mut self) {
        if self.0.work.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.work_done.notify_waiters();
        }
    }
}

/// What lockLiveBot returns held: the lifecycle stripe and the session.
struct LiveLock<'a> {
    bot: Arc<Bot>,
    lifecycle: Option<tokio::sync::MutexGuard<'a, ()>>,
    session: Option<OwnedMutexGuard<()>>,
}

impl Service {
    /// NewMusicBotService: the stored queues come back paused.
    pub async fn new(
        pool: PgPool,
        voice: Arc<dyn MusicVoice>,
        media: Arc<dyn MusicMedia>,
    ) -> Arc<Service> {
        Self::build(pool, voice, media, IDLE_LEAVE_AFTER).await
    }

    async fn build(
        pool: PgPool,
        voice: Arc<dyn MusicVoice>,
        media: Arc<dyn MusicMedia>,
        idle_after: Duration,
    ) -> Arc<Service> {
        let mut restored = HashMap::new();
        match repo::list(&pool).await {
            Ok(sessions) => {
                for s in sessions {
                    if !s.queue.is_empty() {
                        restored.insert(s.channel_id.clone(), s);
                    }
                }
            }
            Err(e) => {
                eprintln!("ERROR service.musicbot load paused music sessions err={e:?}");
                crate::logx::Rec::error("service.musicbot", "load paused music sessions")
                    .err("err", &e.text())
                    .forward();
            }
        }
        Arc::new_cyclic(|me| Service {
            pool,
            voice,
            media,
            maps: RwLock::new(Maps {
                bots: HashMap::new(),
                restored,
                shutting_down: false,
            }),
            lifecycle: (0..64).map(|_| tokio::sync::Mutex::new(())).collect(),
            publication: tokio::sync::RwLock::new(()),
            extract_slots: AtomicUsize::new(0),
            request_locks: Mutex::new(HashMap::new()),
            work: AtomicUsize::new(0),
            work_done: Notify::new(),
            lifetime: CancelToken::default(),
            me: me.clone(),
            idle_after,
            reconnect_delays: vec![
                Duration::ZERO,
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
            ],
        })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn voice(&self) -> Arc<dyn MusicVoice> {
        self.voice.clone()
    }

    fn arc(&self) -> Arc<Service> {
        self.me.upgrade().expect("service alive")
    }

    fn maps(&self) -> std::sync::RwLockReadGuard<'_, Maps> {
        self.maps.read().unwrap_or_else(|e| e.into_inner())
    }

    fn maps_mut(&self) -> std::sync::RwLockWriteGuard<'_, Maps> {
        self.maps.write().unwrap_or_else(|e| e.into_inner())
    }

    /// beginMusicWork.
    fn begin_work(&self) -> Option<Work> {
        let m = self.maps();
        if m.shutting_down {
            return None;
        }
        self.work.fetch_add(1, Ordering::SeqCst);
        Some(Work(self.arc()))
    }

    /// launchMusicWorker.
    pub(crate) fn launch<F>(&self, work: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Some(guard) = self.begin_work() else {
            return;
        };
        tokio::spawn(async move {
            work.await;
            drop(guard);
        });
    }

    /// channelLifecycleLock: FNV-1a over the channel id, 64 stripes.
    fn lifecycle(&self, channel_id: &str) -> &tokio::sync::Mutex<()> {
        let mut hash: u32 = 2_166_136_261;
        for b in channel_id.bytes() {
            hash ^= u32::from(b);
            hash = hash.wrapping_mul(16_777_619);
        }
        &self.lifecycle[(hash % 64) as usize]
    }

    fn lookup_bot(&self, channel_id: &str) -> Option<Arc<Bot>> {
        self.maps().bots.get(channel_id).cloned()
    }

    fn restored(&self, channel_id: &str) -> Option<Session> {
        self.maps().restored.get(channel_id).cloned()
    }

    // ------------------------------------------------------------ protocol 2

    /// CheckLegacyControl.
    pub async fn check_legacy_control(&self, channel_id: &str) -> Result<(), MusicErr> {
        if repo::head(&self.pool, channel_id).await?.is_some() {
            return Err(MusicErr::ProtocolRequired);
        }
        Ok(())
    }

    /// AdoptControl.
    pub async fn adopt_control(&self, channel_id: &str) -> Result<Head, MusicErr> {
        let channel = channel(&self.pool, channel_id).await?;
        if channel.1 != "voice" {
            return Err(MusicErr::bare(Sentinel::BadRequest));
        }
        let _lifecycle = self.lifecycle(channel_id).lock().await;
        let bot = self.lookup_bot(channel_id);
        let _session = match &bot {
            Some(b) => Some(b.session.clone().lock_owned().await),
            None => None,
        };
        let mut head = Head {
            channel_id: channel_id.into(),
            server_id: channel.0,
            session_id: new_uuid(),
            revision: 0,
            minimum_protocol: 2,
        };
        head.revision = match &bot {
            Some(b) => b.st().revision,
            None => self.restored(channel_id).map(|s| s.revision).unwrap_or(0),
        };
        let head = repo::adopt(&self.pool, &head).await?;
        if let Some(b) = &bot {
            b.st().session_id = head.session_id.clone();
        }
        if let Some(old) = self.maps_mut().restored.get_mut(channel_id) {
            old.session_id = head.session_id.clone();
        }
        Ok(head)
    }

    /// lockMusicRequest: identical request identities wait for each other.
    async fn lock_request(&self, key: [u8; 32]) -> RequestLock {
        let entry = {
            let mut locks = self.request_locks.lock().unwrap();
            let e = locks
                .entry(key)
                .or_insert_with(|| (Arc::new(tokio::sync::Mutex::new(())), 0));
            e.1 += 1;
            e.0.clone()
        };
        let guard = entry.lock_owned().await;
        RequestLock {
            service: self.arc(),
            key,
            _guard: guard,
        }
    }

    /// ApplyMusicCommand: the result JSON.
    pub async fn apply_command(
        &self,
        call: &Call,
        actor_id: &str,
        channel_id: &str,
        command: Command,
        before_new_work: Option<&(dyn Fn() -> Result<(), MusicErr> + Send + Sync)>,
    ) -> Result<String, MusicErr> {
        let Some(expected) = command.expected_revision else {
            return Err(MusicErr::ProtocolRequired);
        };
        if command.session_id.is_empty() || command.request_id.is_empty() {
            return Err(MusicErr::ProtocolRequired);
        }
        if expected >= i64::MAX as u64
            || !go_uuid_parse(&command.session_id)
            || !go_uuid_parse(&command.request_id)
        {
            return Err(MusicErr::bare(Sentinel::BadRequest));
        }
        use sha2::Digest;
        let digest = sha2::Sha256::digest(command.canonical().as_bytes());
        let op = Operation {
            actor_id: actor_id.into(),
            channel_id: channel_id.into(),
            session_id: command.session_id.clone(),
            request_id: command.request_id.clone(),
            expected_revision: expected,
            request_hash: digest.iter().map(|b| format!("{b:02x}")).collect(),
        };
        let key: [u8; 32] =
            sha2::Sha256::digest(format!("{actor_id}\0{channel_id}\0{}", command.request_id))
                .into();
        let _unlock = self.lock_request(key).await;
        if let Some(result) = repo::find_receipt(&self.pool, &op).await? {
            return Ok(result);
        }
        let Some(head) = repo::head(&self.pool, channel_id).await? else {
            return Err(MusicErr::ProtocolRequired);
        };
        if head.session_id != op.session_id || head.revision != op.expected_revision {
            return Err(MusicErr::bare(Sentinel::Conflict));
        }
        call.recheck().await?;
        if let Some(f) = before_new_work {
            f()?;
        }
        if command.action == "play" {
            let pending = Arc::new(Pending {
                op,
                result: Mutex::new(None),
            });
            let call = Call {
                pending: Some(pending.clone()),
                ..call.clone()
            };
            self.enqueue(&call, actor_id, channel_id, &command.url)
                .await?;
            let result = pending.result.lock().unwrap().clone();
            return Ok(result.unwrap_or_else(|| "null".into()));
        }
        self.apply_immediate(call, head, op, command).await
    }

    /// persistEnqueue (session lock held).
    async fn persist_enqueue(
        &self,
        call: &Call,
        bot: &Arc<Bot>,
        tracks: &[Track],
        actor: &str,
        skipped: bool,
    ) -> Result<(), MusicErr> {
        call.recheck().await?;
        let Some(pending) = &call.pending else {
            self.check_legacy_control(&bot.channel_id).await?;
            repo::save_enqueue(&self.pool, &self.session_snapshot(bot), actor).await?;
            self.refresh_requester_cache(bot).await;
            return Ok(());
        };
        let session = self.session_snapshot(bot);
        if session.session_id != pending.op.session_id {
            return Err(MusicErr::bare(Sentinel::Conflict));
        }
        let mut result = format!("{{\"added_tracks\":{}", super::tracks_json(tracks, false));
        if skipped {
            result.push_str(",\"may_have_skipped_tracks\":true");
        }
        result.push('}');
        let head = Head {
            channel_id: bot.channel_id.clone(),
            server_id: bot.server_id.clone(),
            session_id: session.session_id.clone(),
            revision: session.revision,
            minimum_protocol: 2,
        };
        let (receipt, replayed) = repo::commit(
            &self.pool,
            Commit {
                operation: &pending.op,
                next_head: head,
                session: Some(session),
                result,
            },
        )
        .await?;
        if replayed {
            return Err(MusicErr::bare(Sentinel::Conflict));
        }
        *pending.result.lock().unwrap() = Some(receipt);
        self.refresh_requester_cache(bot).await;
        Ok(())
    }

    /// applyImmediateMusicCommand.
    async fn apply_immediate(
        &self,
        call: &Call,
        mut head: Head,
        op: Operation,
        command: Command,
    ) -> Result<String, MusicErr> {
        let mut bot = None;
        if command.action == "restore" {
            if self.restored(&op.channel_id).is_none() {
                return Err(MusicErr::bare(Sentinel::NotFound));
            }
            bot = Some(
                self.get_or_create_bot(call, &head.server_id, &op.channel_id)
                    .await?,
            );
        }
        if let Err(e) = call.recheck().await {
            if let Some(b) = &bot {
                self.cleanup_attempt_bot(call, b).await;
            }
            return Err(e);
        }
        let _lifecycle = self.lifecycle(&op.channel_id).lock().await;
        if bot.is_none() {
            bot = self.lookup_bot(&op.channel_id);
        }
        if bot.is_none() && (command.action == "remove" || command.action == "reorder") {
            return self.edit_restored(call, head, op, command).await;
        }
        let _session = match &bot {
            Some(b) => Some(b.session.clone().lock_owned().await),
            None => None,
        };
        if let Err(e) = call.recheck().await {
            if let Some(b) = &bot {
                self.cleanup_attempt_bot_locked(call, b).await;
            }
            return Err(e);
        }
        let Some(b) = bot.clone() else {
            if command.action != "stop" {
                return Err(MusicErr::bare(Sentinel::NotFound));
            }
            return self.commit_stop(call, head, op, None).await;
        };
        let mut next;
        let mut start_loop = false;
        {
            let st = b.st();
            if b.stopping() || st.session_id != op.session_id || st.revision != op.expected_revision
            {
                return Err(MusicErr::bare(Sentinel::Conflict));
            }
            if matches!(
                command.action.as_str(),
                "skip" | "seek" | "pause" | "resume"
            ) {
                let current = st
                    .current
                    .as_ref()
                    .map(|t| t.queue_item_id.clone())
                    .unwrap_or_default();
                if command.expected_queue_item_id.as_deref() != Some(current.as_str()) {
                    return Err(MusicErr::bare(Sentinel::Conflict));
                }
            }
            next = Session {
                channel_id: b.channel_id.clone(),
                server_id: b.server_id.clone(),
                session_id: st.session_id.clone(),
                revision: st.revision + 1,
                repeat_mode: if st.repeat_mode.is_empty() {
                    "off".into()
                } else {
                    st.repeat_mode.clone()
                },
                queue: st.queue.clone(),
            };
            match command.action.as_str() {
                "stop" | "skip" | "pause" | "resume" => {}
                "seek" => {
                    let ok = st.current.as_ref().is_some_and(|t| {
                        t.duration_seconds > 0
                            && command.seconds >= 0
                            && command.seconds < t.duration_seconds
                    });
                    if !ok {
                        return Err(MusicErr::bare(Sentinel::BadRequest));
                    }
                }
                "repeat" => {
                    if !matches!(command.mode.as_str(), "off" | "one" | "all") {
                        return Err(MusicErr::bare(Sentinel::BadRequest));
                    }
                    next.repeat_mode = command.mode.clone();
                }
                "remove" => {
                    let Some(i) = next
                        .queue
                        .iter()
                        .position(|t| t.queue_item_id == command.queue_item_id)
                    else {
                        return Err(MusicErr::bare(Sentinel::NotFound));
                    };
                    next.queue.remove(i);
                }
                "reorder" => {
                    let ids = command.queue_item_ids.clone().unwrap_or_default();
                    next.queue = reorder_strict(&next.queue, &ids)
                        .ok_or_else(|| MusicErr::bare(Sentinel::BadRequest))?;
                }
                "shuffle" => shuffle(&mut next.queue),
                "restore" => start_loop = !st.loop_running,
                _ => return Err(MusicErr::bare(Sentinel::BadRequest)),
            }
            if let Some(cur) = &st.current
                && command.action != "skip"
            {
                next.queue.insert(0, cur.clone());
            }
        }
        if command.action == "stop" {
            return self.commit_stop(call, head, op, Some(&b)).await;
        }
        head.revision = op.expected_revision + 1;
        let persisted = (!next.queue.is_empty()).then(|| next.clone());
        if let Err(e) = call.recheck().await {
            self.cleanup_attempt_bot_locked(call, &b).await;
            return Err(e);
        }
        let (result, replayed) = match repo::commit(
            &self.pool,
            Commit {
                operation: &op,
                next_head: head.clone(),
                session: persisted,
                result: "{\"status\":\"ok\"}".into(),
            },
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                self.cleanup_attempt_bot_locked(call, &b).await;
                return Err(e);
            }
        };
        if replayed {
            return Ok(result);
        }
        {
            let mut st = b.st();
            st.revision = head.revision;
            if matches!(command.action.as_str(), "remove" | "reorder" | "shuffle")
                && st.current.is_some()
            {
                next.queue.remove(0);
            }
            match command.action.as_str() {
                "skip" => {
                    st.skip_flag = true;
                    st.kill_pipeline();
                }
                "pause" => st.is_paused = true,
                "resume" => st.is_paused = false,
                "seek" => {
                    st.seek_target = Duration::from_secs(command.seconds as u64);
                    st.seek_requested = true;
                    st.kill_pipeline();
                }
                "repeat" => st.repeat_mode = command.mode.clone(),
                "remove" | "reorder" | "shuffle" => st.queue = next.queue.clone(),
                "restore" => {
                    st.loop_running = true;
                    st.is_paused = false;
                }
                _ => {}
            }
        }
        self.refresh_requester_cache(&b).await;
        if command.action == "restore" {
            self.maps_mut().restored.remove(&op.channel_id);
        }
        if start_loop {
            let svc = self.arc();
            let bot = b.clone();
            tokio::spawn(async move { svc.play_loop(bot).await });
        }
        self.broadcast_state(&b).await;
        Ok(result)
    }

    /// The "stop" arm of applyImmediateMusicCommand: a new session id.
    async fn commit_stop(
        &self,
        call: &Call,
        mut head: Head,
        op: Operation,
        bot: Option<&Arc<Bot>>,
    ) -> Result<String, MusicErr> {
        head.session_id = new_uuid();
        head.revision = op.expected_revision + 1;
        if let Err(e) = call.recheck().await {
            if let Some(b) = bot {
                self.cleanup_attempt_bot_locked(call, b).await;
            }
            return Err(e);
        }
        let (result, replayed) = match repo::commit(
            &self.pool,
            Commit {
                operation: &op,
                next_head: head,
                session: None,
                result: "{\"status\":\"ok\"}".into(),
            },
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if let Some(b) = bot {
                    self.cleanup_attempt_bot_locked(call, b).await;
                }
                return Err(e);
            }
        };
        if replayed {
            return Ok(result);
        }
        self.maps_mut().restored.remove(&op.channel_id);
        if let Some(b) = bot {
            b.explicit_stop.store(true, Ordering::SeqCst);
            self.stop_bot_locked(b, true).await;
        }
        Ok(result)
    }

    /// editRestoredMusicQueue (lifecycle stripe held).
    async fn edit_restored(
        &self,
        call: &Call,
        mut head: Head,
        op: Operation,
        command: Command,
    ) -> Result<String, MusicErr> {
        let Some(mut next) = self.restored(&op.channel_id) else {
            return Err(MusicErr::bare(Sentinel::NotFound));
        };
        if next.session_id != op.session_id
            || next.revision != op.expected_revision
            || next.server_id != head.server_id
        {
            return Err(MusicErr::bare(Sentinel::Conflict));
        }
        if command.action == "remove" {
            let Some(i) = next
                .queue
                .iter()
                .position(|t| t.queue_item_id == command.queue_item_id)
            else {
                return Err(MusicErr::bare(Sentinel::NotFound));
            };
            next.queue.remove(i);
        } else {
            let ids = command.queue_item_ids.clone().unwrap_or_default();
            next.queue = reorder_strict(&next.queue, &ids)
                .ok_or_else(|| MusicErr::bare(Sentinel::BadRequest))?;
        }
        next.revision += 1;
        head.revision = next.revision;
        let persisted = (!next.queue.is_empty()).then(|| next.clone());
        call.recheck().await?;
        let (result, replayed) = repo::commit(
            &self.pool,
            Commit {
                operation: &op,
                next_head: head.clone(),
                session: persisted.clone(),
                result: "{\"status\":\"ok\"}".into(),
            },
        )
        .await?;
        if replayed {
            return Ok(result);
        }
        {
            let mut m = self.maps_mut();
            match &persisted {
                None => {
                    m.restored.remove(&op.channel_id);
                }
                Some(s) => {
                    m.restored.insert(op.channel_id.clone(), s.clone());
                }
            }
        }
        let state = State {
            session_id: head.session_id.clone(),
            channel_id: next.channel_id.clone(),
            server_id: next.server_id.clone(),
            revision: next.revision,
            is_paused: true,
            queue: next.queue.clone(),
            repeat_mode: next.repeat_mode.clone(),
            ..State::default()
        };
        if let Ok(clean) = self.sanitize_state(Some(state)).await {
            self.publish_state(&next.server_id, &next.channel_id, clean.as_ref(), None)
                .await;
        }
        Ok(result)
    }

    // ------------------------------------------------------------ enqueue

    /// EnqueueWithResult: (accepted tracks, may have skipped tracks).
    pub async fn enqueue(
        &self,
        call: &Call,
        user_id: &str,
        channel_id: &str,
        url: &str,
    ) -> Result<(Vec<Track>, bool), MusicErr> {
        let Some(_work) = self.begin_work() else {
            return Err(stopped_explicitly());
        };
        call.recheck().await?;
        if call.pending.is_none() {
            self.check_legacy_control(channel_id).await?;
        }
        eprintln!(
            "INFO service.musicbot enqueue request channel_id={channel_id} user_id={user_id}"
        );
        let channel = channel(&self.pool, channel_id)
            .await
            .map_err(|e| e.wrap("channel lookup failed"))?;
        if channel.1 != "voice" {
            return Err(errf(Sentinel::BadRequest, "not a voice channel"));
        }
        if metadata::ffmpeg_path().is_none() {
            return Err(MusicErr::Playback {
                reason: Reason::ToolMissing,
                deadline: false,
                message: "audio tool unavailable: ffmpeg: executable file not found".into(),
            });
        }
        let requester = requester_name(&self.pool, user_id).await;
        // extractSem: a non-blocking slot.
        let took = self
            .extract_slots
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_EXTRACTIONS).then_some(n + 1)
            })
            .is_ok();
        if !took {
            eprintln!(
                "WARN service.musicbot enqueue: extraction backpressure, all slots busy channel_id={channel_id}"
            );
            crate::logx::Rec::warn(
                "service.musicbot",
                "enqueue: extraction backpressure, all slots busy",
            )
            .str("channel_id", channel_id)
            .forward();
            return Err(errf(
                Sentinel::BadRequest,
                "music extraction is busy, try again shortly",
            ));
        }
        let extracted = metadata::extract(url, user_id, &requester).await;
        self.extract_slots.fetch_sub(1, Ordering::SeqCst);
        let parsed = extracted.map_err(|e| e.wrap("yt-dlp extraction failed"))?;
        let (tracks, skipped) = (parsed.tracks, parsed.saw_skipped);
        if tracks.is_empty() {
            return Err(errf(
                Sentinel::BadRequest,
                "no playable tracks found at URL",
            ));
        }
        call.recheck().await?;
        let lock = self.lock_live_bot(call, &channel.0, channel_id).await?;
        let LiveLock {
            bot,
            mut lifecycle,
            mut session,
        } = lock;
        let release = |lifecycle: &mut Option<tokio::sync::MutexGuard<'_, ()>>,
                       session: &mut Option<OwnedMutexGuard<()>>| {
            session.take();
            lifecycle.take();
        };
        let (accepted, previous, start_loop, queue_len);
        {
            let mut st = bot.st();
            if let Some(p) = &call.pending
                && (st.session_id != p.op.session_id || st.revision != p.op.expected_revision)
            {
                drop(st);
                release(&mut lifecycle, &mut session);
                return Err(MusicErr::bare(Sentinel::Conflict));
            }
            let room = MAX_QUEUE_LEN.saturating_sub(st.queue.len());
            if room == 0 {
                drop(st);
                release(&mut lifecycle, &mut session);
                return Err(errf(
                    Sentinel::BadRequest,
                    &format!("music queue is full (maximum {MAX_QUEUE_LEN} tracks)"),
                ));
            }
            previous = (
                st.queue.clone(),
                st.revision,
                st.loop_running,
                st.user.clone(),
            );
            start_loop = !st.loop_running;
            if start_loop {
                st.loop_running = true;
            }
            let mut acc: Vec<Track> = tracks.iter().take(room).cloned().collect();
            for t in &mut acc {
                t.queue_item_id = new_uuid();
            }
            st.queue.extend(acc.iter().cloned());
            st.revision += 1;
            st.user = Some((user_id.to_string(), requester.clone()));
            st.cancel_idle_timer();
            queue_len = st.queue.len();
            accepted = acc;
        }
        if let Err(e) = self
            .persist_enqueue(call, &bot, &accepted, user_id, skipped)
            .await
        {
            let repause;
            {
                let mut st = bot.st();
                st.queue = previous.0.clone();
                st.revision = previous.1;
                st.loop_running = previous.2;
                st.user = previous.3;
                repause =
                    st.current.is_none() && !previous.0.is_empty() && !previous.2 && !st.stop_flag;
                if st.current.is_none() && st.queue.is_empty() && !st.loop_running && !st.stop_flag
                {
                    self.schedule_idle_leave_locked(&bot, &mut st);
                }
            }
            self.cleanup_attempt_bot_locked(call, &bot).await;
            if repause && !bot.stopping() && self.restored(channel_id).is_some() {
                self.stop_bot_locked(&bot, true).await;
            }
            release(&mut lifecycle, &mut session);
            return Err(e);
        }
        self.maps_mut().restored.remove(channel_id);
        release(&mut lifecycle, &mut session);
        if tracks.len() > accepted.len() {
            eprintln!(
                "WARN service.musicbot enqueue: queue cap reached, extra tracks dropped channel_id={channel_id} requested={} accepted={}",
                tracks.len(),
                accepted.len()
            );
            crate::logx::Rec::warn(
                "service.musicbot",
                "enqueue: queue cap reached, extra tracks dropped",
            )
            .str("channel_id", channel_id)
            .raw("requested", tracks.len())
            .raw("accepted", accepted.len())
            .raw("max_queue_len", MAX_QUEUE_LEN)
            .forward();
        }
        eprintln!(
            "INFO service.musicbot enqueue: appended to queue channel_id={channel_id} queue_len={queue_len} started_loop={start_loop}"
        );
        if start_loop {
            let svc = self.arc();
            let b = bot.clone();
            self.launch(async move { svc.play_loop(b).await });
        }
        self.broadcast_state(&bot).await;
        Ok((accepted, skipped))
    }

    /// lockLiveBot: the bot with its lifecycle stripe and session held.
    async fn lock_live_bot(
        &self,
        call: &Call,
        server_id: &str,
        channel_id: &str,
    ) -> Result<LiveLock<'_>, MusicErr> {
        for _ in 0..2 {
            let bot = self.get_or_create_bot(call, server_id, channel_id).await?;
            if let Err(e) = call.recheck().await {
                self.cleanup_attempt_bot(call, &bot).await;
                return Err(e);
            }
            let lifecycle = self.lifecycle(channel_id).lock().await;
            let session = bot.session.clone().lock_owned().await;
            if let Err(e) = call.recheck().await {
                self.cleanup_attempt_bot_locked(call, &bot).await;
                return Err(e);
            }
            let live = {
                let st = bot.st();
                !st.stop_flag && !bot.stopping()
            };
            if live {
                return Ok(LiveLock {
                    bot,
                    lifecycle: Some(lifecycle),
                    session: Some(session),
                });
            }
            drop(session);
            drop(lifecycle);
            if bot.explicit_stop.load(Ordering::SeqCst) {
                return Err(stopped_explicitly());
            }
        }
        Err(bot_stopping().wrap("enqueue"))
    }

    // ------------------------------------------------------------ legacy controls

    /// lockControlSession.
    async fn lock_control_session(
        &self,
        channel_id: &str,
    ) -> Result<(Arc<Bot>, OwnedMutexGuard<()>), MusicErr> {
        let Some(bot) = self.lookup_bot(channel_id) else {
            return Err(MusicErr::bare(Sentinel::NotFound));
        };
        let session = bot.session.clone().lock_owned().await;
        let current = self.lookup_bot(channel_id);
        if bot.stopping() || !current.is_some_and(|c| Arc::ptr_eq(&c, &bot)) {
            return Err(MusicErr::bare(Sentinel::NotFound));
        }
        self.check_legacy_control(channel_id).await?;
        Ok((bot, session))
    }

    /// Skip.
    pub async fn skip(&self, channel_id: &str) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        let (bot, _session) = self.lock_control_session(channel_id).await?;
        let mut st = bot.st();
        st.skip_flag = true;
        st.kill_pipeline();
        Ok(())
    }

    /// Pause / Resume.
    pub async fn set_paused(&self, channel_id: &str, pause: bool) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        let (bot, _session) = self.lock_control_session(channel_id).await?;
        {
            let mut st = bot.st();
            let kill = st.kill_requested(bot.stopping());
            if pause {
                if st.is_paused || st.current.is_none() || kill {
                    return Ok(());
                }
            } else if !st.is_paused || kill {
                return Ok(());
            }
            st.is_paused = pause;
        }
        let svc = self.arc();
        let b = bot.clone();
        self.launch(async move { svc.broadcast_state(&b).await });
        Ok(())
    }

    /// Seek.
    pub async fn seek(&self, channel_id: &str, seconds: i64) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        let (bot, _session) = self.lock_control_session(channel_id).await?;
        let previous = {
            let mut st = bot.st();
            let Some(cur) = &st.current else {
                return Err(errf(Sentinel::BadRequest, "no track is playing"));
            };
            if cur.duration_seconds <= 0 {
                return Err(errf(
                    Sentinel::BadRequest,
                    "live or unknown-duration tracks cannot be seeked",
                ));
            }
            if seconds < 0 || seconds >= cur.duration_seconds {
                return Err(errf(
                    Sentinel::BadRequest,
                    "seek position is outside the track",
                ));
            }
            let previous = (st.seek_target, st.seek_requested, st.revision);
            st.seek_target = Duration::from_secs(seconds as u64);
            st.seek_requested = true;
            st.revision += 1;
            previous
        };
        if let Err(e) = self.persist_bot(&bot).await {
            let mut st = bot.st();
            st.seek_target = previous.0;
            st.seek_requested = previous.1;
            st.revision = previous.2;
            return Err(e);
        }
        bot.st().kill_pipeline();
        drop(_session);
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// RemoveQueueItem.
    pub async fn remove_queue_item(
        &self,
        channel_id: &str,
        item_id: &str,
        expected: u64,
    ) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        if !go_uuid_parse(item_id) {
            return Err(errf(Sentinel::BadRequest, "invalid queue item id"));
        }
        let (bot, session) = self.lock_control_session(channel_id).await?;
        let previous = {
            let mut st = bot.st();
            if expected != st.revision {
                return Err(errf(Sentinel::Conflict, "music queue changed"));
            }
            let Some(i) = st.queue.iter().position(|t| t.queue_item_id == item_id) else {
                return Err(MusicErr::bare(Sentinel::NotFound));
            };
            let previous = (st.queue.clone(), st.revision);
            st.queue.remove(i);
            st.revision += 1;
            previous
        };
        self.persist_mutation(&bot, previous).await?;
        drop(session);
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// ReorderQueue.
    pub async fn reorder_queue(
        &self,
        channel_id: &str,
        ids: &[String],
        expected: u64,
    ) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        if ids.len() > MAX_QUEUE_LEN {
            return Err(errf(Sentinel::BadRequest, "queue too large"));
        }
        if ids.iter().any(|id| !go_uuid_parse(id)) {
            return Err(errf(Sentinel::BadRequest, "invalid queue item id"));
        }
        let (bot, session) = self.lock_control_session(channel_id).await?;
        let previous = {
            let mut st = bot.st();
            if expected != st.revision {
                return Err(errf(Sentinel::Conflict, "music queue changed"));
            }
            let reordered = reorder_tracks(&st.queue, ids)?;
            let previous = (st.queue.clone(), st.revision);
            st.queue = reordered;
            st.revision += 1;
            previous
        };
        self.persist_mutation(&bot, previous).await?;
        drop(session);
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// ShuffleQueue.
    pub async fn shuffle_queue(&self, channel_id: &str, expected: u64) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        let (bot, session) = self.lock_control_session(channel_id).await?;
        let previous = {
            let mut st = bot.st();
            if expected != st.revision {
                return Err(errf(Sentinel::Conflict, "music queue changed"));
            }
            let previous = (st.queue.clone(), st.revision);
            shuffle(&mut st.queue);
            st.revision += 1;
            previous
        };
        self.persist_mutation(&bot, previous).await?;
        drop(session);
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// SetRepeatMode.
    pub async fn set_repeat_mode(&self, channel_id: &str, mode: &str) -> Result<(), MusicErr> {
        self.check_legacy_control(channel_id).await?;
        if !matches!(mode, "off" | "one" | "all") {
            return Err(errf(Sentinel::BadRequest, "invalid repeat mode"));
        }
        let (bot, session) = self.lock_control_session(channel_id).await?;
        let previous = {
            let mut st = bot.st();
            let previous = (st.repeat_mode.clone(), st.revision);
            st.repeat_mode = mode.into();
            st.revision += 1;
            previous
        };
        let check = match self.check_legacy_control(&bot.channel_id).await {
            Ok(()) => self.persist_bot(&bot).await,
            Err(e) => Err(e),
        };
        if let Err(e) = check {
            let mut st = bot.st();
            st.repeat_mode = previous.0;
            st.revision = previous.1;
            return Err(e);
        }
        drop(session);
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// persistMutation for a queue edit: (previous queue, previous revision).
    async fn persist_mutation(
        &self,
        bot: &Arc<Bot>,
        previous: (Vec<Track>, u64),
    ) -> Result<(), MusicErr> {
        let result = match self.check_legacy_control(&bot.channel_id).await {
            Ok(()) => self.persist_bot(bot).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let mut st = bot.st();
            st.queue = previous.0;
            st.revision = previous.1;
            return Err(e);
        }
        Ok(())
    }

    // ------------------------------------------------------------ stop

    /// Stop: /music/stop. Safe without a bot.
    pub async fn stop(&self, channel_id: &str) -> Result<(), MusicErr> {
        let _lifecycle = self.lifecycle(channel_id).lock().await;
        self.check_legacy_control(channel_id).await?;
        let Some(bot) = self.lookup_bot(channel_id) else {
            timed(repo::delete(&self.pool, channel_id)).await?;
            self.maps_mut().restored.remove(channel_id);
            return Ok(());
        };
        let _session = bot.session.clone().lock_owned().await;
        timed(repo::delete(&self.pool, channel_id)).await?;
        self.maps_mut().restored.remove(channel_id);
        bot.explicit_stop.store(true, Ordering::SeqCst);
        self.stop_bot_locked(&bot, true).await;
        Ok(())
    }

    /// stopBot.
    async fn stop_bot(&self, bot: &Arc<Bot>) {
        let _session = bot.session.clone().lock_owned().await;
        self.stop_bot_locked(bot, true).await;
    }

    /// stopBotLockedMode (session lock held).
    async fn stop_bot_locked(&self, bot: &Arc<Bot>, broadcast: bool) {
        bot.stopping.store(true, Ordering::SeqCst);
        {
            let mut m = self.maps_mut();
            if m.bots
                .get(&bot.channel_id)
                .is_some_and(|b| Arc::ptr_eq(b, bot))
            {
                m.bots.remove(&bot.channel_id);
            }
        }
        let room = {
            let mut st = bot.st();
            if st.stop_flag {
                return;
            }
            st.stop_flag = true;
            st.queue.clear();
            st.current = None;
            st.started_at = None;
            st.elapsed = Duration::ZERO;
            st.is_paused = false;
            st.cancel_idle_timer();
            st.kill_pipeline();
            st.room.take()
        };
        if let Some(room) = room {
            room.disconnect();
        }
        if self
            .lookup_bot(&bot.channel_id)
            .is_some_and(|c| !Arc::ptr_eq(&c, bot))
        {
            eprintln!(
                "INFO service.musicbot bot stopped, replacement already serving channel channel_id={}",
                bot.channel_id
            );
            return;
        }
        self.broadcast_private_state(bot, true, !broadcast).await;
        eprintln!(
            "INFO service.musicbot bot stopped channel_id={}",
            bot.channel_id
        );
    }

    /// StopAllForChannel: keep the interrupted track and queue as a paused
    /// durable session.
    pub async fn stop_all_for_channel(&self, channel_id: &str) {
        let _lifecycle = self.lifecycle(channel_id).lock().await;
        let Some(bot) = self.lookup_bot(channel_id) else {
            return;
        };
        let session_guard = bot.session.clone().lock_owned().await;
        let session = self.session_snapshot(&bot);
        if !session.queue.is_empty() {
            self.maps_mut()
                .restored
                .insert(channel_id.into(), session.clone());
            if let Err(e) = self.save_session(&session).await {
                eprintln!(
                    "ERROR service.musicbot persist paused music session channel_id={channel_id} err={e:?}"
                );
                crate::logx::Rec::error("service.musicbot", "persist paused music session")
                    .str("channel_id", channel_id)
                    .err("err", &e.text())
                    .forward();
            }
        }
        bot.explicit_stop.store(true, Ordering::SeqCst);
        self.stop_bot_locked(&bot, true).await;
        drop(session_guard);
        if !session.queue.is_empty() {
            self.broadcast_private_state(&bot, true, false).await;
        }
    }

    /// StopAll: the shutdown drain.
    pub async fn stop_all(&self) {
        let channels: Vec<String> = {
            let mut m = self.maps_mut();
            m.shutting_down = true;
            m.bots.keys().cloned().collect()
        };
        self.lifetime.cancel();
        if !channels.is_empty() {
            eprintln!(
                "INFO service.musicbot stopping active bots for shutdown count={}",
                channels.len()
            );
        }
        for c in channels {
            self.stop_all_for_channel(&c).await;
        }
        loop {
            let notified = self.work_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.work.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    // ------------------------------------------------------------ state

    /// rawMusicState.
    async fn raw_state(&self, channel_id: &str) -> Result<Option<State>, MusicErr> {
        if let Some(bot) = self.lookup_bot(channel_id) {
            let st = bot.st();
            return Ok(Some(bot.snapshot(&st)));
        }
        if let Some(r) = self.restored(channel_id) {
            return Ok(Some(State {
                session_id: r.session_id,
                channel_id: r.channel_id,
                server_id: r.server_id,
                is_active: false,
                is_paused: true,
                queue: r.queue,
                revision: r.revision,
                repeat_mode: r.repeat_mode,
                ..State::default()
            }));
        }
        Ok(repo::head(&self.pool, channel_id).await?.map(|h| State {
            channel_id: h.channel_id,
            server_id: h.server_id,
            session_id: h.session_id,
            revision: h.revision,
            is_paused: true,
            queue: Vec::new(),
            repeat_mode: "off".into(),
            ..State::default()
        }))
    }

    /// WithPublicMusicState: the sanitized snapshot, None when no bot.
    pub async fn public_state(&self, channel_id: &str) -> Result<Option<State>, MusicErr> {
        let _fence = self.publication.read().await;
        let fut = async {
            let state = self.raw_state(channel_id).await?;
            self.sanitize_state(state).await
        };
        match tokio::time::timeout(SESSION_REPO_TIMEOUT, fut).await {
            Ok(r) => r,
            Err(_) => Err(MusicErr::Internal("context deadline exceeded".into())),
        }
    }

    /// sanitizeMusicState.
    async fn sanitize_state(&self, state: Option<State>) -> Result<Option<State>, MusicErr> {
        let Some(mut state) = state else {
            return Ok(None);
        };
        let mut all = state.queue.clone();
        if let Some(c) = &state.current_track {
            all.push(c.clone());
        }
        let cleaned = repo::sanitize_pool(&self.pool, &all).await?;
        let n = state.queue.len();
        state.queue = cleaned[..n].to_vec();
        if state.current_track.is_some() {
            state.current_track = cleaned.last().cloned();
        }
        Ok(Some(state))
    }

    /// refreshMusicRequesterCache.
    async fn refresh_requester_cache(&self, bot: &Arc<Bot>) {
        let snapshot = {
            let st = bot.st();
            bot.snapshot(&st)
        };
        let cleaned = match self.sanitize_state(Some(snapshot)).await {
            Ok(Some(c)) => c,
            Ok(None) => return,
            Err(e) => {
                eprintln!("ERROR service.musicbot refresh music requester privacy err={e:?}");
                crate::logx::Rec::error("service.musicbot", "refresh music requester privacy")
                    .err("err", &e.text())
                    .forward();
                return;
            }
        };
        let mut st = bot.st();
        for (i, t) in st.queue.iter_mut().enumerate() {
            if let Some(c) = cleaned.queue.get(i)
                && c.queue_item_id == t.queue_item_id
            {
                t.requested_by_name = c.requested_by_name.clone();
            }
        }
        if let (Some(cur), Some(c)) = (st.current.as_mut(), cleaned.current_track.as_ref())
            && cur.queue_item_id == c.queue_item_id
        {
            cur.requested_by_name = c.requested_by_name.clone();
        }
    }

    /// AnonymizeMusicRequester: tombstone a retired requester in memory and
    /// republish what changed. Account deletion and application removal call
    /// it through `auth::music_retirement`, once the retirement committed and
    /// the identity's sockets and voice session are gone.
    ///
    /// The publication runs under the write fence and Go bounds it twice:
    /// one sessionRepoTimeout for the state reads and identity lookups of all
    /// affected channels together (music_requester_privacy.go:203), and one
    /// more inside each broadcastMusicAudience (music_audience.go:77). A
    /// database that stalls therefore costs the fence, and the deletion or
    /// removal request that waits on it, about five seconds per channel that
    /// reached its broadcast, not forever.
    pub async fn anonymize_requester(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        let bots: Vec<Arc<Bot>> = self.maps().bots.values().cloned().collect();
        let mut affected: HashMap<String, String> = HashMap::new();
        for bot in bots {
            let _session = bot.session.clone().lock_owned().await;
            let mut st = bot.st();
            let mut changed = strip_requester(&mut st.queue, id);
            if let Some(c) = st.current.as_mut()
                && c.requested_by_user_id == id
            {
                c.requested_by_name = DELETED_REQUESTER.into();
                changed = true;
            }
            if let Some(u) = st.user.as_mut()
                && u.0 == id
            {
                u.1 = DELETED_REQUESTER.into();
                changed = true;
            }
            if changed {
                affected.insert(bot.channel_id.clone(), bot.server_id.clone());
            }
        }
        {
            let mut m = self.maps_mut();
            for (channel, session) in m.restored.iter_mut() {
                if strip_requester(&mut session.queue, id) {
                    affected.insert(channel.clone(), session.server_id.clone());
                }
            }
        }
        let _fence = self.publication.write().await;
        // context.WithTimeout(context.Background(), sessionRepoTimeout),
        // taken with the fence held: one deadline for every channel below.
        let deadline = tokio::time::Instant::now() + SESSION_REPO_TIMEOUT;
        // A repository call under that context. database/sql refuses an
        // expired context before it takes a connection (the context's own
        // text); pgx reports one that expires during the query as
        // "timeout: ...". Either way the repository's prefix comes first.
        // A step that reads no database never looks at the context.
        async fn bound<T>(
            deadline: tokio::time::Instant,
            reads_database: bool,
            prefix: &str,
            step: impl Future<Output = Result<T, MusicErr>>,
        ) -> Result<T, MusicErr> {
            if !reads_database {
                return step.await;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(MusicErr::Internal(format!(
                    "{prefix}: context deadline exceeded"
                )));
            }
            match tokio::time::timeout_at(deadline, step).await {
                Ok(r) => r,
                Err(_) => Err(MusicErr::Internal(format!(
                    "{prefix}: timeout: context deadline exceeded"
                ))),
            }
        }
        for (channel, server) in affected {
            // rawMusicState reads the database only for a channel with
            // neither a bot nor a restored queue (MusicControlHead).
            let in_memory = {
                let m = self.maps();
                m.bots.contains_key(&channel) || m.restored.contains_key(&channel)
            };
            let state = match bound(
                deadline,
                !in_memory,
                "read music control head",
                self.raw_state(&channel),
            )
            .await
            {
                Ok(Some(s)) => s,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("ERROR service.musicbot publish retired music requester err={e:?}");
                    crate::logx::Rec::error("service.musicbot", "publish retired music requester")
                        .err("err", &e.text())
                        .forward();
                    continue;
                }
            };
            let mut state = state;
            strip_requester(&mut state.queue, id);
            if let Some(c) = state.current_track.as_mut()
                && c.requested_by_user_id == id
            {
                c.requested_by_name = DELETED_REQUESTER.into();
            }
            // sanitizeMusicTracks asks the database only when a track names
            // a requester.
            let names_requester = state
                .queue
                .iter()
                .chain(state.current_track.iter())
                .any(|t| !t.requested_by_user_id.is_empty());
            let state = match bound(
                deadline,
                names_requester,
                "read music requester privacy",
                self.sanitize_state(Some(state)),
            )
            .await
            {
                Ok(s) => s,
                Err(e) => {
                    eprintln!(
                        "ERROR service.musicbot sanitize retired music publication err={e:?}"
                    );
                    crate::logx::Rec::error(
                        "service.musicbot",
                        "sanitize retired music publication",
                    )
                    .err("err", &e.text())
                    .forward();
                    continue;
                }
            };
            let active = state.as_ref().is_some_and(|s| s.is_active);
            // broadcastMusicAudience's own sessionRepoTimeout: the channel
            // read and every recipient's membership and permission reads
            // end with it, without a log record, and whoever was reached by
            // then keeps the frame. Go then still reports whether anybody
            // was reached; a broadcast cut off here counts as nobody, so
            // `published_active` is not raised for it (parity-notes/
            // w8-admin.md).
            let sent = tokio::time::timeout(
                SESSION_REPO_TIMEOUT,
                self.publish_state(&server, &channel, state.as_ref(), None),
            )
            .await
            .unwrap_or(false);
            if sent
                && active
                && let Some(b) = self.lookup_bot(&channel)
            {
                b.published_active.store(true, Ordering::SeqCst);
            }
        }
    }

    // ------------------------------------------------------------ restore

    /// Restore: rejoin and resume a paused durable queue.
    pub async fn restore(&self, call: &Call, channel_id: &str) -> Result<(), MusicErr> {
        let Some(_work) = self.begin_work() else {
            return Err(stopped_explicitly());
        };
        call.recheck().await?;
        if !call.reconnect {
            self.check_legacy_control(channel_id).await?;
        }
        let Some(session) = self.restored(channel_id) else {
            return Err(MusicErr::bare(Sentinel::NotFound));
        };
        {
            let _lifecycle = self.lifecycle(channel_id).lock().await;
            if self.restored(channel_id).is_none() {
                return Err(MusicErr::bare(Sentinel::NotFound));
            }
        }
        let LiveLock {
            bot,
            mut lifecycle,
            session: mut session_guard,
        } = self
            .lock_live_bot(call, &session.server_id, channel_id)
            .await?;
        if !call.reconnect
            && let Err(e) = self.check_legacy_control(channel_id).await
        {
            return Err(e);
        }
        if let Err(e) = call.recheck().await {
            self.cleanup_attempt_bot_locked(call, &bot).await;
            return Err(e);
        }
        if self.restored(channel_id).is_none() {
            let was_empty = {
                let st = bot.st();
                st.current.is_none() && st.queue.is_empty() && !st.loop_running
            };
            if was_empty {
                self.stop_bot_locked(&bot, true).await;
            }
            return Err(MusicErr::bare(Sentinel::NotFound));
        }
        self.maps_mut().restored.remove(channel_id);
        let start = {
            let mut st = bot.st();
            let start = !st.queue.is_empty() && !st.loop_running;
            if start {
                st.loop_running = true;
            }
            st.is_paused = false;
            start
        };
        session_guard.take();
        lifecycle.take();
        if start {
            let svc = self.arc();
            let b = bot.clone();
            self.launch(async move { svc.play_loop(b).await });
        }
        self.broadcast_state(&bot).await;
        Ok(())
    }

    /// recoverDisconnectedBot.
    async fn recover_disconnected(self: Arc<Self>, channel_id: String) {
        for (attempt, delay) in self.reconnect_delays.clone().into_iter().enumerate() {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if self.restored(&channel_id).is_none() {
                return;
            }
            let call = Call {
                reconnect: true,
                ..Call::default()
            };
            let result =
                tokio::time::timeout(Duration::from_secs(12), self.restore(&call, &channel_id))
                    .await;
            match result {
                Ok(Ok(())) => {
                    eprintln!(
                        "INFO service.musicbot music publisher reconnected channel_id={channel_id} attempt={}",
                        attempt + 1
                    );
                    return;
                }
                other => {
                    eprintln!(
                        "WARN service.musicbot music publisher reconnect failed channel_id={channel_id} attempt={} err={other:?}",
                        attempt + 1
                    );
                    let err = match &other {
                        Ok(Err(e)) => e.text(),
                        _ => "context deadline exceeded".to_string(),
                    };
                    crate::logx::Rec::warn("service.musicbot", "music publisher reconnect failed")
                        .str("channel_id", &channel_id)
                        .raw("attempt", attempt + 1)
                        .err("err", &err)
                        .forward();
                }
            }
        }
        eprintln!(
            "ERROR service.musicbot music publisher reconnect exhausted channel_id={channel_id}"
        );
        crate::logx::Rec::error("service.musicbot", "music publisher reconnect exhausted")
            .str("channel_id", &channel_id)
            .raw("attempts", self.reconnect_delays.len())
            .forward();
    }

    // ------------------------------------------------------------ sessions

    /// sessionSnapshot: the current track (unless skipped) then the queue.
    fn session_snapshot(&self, bot: &Bot) -> Session {
        let st = bot.st();
        let mut queue = Vec::with_capacity(st.queue.len() + 1);
        if let Some(c) = &st.current
            && !st.skip_flag
        {
            queue.push(c.clone());
        }
        queue.extend(st.queue.iter().cloned());
        Session {
            session_id: st.session_id.clone(),
            channel_id: bot.channel_id.clone(),
            server_id: bot.server_id.clone(),
            queue,
            repeat_mode: if st.repeat_mode.is_empty() {
                "off".into()
            } else {
                st.repeat_mode.clone()
            },
            revision: st.revision,
        }
    }

    /// saveSession.
    async fn save_session(&self, session: &Session) -> Result<(), MusicErr> {
        let fut = async {
            if !session.session_id.is_empty() {
                let head = Head {
                    channel_id: session.channel_id.clone(),
                    server_id: session.server_id.clone(),
                    session_id: session.session_id.clone(),
                    revision: session.revision,
                    minimum_protocol: 2,
                };
                let persisted = (!session.queue.is_empty()).then_some(session);
                return repo::save_transition(&self.pool, &head, persisted).await;
            }
            if session.queue.is_empty() {
                return repo::delete(&self.pool, &session.channel_id).await;
            }
            repo::save(&self.pool, session)
                .await
                .map_err(|e| e.wrap("persist music session"))
        };
        timed(fut).await
    }

    /// persistBot.
    async fn persist_bot(&self, bot: &Arc<Bot>) -> Result<(), MusicErr> {
        self.save_session(&self.session_snapshot(bot)).await?;
        self.refresh_requester_cache(bot).await;
        Ok(())
    }

    // ------------------------------------------------------------ connect

    /// getOrCreateBot: the connected bot, connecting a new one if needed.
    async fn get_or_create_bot(
        &self,
        call: &Call,
        server_id: &str,
        channel_id: &str,
    ) -> Result<Arc<Bot>, MusicErr> {
        let Some(_work) = self.begin_work() else {
            return Err(stopped_explicitly());
        };
        let mut err = bot_stopping();
        for _ in 0..2 {
            let lifecycle = self.lifecycle(channel_id).lock().await;
            let head = repo::head(&self.pool, channel_id).await?;
            if let Some(p) = &call.pending {
                let matches = head.as_ref().is_some_and(|h| {
                    h.session_id == p.op.session_id && h.revision == p.op.expected_revision
                });
                if !matches {
                    return Err(MusicErr::bare(Sentinel::Conflict));
                }
            }
            call.recheck().await?;
            let found = {
                let mut m = self.maps_mut();
                if m.shutting_down {
                    return Err(stopped_explicitly());
                }
                match m.bots.get(channel_id).filter(|b| !b.stopping()).cloned() {
                    Some(existing) => Err(existing),
                    None => {
                        let bot = Arc::new(Bot::new(channel_id, server_id));
                        {
                            let mut st = bot.st();
                            if let Some(r) = m.restored.get(channel_id) {
                                st.queue = r.queue.clone();
                                st.revision = r.revision;
                                st.repeat_mode = r.repeat_mode.clone();
                                st.is_paused = true;
                            }
                            if let Some(h) = &head {
                                st.session_id = h.session_id.clone();
                                st.revision = h.revision;
                            }
                        }
                        m.bots.insert(channel_id.into(), bot.clone());
                        call.mark_created(&bot);
                        Ok(bot)
                    }
                }
            };
            let bot = match found {
                Ok(bot) => bot,
                Err(existing) => {
                    drop(lifecycle);
                    match existing.wait_ready().await {
                        Ok(()) => {
                            call.recheck().await?;
                            return Ok(existing);
                        }
                        Err(e) if is_bot_stopping(&e) => {
                            if existing.explicit_stop.load(Ordering::SeqCst) {
                                return Err(stopped_explicitly());
                            }
                            err = e;
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
            };
            drop(lifecycle);
            let mut cerr = call.recheck().await.err();
            if cerr.is_none() {
                cerr = self.connect_bot(call, &bot).await.err();
            }
            if cerr.is_none() {
                cerr = call.recheck().await.err();
            }
            match cerr {
                None => {
                    let still_current = {
                        let _l = self.lifecycle(channel_id).lock().await;
                        let m = self.maps();
                        m.bots.get(channel_id).is_some_and(|b| Arc::ptr_eq(b, &bot))
                            && !bot.stopping()
                            && !m.shutting_down
                    };
                    if still_current {
                        bot.ready.send_replace(Some(Ok(())));
                        return Ok(bot);
                    }
                    self.abandon_connecting_bot(&bot, bot_stopping()).await;
                    if bot.explicit_stop.load(Ordering::SeqCst) {
                        return Err(stopped_explicitly());
                    }
                    err = bot_stopping();
                }
                Some(cerr) => {
                    let stopping = is_bot_stopping(&cerr);
                    err = cerr.wrap("livekit connect failed");
                    self.abandon_connecting_bot(&bot, err.clone()).await;
                    if !stopping {
                        return Err(err);
                    }
                    if bot.explicit_stop.load(Ordering::SeqCst) {
                        return Err(stopped_explicitly());
                    }
                }
            }
        }
        Err(err)
    }

    /// connectBotToRoom through the media boundary.
    /// Boxed with an explicit Send so the disconnect hook's recursion
    /// (recover -> restore -> connect) type-checks.
    fn connect_bot<'a>(
        &'a self,
        call: &'a Call,
        bot: &'a Arc<Bot>,
    ) -> super::BoxFut<'a, Result<(), MusicErr>> {
        Box::pin(async move {
            eprintln!(
                "INFO service.musicbot connectBotToRoom: starting channel_id={} server_id={}",
                bot.channel_id, bot.server_id
            );
            let weak = self.me.clone();
            let target = Arc::downgrade(bot);
            let req = ConnectRequest {
                server_id: bot.server_id.clone(),
                channel_id: bot.channel_id.clone(),
                room_name: bot.room_name.clone(),
                on_disconnected: Box::new(move || {
                    let (Some(svc), Some(bot)) = (weak.upgrade(), target.upgrade()) else {
                        return;
                    };
                    eprintln!(
                        "INFO service.musicbot bot disconnected channel_id={}",
                        bot.channel_id
                    );
                    if bot.stopping() {
                        return;
                    }
                    let channel = bot.channel_id.clone();
                    let s2 = svc.clone();
                    svc.launch(async move {
                        s2.stop_all_for_channel(&channel).await;
                        s2.recover_disconnected(channel).await;
                    });
                }),
            };
            let room = match self.media.connect(req).await {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("ERROR service.musicbot connectBotToRoom failed err={e}");
                    return Err(MusicErr::Internal(e));
                }
            };
            if let Err(e) = call.recheck().await {
                bot.stopping.store(true, Ordering::SeqCst);
                room.disconnect();
                return Err(e);
            }
            let mut st = bot.st();
            if st.stop_flag || bot.stopping() {
                drop(st);
                room.disconnect();
                return Err(bot_stopping());
            }
            st.room = Some(room);
            Ok(())
        })
    }

    /// abandonConnectingBot.
    async fn abandon_connecting_bot(&self, bot: &Arc<Bot>, err: MusicErr) {
        bot.stopping.store(true, Ordering::SeqCst);
        let room = {
            let _session = bot.session.clone().lock_owned().await;
            self.preserve_attempt_restored(bot);
            {
                let mut m = self.maps_mut();
                if m.bots
                    .get(&bot.channel_id)
                    .is_some_and(|b| Arc::ptr_eq(b, bot))
                {
                    m.bots.remove(&bot.channel_id);
                }
            }
            let mut st = bot.st();
            st.stop_flag = true;
            st.kill_pipeline();
            st.room.take()
        };
        if let Some(room) = room {
            room.disconnect();
        }
        self.broadcast_private_state(bot, true, true).await;
        bot.ready.send_replace(Some(Err(err)));
    }

    /// cleanupMusicAttemptBot.
    async fn cleanup_attempt_bot(&self, call: &Call, bot: &Arc<Bot>) {
        if !call.owns(bot) {
            return;
        }
        let _lifecycle = self.lifecycle(&bot.channel_id).lock().await;
        let _session = bot.session.clone().lock_owned().await;
        self.cleanup_attempt_bot_locked(call, bot).await;
    }

    /// cleanupMusicAttemptBotLocked: stop a publisher this attempt created
    /// and nobody claimed.
    async fn cleanup_attempt_bot_locked(&self, call: &Call, bot: &Arc<Bot>) {
        if !call.owns(bot) {
            return;
        }
        let unclaimed = {
            let st = bot.st();
            st.current.is_none() && !st.loop_running
        };
        if unclaimed {
            self.preserve_attempt_restored(bot);
            bot.explicit_stop.store(true, Ordering::SeqCst);
            self.stop_bot_locked(bot, false).await;
        }
    }

    /// preserveMusicAttemptRestoredLocked.
    fn preserve_attempt_restored(&self, bot: &Bot) {
        let snapshot = self.session_snapshot(bot);
        if snapshot.queue.is_empty() {
            return;
        }
        let mut m = self.maps_mut();
        if m.restored.contains_key(&bot.channel_id) {
            m.restored.insert(bot.channel_id.clone(), snapshot);
        }
    }

    // ------------------------------------------------------------ broadcasts

    /// broadcastState.
    pub async fn broadcast_state(&self, bot: &Arc<Bot>) {
        self.broadcast_private_state(bot, false, false).await;
    }

    /// broadcastPrivateMusicStateConditional.
    async fn broadcast_private_state(&self, bot: &Arc<Bot>, fin: bool, only_if_published: bool) {
        let _fence = self.publication.read().await;
        let _publication = bot.publication.lock().await;
        if only_if_published && !bot.published_active.load(Ordering::SeqCst) {
            return;
        }
        if self
            .lookup_bot(&bot.channel_id)
            .is_some_and(|c| !Arc::ptr_eq(&c, bot))
        {
            return;
        }
        let state = if fin {
            match self.raw_state(&bot.channel_id).await {
                Ok(Some(s)) => Ok(Some(s)),
                Ok(None) => Ok(Some(State {
                    channel_id: bot.channel_id.clone(),
                    server_id: bot.server_id.clone(),
                    queue: Vec::new(),
                    ..State::default()
                })),
                Err(e) => Err(e),
            }
        } else {
            let s = {
                let st = bot.st();
                bot.snapshot(&st)
            };
            if bot.stopping() {
                return;
            }
            Ok(Some(s))
        };
        let state = match state {
            Ok(s) => self.sanitize_state(s).await,
            Err(e) => Err(e),
        };
        let state = match state {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ERROR service.musicbot read music snapshot privacy err={e:?}");
                crate::logx::Rec::error("service.musicbot", "read music snapshot privacy")
                    .err("err", &e.text())
                    .forward();
                return;
            }
        };
        let active = state.as_ref().is_some_and(|s| s.is_active);
        let publisher = Publisher {
            bot: bot.clone(),
            fin,
            fatal: false,
        };
        if self
            .publish_state(
                &bot.server_id,
                &bot.channel_id,
                state.as_ref(),
                Some(&publisher),
            )
            .await
            && active
        {
            bot.published_active.store(true, Ordering::SeqCst);
        }
    }

    /// publishMusicState: music_bot_state to the channel's audience.
    async fn publish_state(
        &self,
        server_id: &str,
        channel_id: &str,
        state: Option<&State>,
        publisher: Option<&Publisher>,
    ) -> bool {
        let data = format!(
            "{{\"channel_id\":{},\"server_id\":{},\"state\":{}}}",
            json_string(channel_id),
            json_string(server_id),
            state.map(State::to_json).unwrap_or_else(|| "null".into())
        );
        self.broadcast_audience(server_id, channel_id, "music_bot_state", &data, publisher)
            .await
    }

    /// broadcastPlaybackError: music_bot_error, a reason code, never text.
    async fn broadcast_playback_error(
        &self,
        bot: &Arc<Bot>,
        track: &Track,
        reason: Reason,
        failures: u32,
        fatal: bool,
    ) {
        let data = format!(
            "{{\"channel_id\":{},\"server_id\":{},\"track_title\":{},\"reason\":{},\"failures\":{failures},\"fatal\":{fatal}}}",
            json_string(&bot.channel_id),
            json_string(&bot.server_id),
            json_string(&track.title),
            json_string(reason.as_str())
        );
        let publisher = Publisher {
            bot: bot.clone(),
            fin: false,
            fatal,
        };
        self.broadcast_audience(
            &bot.server_id,
            &bot.channel_id,
            "music_bot_error",
            &data,
            Some(&publisher),
        )
        .await;
    }

    /// broadcastMusicAudience: each current voice participant of the channel
    /// who is still a member with fresh View rights, one at a time.
    async fn broadcast_audience(
        &self,
        server_id: &str,
        channel_id: &str,
        op: &'static str,
        data: &str,
        publisher: Option<&Publisher>,
    ) -> bool {
        let Ok(ch) = channel(&self.pool, channel_id).await else {
            return false;
        };
        if ch.0 != server_id || ch.1 != "voice" {
            return false;
        }
        // GetChannelParticipants (the voice service through LiveVoice).
        let candidates = self.voice.channel_participants(channel_id);
        let mut seen: Vec<String> = Vec::new();
        let mut sent = false;
        for expected in candidates {
            if expected.user_id.is_empty()
                || expected.joined_at == 0
                || expected.channel_generation == 0
                || expected.server_id != server_id
                || expected.channel_id != channel_id
                || seen.contains(&expected.user_id)
            {
                continue;
            }
            seen.push(expected.user_id.clone());
            if !self.recipient_current(&expected).await {
                continue;
            }
            if let Some(p) = publisher {
                let m = self.maps();
                if !p.owns_delivery(m.bots.get(channel_id)) {
                    return sent;
                }
                send_frame(&expected.user_id, op, data, server_id);
            } else {
                send_frame(&expected.user_id, op, data, server_id);
            }
            sent = true;
        }
        sent
    }

    /// musicAudienceRecipientCurrent.
    async fn recipient_current(&self, expected: &VoiceState) -> bool {
        let Ok(mut conn) = self.pool.acquire().await else {
            return false;
        };
        if !crate::servers::repo::is_member(&mut conn, &expected.server_id, &expected.user_id)
            .await
            .unwrap_or(false)
        {
            return false;
        }
        // ResolveChannelPermissionsFresh; any error drops the recipient.
        let Ok(p) =
            crate::permcache::channel_fresh(&mut conn, &expected.user_id, &expected.channel_id)
                .await
        else {
            return false;
        };
        if !crate::servers::perm::has(p, super::PERM_VIEW_CHANNEL) {
            return false;
        }
        self.voice
            .user_voice_state(&expected.user_id)
            .is_some_and(|c| {
                c.server_id == expected.server_id
                    && c.channel_id == expected.channel_id
                    && c.joined_at == expected.joined_at
                    && c.channel_generation == expected.channel_generation
            })
    }

    // ------------------------------------------------------------ play loop

    /// playLoop: dequeue and play until stopped, drained, or three
    /// consecutive failures.
    async fn play_loop(self: Arc<Self>, bot: Arc<Bot>) {
        let mut failures = 0u32;
        let mut transition_failures = 0u32;
        loop {
            let (next, step) = self.next_track(&bot).await;
            match step {
                Step::Stopped => return,
                Step::Drained => {
                    self.broadcast_state(&bot).await;
                    return;
                }
                Step::Retry => {
                    transition_failures += 1;
                    self.wait_transition_retry(&bot, transition_delay(transition_failures))
                        .await;
                    continue;
                }
                Step::Play => {}
            }
            transition_failures = 0;
            self.broadcast_state(&bot).await;
            let mut result;
            loop {
                result = self.play_track(&bot, &next).await;
                if !self.prepare_seek_replay(&bot).await {
                    break;
                }
                self.broadcast_state(&bot).await;
            }
            let Err(failure) = result else {
                failures = 0;
                self.repeat_completed_track(&bot, next).await;
                continue;
            };
            failures += 1;
            eprintln!(
                "ERROR service.musicbot music playback failed channel_id={} video_id={} reason={} consecutive_failures={failures} error={}",
                bot.channel_id,
                next.video_id,
                failure.reason.as_str(),
                failure.message
            );
            // logErr: AppLogger.Log directly (category voice, no component).
            if let Some(v) = crate::voice::get() {
                let mut meta = std::collections::BTreeMap::new();
                meta.insert("video_id".to_string(), next.video_id.clone());
                meta.insert(
                    "error".to_string(),
                    crate::redact::redact_secrets(&failure.message),
                );
                meta.insert("reason".to_string(), failure.reason.as_str().to_string());
                meta.insert("consecutive_failures".to_string(), failures.to_string());
                meta.insert("channel_id".to_string(), bot.channel_id.clone());
                v.app_log.log(
                    crate::admin::applog::Level::Error,
                    "voice",
                    None,
                    None,
                    "music playback failed",
                    &meta,
                    "",
                );
            }
            self.broadcast_playback_error(&bot, &next, failure.reason, failures, false)
                .await;
            if failures >= MAX_TRACK_FAILURES {
                {
                    let _st = bot.st();
                    bot.stopping.store(true, Ordering::SeqCst);
                }
                self.broadcast_playback_error(&bot, &next, failure.reason, failures, true)
                    .await;
                self.stop_bot(&bot).await;
                return;
            }
        }
    }

    /// playTrack's URL guard and bookkeeping around the media pipeline.
    async fn play_track(&self, bot: &Arc<Bot>, track: &Track) -> Result<(), Failure> {
        let guard = metadata::validate_url_network(&track.url, Duration::from_secs(5)).await;
        let (room, offset) = {
            let st = bot.st();
            if st.kill_requested(bot.stopping()) || self.lifetime.is_cancelled() {
                return Ok(());
            }
            (st.room.clone(), st.playback_offset)
        };
        if let Err(e) = guard {
            let message = match &e {
                MusicErr::Go(g) => g.message(),
                other => format!("{other:?}"),
            };
            return Err(Failure {
                reason: metadata::classify(&message, false, false, false, ""),
                deadline: false,
                message,
            });
        }
        let Some(room) = room else {
            return Err(Failure {
                reason: Reason::Unknown,
                deadline: false,
                message: "music bot is not connected to LiveKit".into(),
            });
        };
        let cancel = CancelToken::default();
        bot.st().cancel = Some(cancel.clone());
        let ctl = PlaybackCtl {
            cancel: cancel.clone(),
            bot: bot.clone(),
            service: self.me.clone(),
            next: None,
        };
        let lifetime = self.lifetime.clone();
        let result = tokio::select! {
            r = room.play(track, offset.as_secs(), ctl) => r,
            _ = lifetime.cancelled() => Ok(()),
        };
        let (skipped, stopped) = {
            let mut st = bot.st();
            st.cancel = None;
            st.is_paused = false;
            (st.skip_flag, st.stop_flag || bot.stopping())
        };
        if skipped || stopped {
            return Ok(());
        }
        result
    }

    /// nextTrack: commit the transition, then expose the new revision.
    async fn next_track(&self, bot: &Arc<Bot>) -> (Track, Step) {
        let _session = bot.session.clone().lock_owned().await;
        let (session, drained, revision) = {
            let mut st = bot.st();
            if st.stop_flag || bot.stopping() {
                st.loop_running = false;
                return (Track::default(), Step::Stopped);
            }
            let drained = st.queue.is_empty();
            let mut revision = st.revision;
            if !drained || st.current.is_some() {
                revision += 1;
            }
            let session = Session {
                session_id: st.session_id.clone(),
                channel_id: bot.channel_id.clone(),
                server_id: bot.server_id.clone(),
                queue: st.queue.clone(),
                repeat_mode: if st.repeat_mode.is_empty() {
                    "off".into()
                } else {
                    st.repeat_mode.clone()
                },
                revision,
            };
            (session, drained, revision)
        };
        if let Err(e) = self.save_session(&session).await {
            eprintln!(
                "ERROR service.musicbot persist music playback transition channel_id={} err={e:?}",
                bot.channel_id
            );
            crate::logx::Rec::error("service.musicbot", "persist music playback transition")
                .str("channel_id", &bot.channel_id)
                .err("err", &e.text())
                .forward();
            return (Track::default(), Step::Retry);
        }
        let next = {
            let mut st = bot.st();
            st.revision = revision;
            st.started_at = None;
            st.elapsed = Duration::ZERO;
            st.playback_offset = Duration::ZERO;
            st.is_paused = false;
            if drained {
                st.loop_running = false;
                st.current = None;
                self.schedule_idle_leave_locked(bot, &mut st);
                None
            } else {
                let next = st.queue.remove(0);
                st.current = Some(next.clone());
                st.skip_flag = false;
                Some(next)
            }
        };
        self.refresh_requester_cache(bot).await;
        match next {
            Some(t) => (t, Step::Play),
            None => (Track::default(), Step::Drained),
        }
    }

    /// prepareSeekReplay.
    async fn prepare_seek_replay(&self, bot: &Arc<Bot>) -> bool {
        let _session = bot.session.clone().lock_owned().await;
        let mut st = bot.st();
        if !st.seek_requested || st.stop_flag || bot.stopping() {
            return false;
        }
        st.playback_offset = st.seek_target;
        st.elapsed = st.seek_target;
        st.started_at = None;
        st.is_paused = false;
        st.skip_flag = false;
        st.seek_requested = false;
        true
    }

    /// repeatCompletedTrack.
    async fn repeat_completed_track(&self, bot: &Arc<Bot>, track: Track) {
        let _session = bot.session.clone().lock_owned().await;
        let previous = {
            let mut st = bot.st();
            if st.skip_flag || st.stop_flag || bot.stopping() {
                return;
            }
            let previous = (st.queue.clone(), st.revision);
            match st.repeat_mode.as_str() {
                "one" => st.queue.insert(0, track),
                "all" => st.queue.push(track),
                _ => return,
            }
            st.revision += 1;
            previous
        };
        if let Err(e) = self.persist_bot(bot).await {
            eprintln!(
                "ERROR service.musicbot persist repeated track channel_id={} err={e:?}",
                bot.channel_id
            );
            crate::logx::Rec::error("service.musicbot", "persist repeated track")
                .str("channel_id", &bot.channel_id)
                .err("err", &e.text())
                .forward();
            let mut st = bot.st();
            st.queue = previous.0;
            st.revision = previous.1;
        }
    }

    /// waitMusicTransitionRetry.
    async fn wait_transition_retry(&self, bot: &Arc<Bot>, delay: Duration) {
        let end = tokio::time::Instant::now() + delay;
        loop {
            {
                let st = bot.st();
                if st.stop_flag || bot.stopping() {
                    return;
                }
            }
            if tokio::time::Instant::now() >= end {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// scheduleIdleLeaveLocked: stop this bot if it is still idle later.
    fn schedule_idle_leave_locked(&self, bot: &Arc<Bot>, st: &mut BotState) {
        st.cancel_idle_timer();
        let generation = st.idle_gen;
        let svc = self.arc();
        let b = bot.clone();
        let delay = self.idle_after;
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let s2 = svc.clone();
            svc.launch(async move {
                {
                    let st = b.st();
                    if generation != st.idle_gen
                        || st.loop_running
                        || !st.queue.is_empty()
                        || st.stop_flag
                    {
                        return;
                    }
                    b.stopping.store(true, Ordering::SeqCst);
                }
                eprintln!(
                    "INFO service.musicbot idle leave channel_id={}",
                    b.channel_id
                );
                s2.stop_bot(&b).await;
            });
        });
        st.idle_task = Some(task.abort_handle());
    }
}

/// The lockMusicRequest release.
struct RequestLock {
    service: Arc<Service>,
    key: [u8; 32],
    _guard: OwnedMutexGuard<()>,
}

impl Drop for RequestLock {
    fn drop(&mut self) {
        let mut locks = self.service.request_locks.lock().unwrap();
        if let Some(e) = locks.get_mut(&self.key) {
            e.1 -= 1;
            if e.1 == 0 {
                locks.remove(&self.key);
            }
        }
    }
}

/// musicPublisher.
struct Publisher {
    bot: Arc<Bot>,
    fin: bool,
    fatal: bool,
}

impl Publisher {
    /// ownsDelivery.
    fn owns_delivery(&self, current: Option<&Arc<Bot>>) -> bool {
        if self.fin {
            return current.is_none_or(|c| Arc::ptr_eq(c, &self.bot));
        }
        current.is_some_and(|c| Arc::ptr_eq(c, &self.bot)) && (self.fatal || !self.bot.stopping())
    }
}

fn send_frame(user: &str, op: &str, data: &str, server_id: &str) {
    crate::hub::publish::to_users(
        &[user.to_string()],
        crate::hub::Frame {
            op,
            data,
            server_id,
            ..crate::hub::Frame::default()
        },
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Play,
    Stopped,
    Drained,
    Retry,
}

/// musicTransitionRetryDelay.
fn transition_delay(attempt: u32) -> Duration {
    if attempt >= 8 {
        return Duration::from_secs(30);
    }
    let attempt = attempt.max(1);
    Duration::from_millis(250) * (1u32 << (attempt - 1))
}

/// A repository call bounded by sessionRepoTimeout.
async fn timed<T>(fut: impl Future<Output = Result<T, MusicErr>>) -> Result<T, MusicErr> {
    match tokio::time::timeout(SESSION_REPO_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(MusicErr::Internal("context deadline exceeded".into())),
    }
}

/// channelRepo.GetByID: (server id, type); ErrNotFound for none.
pub async fn channel(pool: &PgPool, channel_id: &str) -> Result<(String, String), MusicErr> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT server_id, type FROM channels WHERE id = $1")
            .bind(channel_id)
            .fetch_optional(pool)
            .await?;
    row.ok_or_else(|| MusicErr::bare(Sentinel::NotFound))
}

/// The requester's display name, falling back to the username, then the id.
async fn requester_name(pool: &PgPool, user_id: &str) -> String {
    let row: Result<Option<(String, Option<String>)>, _> =
        sqlx::query_as("SELECT username, display_name FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await;
    match row {
        Ok(Some((username, display))) => match display {
            Some(d) if !d.is_empty() => d,
            _ => username,
        },
        _ => user_id.to_string(),
    }
}

/// stripMusicRequester.
#[allow(dead_code)]
fn strip_requester(tracks: &mut [Track], id: &str) -> bool {
    let mut matched = false;
    for t in tracks.iter_mut() {
        if t.requested_by_user_id == id {
            t.requested_by_name = DELETED_REQUESTER.into();
            matched = true;
        }
    }
    matched
}

/// reorderMusicTracks (legacy): typed errors.
fn reorder_tracks(queue: &[Track], ids: &[String]) -> Result<Vec<Track>, MusicErr> {
    if ids.len() != queue.len() {
        return Err(errf(Sentinel::BadRequest, "queue item set mismatch"));
    }
    let mut by_id: HashMap<&str, &Track> = queue
        .iter()
        .map(|t| (t.queue_item_id.as_str(), t))
        .collect();
    let mut out = Vec::with_capacity(queue.len());
    for id in ids {
        let Some(t) = by_id.remove(id.as_str()) else {
            return Err(errf(Sentinel::BadRequest, "queue item set mismatch"));
        };
        out.push(t.clone());
    }
    if !by_id.is_empty() {
        return Err(errf(Sentinel::BadRequest, "duplicate queue item"));
    }
    Ok(out)
}

/// The guarded reorder: a bare ErrBadRequest for any mismatch.
fn reorder_strict(queue: &[Track], ids: &[String]) -> Option<Vec<Track>> {
    if ids.len() != queue.len() || ids.len() > MAX_QUEUE_LEN {
        return None;
    }
    let mut by_id: HashMap<&str, &Track> = queue
        .iter()
        .map(|t| (t.queue_item_id.as_str(), t))
        .collect();
    let mut out = Vec::with_capacity(queue.len());
    for id in ids {
        out.push(by_id.remove(id.as_str())?.clone());
    }
    Some(out)
}

/// rand.Shuffle (Fisher-Yates) for the non-security playback order.
fn shuffle(v: &mut [Track]) {
    for i in (1..v.len()).rev() {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).expect("random");
        let j = (u64::from_le_bytes(b) % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
}

use std::future::Future;

#[cfg(test)]
mod tests {
    use super::*;

    /// AnonymizeMusicRequester on what the running server holds
    /// (music_requester_privacy.go:163-200; Go's
    /// TestMusicRequesterPrivacySlowEnqueueCannotReintroduceDeletedName
    /// asserts the same fields): a live bot's queue, its current track and
    /// its last requester's name, and a paused queue loaded at startup. Only
    /// the retired identity's name changes. No database answers here, so the
    /// publication ends at its identity lookup and the call still returns.
    #[tokio::test]
    async fn retired_requester_is_tombstoned_in_live_and_restored_copies() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        let service = Service::build(
            pool,
            Arc::new(super::super::LiveVoice),
            Arc::new(super::super::NoMedia),
            IDLE_LEAVE_AFTER,
        )
        .await;
        let track = |item: &str, user: &str, name: &str, title: &str| Track {
            queue_item_id: item.into(),
            title: title.into(),
            requested_by_user_id: user.into(),
            requested_by_name: name.into(),
            ..Track::default()
        };
        let live = Arc::new(Bot::new("live", "s"));
        {
            let mut st = live.st();
            st.queue = vec![
                track("q1", "gone", "Gone Name", "one"),
                track("q2", "stays", "Stays", "two"),
            ];
            // The title is the old name: only the requester field is identity.
            st.current = Some(track("q0", "gone", "Gone Name", "Gone Name"));
            st.user = Some(("gone".into(), "Gone Name".into()));
        }
        let other = Arc::new(Bot::new("other", "s"));
        {
            let mut st = other.st();
            st.queue = vec![track("q3", "stays", "Stays", "three")];
            st.user = Some(("stays".into(), "Stays".into()));
        }
        {
            let mut m = service.maps_mut();
            m.bots.insert("live".into(), live.clone());
            m.bots.insert("other".into(), other.clone());
            m.restored.insert(
                "paused".into(),
                Session {
                    channel_id: "paused".into(),
                    server_id: "s".into(),
                    queue: vec![
                        track("q4", "stays", "Stays", "four"),
                        track("q5", "gone", "Gone Name", "five"),
                    ],
                    ..Session::default()
                },
            );
        }

        // An empty id matches nothing (Go returns at once).
        service.anonymize_requester("").await;
        assert_eq!(live.st().queue[0].requested_by_name, "Gone Name");

        let call = service.anonymize_requester("gone");
        tokio::time::timeout(Duration::from_secs(4), call)
            .await
            .expect("the publication must not wait on a dead database");

        let names = |tracks: &[Track]| -> Vec<String> {
            tracks.iter().map(|t| t.requested_by_name.clone()).collect()
        };
        {
            let st = live.st();
            assert_eq!(names(&st.queue), ["Deleted User", "Stays"]);
            let current = st.current.as_ref().unwrap();
            assert_eq!(current.requested_by_name, "Deleted User");
            assert_eq!(current.requested_by_user_id, "gone");
            assert_eq!(current.title, "Gone Name");
            assert_eq!(
                st.user,
                Some(("gone".to_string(), "Deleted User".to_string()))
            );
        }
        {
            let st = other.st();
            assert_eq!(names(&st.queue), ["Stays"]);
            assert_eq!(st.user, Some(("stays".to_string(), "Stays".to_string())));
        }
        let paused = service.restored("paused").unwrap();
        assert_eq!(names(&paused.queue), ["Stays", "Deleted User"]);
        // Nothing was published, so nothing marks the live bot as published.
        assert!(!live.published_active.load(Ordering::SeqCst));
    }

    /// A service on a database that lets clients log in and then never
    /// answers a statement (the first connection, the startup load, is
    /// closed at once), with bots `(channel, queue requester, last
    /// requester)` installed.
    async fn service_on_a_silent_database(bots: &[(&str, &str, &str)]) -> Arc<Service> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut first = true;
            while let Ok((mut stream, _)) = listener.accept().await {
                if first {
                    first = false;
                    drop(stream);
                    continue;
                }
                tokio::spawn(async move {
                    // The startup message, then AuthenticationOk,
                    // BackendKeyData and ReadyForQuery; after that, silence.
                    let mut len = [0u8; 4];
                    if stream.read_exact(&mut len).await.is_err() {
                        return;
                    }
                    let mut rest = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
                    if stream.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let mut hello = vec![b'R', 0, 0, 0, 8, 0, 0, 0, 0];
                    hello.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 1, 0, 0, 0, 2]);
                    hello.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                    if stream.write_all(&hello).await.is_err() {
                        return;
                    }
                    let mut sink = [0u8; 1024];
                    while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
                });
            }
        });
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(30))
            .connect_lazy(&format!(
                "postgres://u:p@127.0.0.1:{port}/none?sslmode=disable"
            ))
            .expect("lazy pool");
        let service = Service::build(
            pool,
            Arc::new(super::super::LiveVoice),
            Arc::new(super::super::NoMedia),
            IDLE_LEAVE_AFTER,
        )
        .await;
        for (channel, queued, last) in bots {
            let bot = Arc::new(Bot::new(channel, "s"));
            {
                let mut st = bot.st();
                if !queued.is_empty() {
                    st.queue = vec![Track {
                        queue_item_id: format!("{channel}-q"),
                        requested_by_user_id: queued.to_string(),
                        requested_by_name: "Name".into(),
                        ..Track::default()
                    }];
                }
                st.user = Some((last.to_string(), "Name".into()));
            }
            service.maps_mut().bots.insert(channel.to_string(), bot);
        }
        service
    }

    /// sessionRepoTimeout is one context for every channel the retirement
    /// touched: two channels whose sanitizing reads hang take 5 s together,
    /// the second failing at once, not 5 s each (and not the pool's 30 s).
    /// The clock is the test's: paused, it moves only to the next timer
    /// when nothing else can run, so the time taken is the sum of the
    /// limits that fired, whatever the machine's load.
    #[tokio::test(start_paused = true)]
    async fn the_channels_share_one_deadline() {
        let service = service_on_a_silent_database(&[("a", "gone", "x"), ("b", "gone", "x")]).await;
        let start = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(20), service.anonymize_requester("gone"))
            .await
            .expect("bounded");
        let took = start.elapsed();
        assert!(
            took >= SESSION_REPO_TIMEOUT && took < SESSION_REPO_TIMEOUT + Duration::from_millis(50),
            "{took:?}"
        );
    }

    /// broadcastMusicAudience has its own sessionRepoTimeout: a channel
    /// whose state needs no statement (the retired user is only its last
    /// requester, no track names anybody) still has its publication cut at
    /// 5 s, not left to the pool's 30 s.
    /// On the test's paused clock, as above.
    #[tokio::test(start_paused = true)]
    async fn the_broadcast_has_its_own_time_limit() {
        let service = service_on_a_silent_database(&[("c", "", "gone")]).await;
        let start = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(20), service.anonymize_requester("gone"))
            .await
            .expect("bounded");
        let took = start.elapsed();
        assert!(
            took >= SESSION_REPO_TIMEOUT && took < SESSION_REPO_TIMEOUT + Duration::from_millis(50),
            "{took:?}"
        );
        let bot = service.lookup_bot("c").unwrap();
        assert!(!bot.published_active.load(Ordering::SeqCst));
    }

    /// A Postgres that answers the extended protocol with fixed rows, picked
    /// by a piece of each statement's text: `(piece, [(column, type oid)],
    /// rows)`, a row's None being NULL. Any other statement has no rows.
    /// Values go out in the format the Bind asked for (text or binary; int
    /// columns are int8 or int4).
    type Answer = (
        &'static str,
        Vec<(&'static str, u32)>,
        Vec<Vec<Option<String>>>,
    );

    fn pg_msg(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![kind];
        m.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    fn pg_cstr(b: &[u8], at: usize) -> (String, usize) {
        let end = at + b[at..].iter().position(|&c| c == 0).unwrap_or(0);
        (String::from_utf8_lossy(&b[at..end]).into_owned(), end + 1)
    }

    /// One frontend message's answer on the scripted database.
    fn pg_answer(
        answers: &[Answer],
        statements: &mut HashMap<String, usize>,
        bound: &mut Option<(usize, Vec<i16>)>,
        kind: u8,
        b: &[u8],
    ) -> Vec<u8> {
        const NONE: usize = usize::MAX;
        let mut out = Vec::new();
        match kind {
            b'P' => {
                let (name, at) = pg_cstr(b, 0);
                let (sql, _) = pg_cstr(b, at);
                let which = answers.iter().position(|a| sql.contains(a.0));
                statements.insert(name, which.unwrap_or(NONE));
                out.extend(pg_msg(b'1', &[]));
            }
            b'D' => {
                let (name, _) = pg_cstr(b, 1);
                let which = if b[0] == b'S' {
                    out.extend(pg_msg(b't', &[0, 0]));
                    statements.get(&name).copied().unwrap_or(NONE)
                } else {
                    bound.as_ref().map_or(NONE, |p| p.0)
                };
                match answers.get(which) {
                    Some(a) if !a.1.is_empty() => {
                        let mut d = (a.1.len() as u16).to_be_bytes().to_vec();
                        for (col, oid) in &a.1 {
                            d.extend_from_slice(col.as_bytes());
                            d.push(0);
                            d.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
                            d.extend_from_slice(&oid.to_be_bytes());
                            d.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0]);
                        }
                        out.extend(pg_msg(b'T', &d));
                    }
                    _ => out.extend(pg_msg(b'n', &[])),
                }
            }
            b'B' => {
                let (_, at) = pg_cstr(b, 0);
                let (name, mut at) = pg_cstr(b, at);
                let i16_at = |at: usize| i16::from_be_bytes([b[at], b[at + 1]]);
                let formats = i16_at(at) as usize;
                at += 2 + 2 * formats;
                let values = i16_at(at) as usize;
                at += 2;
                for _ in 0..values {
                    let l = i32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
                    at += 4 + l.max(0) as usize;
                }
                let results = i16_at(at) as usize;
                let fmts = (0..results).map(|k| i16_at(at + 2 + 2 * k)).collect();
                *bound = Some((statements.get(&name).copied().unwrap_or(NONE), fmts));
                out.extend(pg_msg(b'2', &[]));
            }
            b'E' => {
                let (which, fmts) = bound.take().unwrap_or((NONE, Vec::new()));
                let empty = Vec::new();
                let (cols, rows) = answers
                    .get(which)
                    .map_or((&empty, &[][..]), |a| (&a.1, &a.2[..]));
                for row in rows {
                    let mut d = (row.len() as u16).to_be_bytes().to_vec();
                    for (k, v) in row.iter().enumerate() {
                        let binary = match fmts.len() {
                            0 => false,
                            1 => fmts[0] == 1,
                            _ => fmts[k] == 1,
                        };
                        let bytes = v.as_ref().map(|v| match (binary, cols[k].1) {
                            (true, 20) => v.parse::<i64>().unwrap().to_be_bytes().to_vec(),
                            (true, 23) => v.parse::<i32>().unwrap().to_be_bytes().to_vec(),
                            _ => v.as_bytes().to_vec(),
                        });
                        match bytes {
                            None => d.extend_from_slice(&(-1i32).to_be_bytes()),
                            Some(x) => {
                                d.extend_from_slice(&(x.len() as i32).to_be_bytes());
                                d.extend_from_slice(&x);
                            }
                        }
                    }
                    out.extend(pg_msg(b'D', &d));
                }
                out.extend(pg_msg(b'C', format!("SELECT {}\0", rows.len()).as_bytes()));
            }
            b'S' => out.extend(pg_msg(b'Z', b"I")),
            b'Q' => {
                out.extend(pg_msg(b'I', &[]));
                out.extend(pg_msg(b'Z', b"I"));
            }
            b'C' => out.extend(pg_msg(b'3', &[])),
            _ => {}
        }
        out
    }

    async fn scripted_database(answers: Vec<Answer>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let answers = Arc::new(answers);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answers = answers.clone();
                tokio::spawn(async move {
                    let mut len = [0u8; 4];
                    if stream.read_exact(&mut len).await.is_err() {
                        return;
                    }
                    let mut rest = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
                    if stream.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let mut hello = pg_msg(b'R', &[0, 0, 0, 0]);
                    hello.extend(pg_msg(b'K', &[0, 0, 0, 1, 0, 0, 0, 2]));
                    hello.extend(pg_msg(b'Z', b"I"));
                    if stream.write_all(&hello).await.is_err() {
                        return;
                    }
                    let mut statements = HashMap::new();
                    let mut bound = None;
                    loop {
                        let mut head = [0u8; 5];
                        if stream.read_exact(&mut head).await.is_err() || head[0] == b'X' {
                            return;
                        }
                        let n = (u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize)
                            .saturating_sub(4);
                        let mut b = vec![0u8; n];
                        if stream.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        let out = pg_answer(&answers, &mut statements, &mut bound, head[0], &b);
                        if !out.is_empty() && stream.write_all(&out).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        format!("postgres://u:p@127.0.0.1:{port}/none?sslmode=disable")
    }

    /// A connected bot room that plays nothing.
    struct Joined;

    impl MediaRoom for Joined {
        fn play<'a>(
            &'a self,
            _: &'a Track,
            _: u64,
            _: PlaybackCtl,
        ) -> super::super::BoxFut<'a, Result<(), super::super::metadata::Failure>> {
            Box::pin(std::future::pending())
        }
        fn disconnect(&self) {}
    }

    /// The voice channel's participants as the music service reads them.
    struct Seated(Vec<super::super::VoiceState>);

    impl MusicVoice for Seated {
        fn user_voice_state(&self, user_id: &str) -> Option<super::super::VoiceState> {
            self.0.iter().find(|s| s.user_id == user_id).cloned()
        }
        fn channel_participants(&self, channel_id: &str) -> Vec<super::super::VoiceState> {
            self.0
                .iter()
                .filter(|s| s.channel_id == channel_id)
                .cloned()
                .collect()
        }
    }

    /// The live-bot end of AnonymizeMusicRequester's publication
    /// (music_requester_privacy.go:222-226): a channel whose bot is in its
    /// room is published to its current listener, and the bot is then
    /// marked as published active, so its later updates go out too.
    #[tokio::test]
    async fn a_live_bot_is_marked_published_after_the_retirement() {
        let s = |v: &str| Some(v.to_string());
        let (text, int8) = (25, 20);
        let channel_cols = [
            ("id", text),
            ("server_id", text),
            ("name", text),
            ("type", text),
            ("category_id", text),
            ("topic", text),
            ("position", int8),
            ("user_limit", int8),
            ("bitrate", int8),
            ("created_at", int8),
            ("parent_channel_id", text),
            ("starter_message_id", text),
            ("archived_at", int8),
        ];
        let role_cols = [
            ("id", text),
            ("server_id", text),
            ("name", text),
            ("color", text),
            ("position", int8),
            ("permissions", int8),
            ("is_default", int8),
            ("is_owner", int8),
            ("mentionable", int8),
            ("created_at", int8),
        ];
        let admin = crate::servers::perm::ADMIN.to_string();
        let url = scripted_database(vec![
            (
                "SELECT server_id, type FROM channels",
                vec![("server_id", text), ("type", text)],
                vec![vec![s("srv"), s("voice")]],
            ),
            (
                "FROM server_members",
                vec![("?column?", 23)],
                vec![vec![s("1")]],
            ),
            (
                "SELECT id, server_id, name, type, category_id",
                channel_cols.to_vec(),
                vec![vec![
                    s("stage"),
                    s("srv"),
                    s("Stage"),
                    s("voice"),
                    None,
                    None,
                    s("0"),
                    s("0"),
                    s("64000"),
                    s("1"),
                    None,
                    None,
                    None,
                ]],
            ),
            (
                "FROM roles r INNER JOIN user_roles ur",
                role_cols.to_vec(),
                vec![vec![
                    s("r"),
                    s("srv"),
                    s("@everyone"),
                    s("#99AAB5"),
                    s("0"),
                    s(&admin),
                    s("1"),
                    s("0"),
                    s("0"),
                    s("1"),
                ]],
            ),
        ])
        .await;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy(&url)
            .expect("lazy pool");
        let listener = super::super::VoiceState {
            user_id: "listener".into(),
            server_id: "srv".into(),
            channel_id: "stage".into(),
            joined_at: 1,
            channel_generation: 1,
        };
        let service = Service::build(
            pool,
            Arc::new(Seated(vec![listener])),
            Arc::new(super::super::NoMedia),
            IDLE_LEAVE_AFTER,
        )
        .await;
        let bot = Arc::new(Bot::new("stage", "srv"));
        {
            // The retired user only gave the last command: no track names
            // anybody, so the sanitizing asks the database nothing.
            let mut st = bot.st();
            st.room = Some(Arc::new(Joined));
            st.user = Some(("gone".into(), "Gone Name".into()));
        }
        service.maps_mut().bots.insert("stage".into(), bot.clone());
        assert!(!bot.published_active.load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_secs(10), service.anonymize_requester("gone"))
            .await
            .expect("bounded");
        assert_eq!(
            bot.st().user,
            Some(("gone".to_string(), "Deleted User".to_string()))
        );
        assert!(bot.published_active.load(Ordering::SeqCst));
    }

    #[test]
    fn canonical_command_like_go() {
        let c = Command {
            session_id: "s".into(),
            request_id: "r".into(),
            expected_revision: Some(3),
            action: "play".into(),
            url: "https://youtube.com/watch?v=a&b=<c>".into(),
            queue_item_ids: Some(vec![]),
            ..Command::default()
        };
        assert_eq!(
            c.canonical(),
            r#"{"Action":"play","Command":{"session_id":"s","request_id":"r","expected_revision":3,"url":"https://youtube.com/watch?v=a\u0026b=\u003cc\u003e"}}"#
        );
        let c = Command {
            expected_queue_item_id: Some(String::new()),
            seconds: -2,
            mode: "one".into(),
            queue_item_ids: Some(vec!["a".into()]),
            ..Command::default()
        };
        assert_eq!(
            c.canonical(),
            r#"{"Action":"","Command":{"session_id":"","request_id":"","expected_revision":null,"expected_queue_item_id":"","queue_item_ids":["a"],"mode":"one","seconds":-2}}"#
        );
    }

    #[test]
    fn reorder_errors_like_go() {
        let t = |id: &str| Track {
            queue_item_id: id.into(),
            ..Track::default()
        };
        let q = vec![t("a"), t("b")];
        assert!(reorder_tracks(&q, &["b".into(), "a".into()]).is_ok());
        let e = reorder_tracks(&q, &["a".into(), "a".into()]).unwrap_err();
        assert_eq!(e, errf(Sentinel::BadRequest, "queue item set mismatch"));
        assert!(reorder_strict(&q, &["a".into()]).is_none());
    }

    #[tokio::test]
    async fn sample_clock_like_go() {
        let bot = Arc::new(Bot::new("c", "s"));
        let mut ctl = PlaybackCtl {
            cancel: CancelToken::default(),
            bot: bot.clone(),
            service: Weak::new(),
            next: None,
        };
        let frame = Duration::from_millis(20);
        assert_eq!(ctl.write_sample(frame, || true, || Ok(())).await, Ok(()));
        assert!(bot.st().started_at.is_some());
        assert_eq!(ctl.write_sample(frame, || true, || Ok(())).await, Ok(()));
        assert_eq!(bot.st().elapsed, frame * 2);
        // A failed write keeps the clock.
        let failed = ctl.write_sample(frame, || true, || Err("x".into())).await;
        assert_eq!(failed, Err(Some("x".to_string())));
        assert_eq!(bot.st().elapsed, frame * 2);
        // Paused samples wait; Skip ends the wait as a cancellation.
        bot.st().is_paused = true;
        let b2 = bot.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            b2.st().skip_flag = true;
        });
        assert_eq!(ctl.write_sample(frame, || true, || Ok(())).await, Err(None));
        assert_eq!(bot.st().elapsed, frame * 2);
    }

    #[test]
    fn retry_delays_like_go() {
        assert_eq!(transition_delay(1), Duration::from_millis(250));
        assert_eq!(transition_delay(3), Duration::from_secs(1));
        assert_eq!(transition_delay(8), Duration::from_secs(30));
    }
}
