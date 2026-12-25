//! voice_lifecycle.go: the LiveKit side effects of leaving, moderation and
//! server mutes, usage credits, the orphan sweep and the AFK checker.
use crate::logx::err_text;

use super::Voice;
use super::livekit::{Fields, RoomClient, TwirpError, source_number};
use crate::admin::applog::Level;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ORPHAN_GRACE: Duration = Duration::from_secs(35);
const ORPHAN_INTERVAL: Duration = Duration::from_secs(5);
const AFK_INTERVAL: Duration = Duration::from_secs(30);
const UNMUTE_BACKOFFS: [u64; 3] = [1, 2, 4];

fn meta(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn log(v: &Voice, level: Level, user: &str, message: &str, m: &BTreeMap<String, String>) {
    v.app_log
        .log(level, "voice", Some(user), None, message, m, "");
}

// ---------------------------------------------------------------- usage

/// voiceLogger.Error(msg, attrs…, "err", err): the pipeline record Go
/// writes next to each logError row.
fn voice_error(msg: &str, attrs: &[(&str, &str)], err: &str) {
    crate::logx::Rec::error("voice", msg)
        .strs(attrs)
        .err("err", err)
        .log();
}

/// voiceLogger.Info(msg, "user_id", identity, "room", room): the process
/// log only (an info record never reaches app_logs). These are the lines a
/// stop prints for each voice session it evicts.
fn voice_info(msg: &str, identity: &str, room: &str) {
    crate::logx::Rec::info("voice", msg)
        .str("user_id", identity)
        .str("room", room)
        .log();
}

/// voiceLogger.Error("credit usage failed", …).
fn credit_failed(instance: &str, seconds: i64, err: &str) {
    crate::logx::Rec::error("voice", "credit usage failed")
        .str("instance_id", instance)
        .raw("seconds", seconds)
        .err("err", err)
        .log();
}

/// creditUsageSession through the durable credit (enqueue, then record).
pub async fn credit(
    v: &Voice,
    session: &str,
    instance: &str,
    cloud: bool,
    joined: SystemTime,
    ended: SystemTime,
) {
    if !cloud || instance.is_empty() {
        return;
    }
    let seconds = ended
        .duration_since(joined)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if seconds <= 0 {
        return;
    }
    let unix = ended
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (year, month, _) = super::localtime::date_of(unix);
    let run = async {
        for apply in [false, true] {
            store_usage(v, session, instance, year, i64::from(month), seconds, apply).await?;
        }
        Ok::<(), String>(())
    };
    match tokio::time::timeout(Duration::from_secs(10), run).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            credit_failed(instance, seconds, &e);
        }
        Err(_) => {
            credit_failed(instance, seconds, "context deadline exceeded");
        }
    }
}

/// storeVoiceUsage.
async fn store_usage(
    v: &Voice,
    id: &str,
    instance: &str,
    year: i64,
    month: i64,
    seconds: i64,
    apply: bool,
) -> Result<(), String> {
    let e = |e: sqlx::Error| err_text(&e);
    let mut tx = v.pool.begin().await.map_err(e)?;
    sqlx::query("INSERT INTO voice_usage_credits(credit_id,instance_id,year,month,seconds) VALUES($1,$2,$3,$4,$5) ON CONFLICT(credit_id) DO NOTHING")
        .bind(id)
        .bind(instance)
        .bind(year)
        .bind(month)
        .bind(seconds)
        .execute(&mut *tx)
        .await
        .map_err(|err| format!("record usage identity: {err}", err = err_text(&err)))?;
    let row: (String, i64, i64, i64, bool) = sqlx::query_as("SELECT instance_id,year::bigint,month::bigint,seconds::bigint,applied_at IS NOT NULL FROM voice_usage_credits WHERE credit_id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(e)?;
    if row.0 != instance || row.1 != year || row.2 != month || row.3 != seconds {
        return Err("conflict".into());
    }
    if apply && !row.4 {
        sqlx::query(
            "INSERT INTO livekit_monthly_usage(instance_id,year,month,used_seconds)
 VALUES($1,$2,$3,$4) ON CONFLICT(instance_id,year,month)
 DO UPDATE SET used_seconds=livekit_monthly_usage.used_seconds+excluded.used_seconds",
        )
        .bind(instance)
        .bind(year)
        .bind(month)
        .bind(seconds)
        .execute(&mut *tx)
        .await
        .map_err(|err| format!("apply usage credit: {err}", err = err_text(&err)))?;
        sqlx::query(
            "UPDATE voice_usage_credits SET applied_at=CURRENT_TIMESTAMP WHERE credit_id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(e)?;
    }
    tx.commit().await.map_err(e)
}

/// dispatchUsageCredit (voice_usage_operations.go:68-78): in the
/// background, as a tracked child of the voice operations. Refused once
/// ShutdownUsageProducers has closed admission and nothing admitted runs
/// any more: Go then credits in the late caller itself, and so does Rust
/// with the returned `LateCredit`, which an async caller awaits in place.
/// A late caller is never an admitted root operation (a child of one is
/// always admitted), so neither server waits for that credit elsewhere.
#[must_use = "a refused credit is the caller's own: await it or spawn it"]
pub fn dispatch_credit(
    v: &Arc<Voice>,
    session: &str,
    instance: &str,
    cloud: bool,
    joined: SystemTime,
    ended: SystemTime,
) -> Option<LateCredit> {
    if !cloud || instance.is_empty() {
        return None;
    }
    let credit_of = LateCredit {
        v: v.clone(),
        session: session.to_string(),
        instance: instance.to_string(),
        joined,
        ended,
    };
    let Some(running) = OPERATIONS.child() else {
        return Some(credit_of);
    };
    tokio::spawn(async move {
        let _running = running;
        credit_of.run().await
    });
    None
}

/// A usage credit refused admission: it belongs to the late caller, as Go
/// runs it in the caller's goroutine (voice_usage_operations.go:71-77).
pub struct LateCredit {
    v: Arc<Voice>,
    session: String,
    instance: String,
    joined: SystemTime,
    ended: SystemTime,
}

impl LateCredit {
    /// The credit, in the caller.
    pub async fn run(self) {
        credit(
            &self.v,
            &self.session,
            &self.instance,
            true,
            self.joined,
            self.ended,
        )
        .await
    }

    /// For a caller that is a synchronous function (DisconnectServerMember
    /// and DeleteVoiceChannel through `disconnect_locked` and the channel
    /// detach): the credit runs in a task of its own, not counted, as the
    /// late caller's goroutine is not in Go. It goes on before the credit
    /// is written, where Go's caller waits for it.
    pub fn spawn(self) {
        tokio::spawn(self.run());
    }
}

/// voiceOperations.child for work Go runs as a child or through
/// dispatchDisconnectCleanup (LiveKit removals, deleted-channel cleanup):
/// a tracked task while admission takes it; once refused, the work is the
/// caller's (dispatchDisconnectCleanup runs it inline), and here, as the
/// callers are synchronous, a task that is not counted.
pub fn spawn_child(work: impl Future<Output = ()> + Send + 'static) {
    let running = OPERATIONS.child();
    tokio::spawn(async move {
        let _running = running;
        work.await
    });
}

/// voiceOperations.begin (voice_usage_operations.go:19-30): a root voice
/// operation (JoinChannel, leaveChannel, AdminUpdateState, MoveUser,
/// AdminDisconnectUser, sweepOrphanStates, and the revocations that go on
/// unadmitted) is admitted until ShutdownUsageProducers closes admission;
/// while it runs, its children are admitted and closeAndWait waits for it.
/// The guard's drop is `finish`.
pub fn begin() -> Option<Operation> {
    OPERATIONS.begin()
}

/// voiceOperations: the root voice operations running, the children
/// (credits and LiveKit cleanup) still running in the background, and
/// whether ShutdownUsageProducers has closed admission.
struct Operations {
    state: std::sync::Mutex<OpsState>,
    idle: tokio::sync::Notify,
}

struct OpsState {
    closing: bool,
    active: usize,
}

static OPERATIONS: Operations = Operations::new();

/// One admitted operation, root or child; its drop is `finish`.
pub struct Operation(&'static Operations);

impl Operations {
    const fn new() -> Operations {
        Operations {
            state: std::sync::Mutex::new(OpsState {
                closing: false,
                active: 0,
            }),
            idle: tokio::sync::Notify::const_new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, OpsState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// begin: refused once admission is closed.
    fn begin(&'static self) -> Option<Operation> {
        let mut st = self.state();
        if st.closing {
            return None;
        }
        st.active = st.active.saturating_add(1);
        Some(Operation(self))
    }

    /// child: admitted unless admission is closed and nothing is running.
    fn child(&'static self) -> Option<Operation> {
        let mut st = self.state();
        if st.closing && st.active == 0 {
            return None;
        }
        st.active = st.active.saturating_add(1);
        Some(Operation(self))
    }

    fn finish(&self) {
        let mut st = self.state();
        st.active = st.active.saturating_sub(1);
        if st.active == 0 {
            self.idle.notify_waiters();
        }
    }

    /// closeAndWait: admission closes for good, then the wait for every
    /// admitted operation.
    async fn close_and_wait(&self) {
        loop {
            let idle = self.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            {
                let mut st = self.state();
                st.closing = true;
                if st.active == 0 {
                    return;
                }
            }
            idle.await;
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// ShutdownUsageProducers (voiceOperations.closeAndWait): admission closes
/// and the call returns when no root operation and no child is running.
pub async fn usage_producers_wait() {
    OPERATIONS.close_and_wait().await;
}

// ---------------------------------------------------------------- LiveKit

fn not_found(e: &TwirpError) -> bool {
    e.not_found_text()
}

/// The server's instance and a RoomService client, logging failures with
/// the given prefix.
async fn client_for(
    v: &Voice,
    deadline: tokio::time::Instant,
    server: &str,
    channel: &str,
    identity: &str,
    prefix: &str,
) -> Option<RoomClient> {
    let read = super::repo::instance_by_server(&v.pool, server);
    let inst = match crate::db::by(deadline, sqlx::Error::PoolTimedOut, read).await {
        Ok(Some(i)) => i,
        res => {
            let err = match res {
                Err(e) => format!(
                    "failed to get livekit instance by server: {}",
                    crate::logx::db_err_text(&e)
                ),
                _ => "not found".to_string(),
            };
            voice_error(
                &format!("{prefix}: livekit instance lookup failed"),
                &[("server_id", server)],
                &err,
            );
            log(
                v,
                Level::Error,
                identity,
                &format!("{prefix}: LiveKit instance lookup failed"),
                &meta(&[
                    ("server_id", server),
                    ("channel_id", channel),
                    ("error", &err),
                ]),
            );
            return None;
        }
    };
    let key = super::token::plain_credentials(v, &inst);
    match key {
        Ok((k, s)) => Some(RoomClient::new(&inst.url, &k, &s)),
        Err(e) => {
            voice_error(
                &format!("{prefix}: api key decrypt failed"),
                &[("channel_id", channel)],
                &e,
            );
            log(
                v,
                Level::Error,
                identity,
                &format!("{prefix}: API key decrypt failed"),
                &meta(&[("channel_id", channel), ("error", &e)]),
            );
            None
        }
    }
}

/// What one removal has for its look-ups and its call
/// (voice_lifecycle.go:267, 287).
pub fn removal_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(10)
}

/// removeParticipantFromLiveKitInServer.
pub async fn remove_in_server(
    v: &Voice,
    deadline: tokio::time::Instant,
    server: &str,
    channel: &str,
    identity: &str,
    returned: Option<&(dyn Fn() -> bool + Sync)>,
) {
    let Some(client) =
        client_for(v, deadline, server, channel, identity, "removeParticipant").await
    else {
        return;
    };
    let room = format!("{server}:{channel}");
    if returned.is_some_and(|f| f()) {
        voice_info(
            "removeParticipant: user is back in the channel, departure eviction skipped",
            identity,
            &room,
        );
        return;
    }
    let late = TwirpError::transport("failed to do request: context deadline exceeded");
    let call = client.remove_participant(&room, identity);
    if let Err(e) = crate::db::by(deadline, late, call).await {
        let text = err_text(&e);
        let m = meta(&[("room", &room), ("channel_id", channel), ("error", &text)]);
        if not_found(&e) {
            voice_info(
                "removeParticipant: participant already gone (not found)",
                identity,
                &room,
            );
            log(
                v,
                Level::Info,
                identity,
                "removeParticipant: participant already left LiveKit",
                &m,
            );
        } else {
            voice_error(
                "removeParticipant: LiveKit API call failed",
                &[("user_id", identity), ("room", &room)],
                &text,
            );
            log(
                v,
                Level::Error,
                identity,
                "removeParticipant: LiveKit API call failed",
                &m,
            );
        }
        return;
    }
    voice_info(
        "removeParticipant: successfully removed participant",
        identity,
        &room,
    );
}

/// removeParticipantFromLiveKit: the channel's server from the database.
pub async fn remove(v: &Voice, channel: &str, identity: &str) {
    let deadline = removal_deadline();
    let read = super::repo::channel(&v.pool, channel);
    let server = match crate::db::by(deadline, sqlx::Error::PoolTimedOut, read).await {
        Ok(Some((server, _, _))) => server,
        res => {
            let err = match res {
                Err(e) => format!("failed to get channel: {}", crate::logx::db_err_text(&e)),
                _ => "not found".to_string(),
            };
            voice_error(
                "removeParticipant: channel lookup failed",
                &[("channel_id", channel)],
                &err,
            );
            log(
                v,
                Level::Error,
                identity,
                "removeParticipant: channel lookup failed",
                &meta(&[("channel_id", channel), ("error", &err)]),
            );
            return;
        }
    };
    remove_in_server(v, deadline, &server, channel, identity, None).await;
}

/// removeParticipantAndScreenShareFromLiveKit.
pub async fn remove_with_screen_share(v: &Voice, channel: &str, user: &str) {
    remove(v, channel, user).await;
    remove(v, channel, &format!("{user}_ss")).await;
}

/// removeDepartedParticipantFromLiveKit: skipped when the user is back in
/// the channel (and, for the screen share, streaming again).
pub async fn remove_departed(v: &Arc<Voice>, server: &str, channel: &str, user: &str) {
    for screen in [false, true] {
        let identity = if screen {
            format!("{user}_ss")
        } else {
            user.to_string()
        };
        let vv = v.clone();
        let (u, c) = (user.to_string(), channel.to_string());
        let returned = move || {
            vv.user_state(&u)
                .is_some_and(|s| s.channel_id == c && (!screen || s.is_streaming))
        };
        let deadline = removal_deadline();
        remove_in_server(v, deadline, server, channel, &identity, Some(&returned)).await;
    }
}

/// applyServerMuteToLiveKit.
pub async fn apply_server_mute(v: &Arc<Voice>, channel: &str, user: &str) {
    // setupCtx: both look-ups; each attempt has its own ten seconds.
    let setup = tokio::time::Instant::now() + Duration::from_secs(10);
    let read = super::repo::channel(&v.pool, channel);
    let server = match crate::db::by(setup, sqlx::Error::PoolTimedOut, read).await {
        Ok(Some((server, _, _))) => server,
        res => {
            let err = match res {
                Err(e) => format!("failed to get channel: {}", crate::logx::db_err_text(&e)),
                _ => "not found".to_string(),
            };
            voice_error(
                "applyServerMute: channel lookup failed",
                &[("channel_id", channel)],
                &err,
            );
            log(
                v,
                Level::Error,
                user,
                "applyServerMute: channel lookup failed",
                &meta(&[("channel_id", channel), ("error", &err)]),
            );
            return;
        }
    };
    let Some(client) = client_for(v, setup, &server, channel, user, "applyServerMute").await else {
        return;
    };
    let room = format!("{server}:{channel}");
    if v.current_server_mute(user, &server) {
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            attempt_mute(v, &client, &room, channel, user, true),
        )
        .await;
        return;
    }
    let mut last = String::new();
    for attempt in 0..=UNMUTE_BACKOFFS.len() {
        match tokio::time::timeout(
            Duration::from_secs(10),
            attempt_mute(v, &client, &room, channel, user, false),
        )
        .await
        {
            Ok(Ok(())) => return,
            Ok(Err(e)) => last = e,
            Err(_) => last = "context deadline exceeded".into(),
        }
        let Some(wait) = UNMUTE_BACKOFFS.get(attempt) else {
            break;
        };
        crate::logx::Rec::info("voice", "applyServerMute: unmute attempt failed, retrying")
            .str("user_id", user)
            .str("room", &room)
            .raw("attempt", attempt + 1)
            .err("err", &last)
            .log();
        tokio::time::sleep(Duration::from_secs(*wait)).await;
    }
    crate::logx::Rec::error(
        "voice",
        "applyServerMute: unmute failed after retries, evicting to force a reconnect",
    )
    .str("user_id", user)
    .str("room", &room)
    .raw("attempts", UNMUTE_BACKOFFS.len() + 1)
    .err("err", &last)
    .log();
    log(
        v,
        Level::Error,
        user,
        "applyServerMute: unmute failed after retries — evicted participant to force a fresh token",
        &meta(&[("room", &room), ("channel_id", channel), ("error", &last)]),
    );
    remove(v, channel, user).await;
}

/// attemptServerMuteUpdate.
async fn attempt_mute(
    v: &Voice,
    client: &RoomClient,
    room: &str,
    channel: &str,
    user: &str,
    muted: bool,
) -> Result<(), String> {
    let muted_text = if muted { "true" } else { "false" };
    let participant = match client.get_participant(room, user).await {
        Ok(p) => p,
        Err(e) => {
            let text = err_text(&e);
            let m = meta(&[
                ("room", room),
                ("channel_id", channel),
                ("error", &text),
                ("muted", muted_text),
            ]);
            if not_found(&e) {
                voice_info(
                    "applyServerMute: participant not in LiveKit room (not found)",
                    user,
                    room,
                );
                log(
                    v,
                    Level::Info,
                    user,
                    "applyServerMute: participant not connected to LiveKit",
                    &m,
                );
                return Ok(());
            }
            voice_error(
                "applyServerMute: GetParticipant failed",
                &[("user_id", user), ("room", room)],
                &text,
            );
            log(
                v,
                Level::Error,
                user,
                "applyServerMute: GetParticipant failed",
                &m,
            );
            return Err(text);
        }
    };
    // buildServerMutePermission.
    let mut perm = participant.permission.clone().unwrap_or_else(|| {
        let mut f = Fields::default();
        f.set_bool(1, true);
        f.set_bool(3, true);
        f
    });
    perm.set_bool(2, !muted);
    if !muted {
        // currentVoicePermissions; Go returns the error as it is.
        let roles = super::repo::channel_perms_fresh(&v.pool, user, channel)
            .await
            .map_err(|e| err_text(&e))?;
        let sources: Vec<u64> = super::token::publish_sources(roles, false)
            .into_iter()
            .map(source_number)
            .collect();
        perm.set_packed(9, &sources);
        perm.set_bool(2, !sources.is_empty());
    }
    if let Err(e) = client
        .update_participant_permission(room, user, &perm)
        .await
    {
        let text = err_text(&e);
        let m = meta(&[
            ("room", room),
            ("channel_id", channel),
            ("error", &text),
            ("muted", muted_text),
        ]);
        if not_found(&e) {
            voice_info(
                "applyServerMute: participant already gone (not found)",
                user,
                room,
            );
            log(
                v,
                Level::Info,
                user,
                "applyServerMute: participant already left LiveKit",
                &m,
            );
            return Ok(());
        }
        voice_error(
            "applyServerMute: UpdateParticipant failed",
            &[("user_id", user), ("room", room)],
            &text,
        );
        log(
            v,
            Level::Error,
            user,
            "applyServerMute: UpdateParticipant failed",
            &m,
        );
        return Err(text);
    }
    crate::logx::Rec::info("voice", "applyServerMute: updated LiveKit publish grant")
        .str("user_id", user)
        .str("room", room)
        .raw("muted", muted)
        .log();
    if !muted {
        return Ok(());
    }
    // mutePublishedMicrophone: the first microphone track.
    if let Some(track) = participant
        .tracks
        .iter()
        .find(|t| t.source == source_number(super::livekit::MICROPHONE))
        && let Err(e) = client.mute_published_track(room, user, &track.sid).await
    {
        voice_error(
            "applyServerMute: MutePublishedTrack failed",
            &[("user_id", user), ("room", room), ("track_sid", &track.sid)],
            &e.to_string(),
        );
        log(
            v,
            Level::Error,
            user,
            "applyServerMute: MutePublishedTrack failed",
            &meta(&[
                ("room", room),
                ("channel_id", channel),
                ("track_sid", &track.sid),
                ("error", &e.to_string()),
            ]),
        );
    }
    Ok(())
}

/// EnforceModerationOnJoin (the webhook's participant_joined).
pub async fn enforce_on_join(v: &Arc<Voice>, server: &str, channel: &str, user: &str) {
    // voice_lifecycle.go:762-766: tracked when admitted; a late webhook
    // still enforces, unadmitted. Its LiveKit cleanup is a child
    // (dispatchDisconnectCleanup).
    let _operation = begin();
    let ch = tokio::time::timeout(
        Duration::from_secs(3),
        super::repo::channel(&v.pool, channel),
    )
    .await;
    let valid = matches!(&ch, Ok(Ok(Some((s, kind, _)))) if s == server && kind == "voice");
    if !valid {
        let err = match &ch {
            Ok(Err(e)) => crate::logx::db_err_text(e),
            Ok(Ok(None)) => "not found".to_string(),
            Err(_) => "context deadline exceeded".to_string(),
            _ => String::new(),
        };
        crate::logx::Rec::warn(
            "voice",
            "EnforceModerationOnJoin: evicting participant from missing or mismatched voice channel",
        )
        .str("server_id", server)
        .str("channel_id", channel)
        .str("user_id", user)
        .err("err", &err)
        .log();
        for identity in [user.to_string(), format!("{user}_ss")] {
            let (v, s, c) = (v.clone(), server.to_string(), channel.to_string());
            spawn_child(async move {
                remove_in_server(&v, removal_deadline(), &s, &c, &identity, None).await;
            });
        }
        return;
    }
    let mut moderated = false;
    if user != format!("{}:{channel}", super::MUSIC_BOT_USER_ID) {
        // currentVoicePermissions: any error, the fence giving up included,
        // counts as moderated.
        moderated = match super::repo::channel_perms_fresh(&v.pool, user, channel).await {
            Ok(p) => v.check_connect(user, channel, p).is_err(),
            Err(_) => true,
        };
    }
    match super::repo::timed_out(&v.pool, server, user).await {
        Ok(true) => moderated = true,
        Ok(false) => {}
        Err(e) => crate::logx::Rec::error("voice", "EnforceModerationOnJoin: timeout check failed")
            .str("server_id", server)
            .str("user_id", user)
            .err("err", &crate::logx::err_text(&e))
            .log(),
    }
    if !moderated {
        match super::repo::banned(&v.pool, server, user).await {
            Ok(true) => moderated = true,
            Ok(false) => {}
            Err(e) => crate::logx::Rec::error("voice", "EnforceModerationOnJoin: ban check failed")
                .str("server_id", server)
                .str("user_id", user)
                .err("err", &crate::logx::err_text(&e))
                .log(),
        }
    }
    if moderated {
        crate::logx::Rec::info(
            "voice",
            "EnforceModerationOnJoin: evicting moderated participant",
        )
        .str("server_id", server)
        .str("channel_id", channel)
        .str("user_id", user)
        .log();
        let (v, c, u) = (v.clone(), channel.to_string(), user.to_string());
        spawn_child(async move { remove_with_screen_share(&v, &c, &u).await });
        return;
    }
    if v.current_server_mute(user, server) {
        crate::logx::Rec::info(
            "voice",
            "EnforceModerationOnJoin: re-applying server-mute grant on join",
        )
        .str("server_id", server)
        .str("channel_id", channel)
        .str("user_id", user)
        .log();
        let (v, c, u) = (v.clone(), channel.to_string(), user.to_string());
        spawn_child(async move { apply_server_mute(&v, &c, &u).await });
    }
}

// ---------------------------------------------------------------- sweeps

/// StartOrphanCleanup: every 5 s, sessions whose user has been offline for
/// 35 s are removed.
pub fn start_orphan_sweep(v: Arc<Voice>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + ORPHAN_INTERVAL,
            ORPHAN_INTERVAL,
        );
        // time.Ticker keeps one missed tick, not all of them.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            sweep_orphans(&v).await;
        }
    })
}

async fn sweep_orphans(v: &Arc<Voice>) {
    // voice_lifecycle.go:76-80: a root operation; none once admission is
    // closed.
    let Some(_operation) = begin() else {
        return;
    };
    let online: HashSet<String> = crate::hub::publish::online_user_ids().into_iter().collect();
    let ended = SystemTime::now();
    let orphans = v.sweep_orphans_locked(&online);
    for (o, offline) in &orphans {
        log(
            v,
            Level::Info,
            &o.user,
            "orphan cleanup: stale voice state removed",
            &meta(&[
                ("channel_id", &o.channel),
                ("offline_seconds", &format!("{:.0}", offline.as_secs_f64())),
            ]),
        );
    }
    for (o, _) in &orphans {
        if o.channel_empty {
            super::music_stop_all_for_channel(&o.channel);
        }
    }
    for (o, _) in &orphans {
        remove_departed(v, &o.server, &o.channel, &o.user).await;
        credit(
            v,
            &o.usage_session,
            &o.instance,
            o.cloud,
            o.joined_at,
            ended,
        )
        .await;
    }
}

/// StartAFKChecker: every 30 s, idle non-streaming users past their
/// server's AFK timeout are told why and removed.
pub fn start_afk_checker(v: Arc<Voice>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + AFK_INTERVAL, AFK_INTERVAL);
        loop {
            ticker.tick().await;
            let _ = tokio::time::timeout(Duration::from_secs(10), sweep_afk(&v)).await;
        }
    })
}

async fn sweep_afk(v: &Arc<Voice>) {
    let now = Instant::now();
    let candidates: Vec<(String, String, Instant)> = {
        let l = v.lock();
        l.st.states
            .iter()
            .filter(|(_, s)| !s.is_streaming)
            .map(|(k, s)| (k.clone(), s.channel_id.clone(), s.last_activity))
            .collect()
    };
    if candidates.is_empty() {
        return;
    }
    // channel -> (timeout, server, channel name, server name)
    let mut policies: HashMap<String, (Duration, String, String, String)> = HashMap::new();
    let mut kick = Vec::new();
    for (user, channel, idle_since) in candidates {
        if !policies.contains_key(&channel) {
            let Ok(Some((server, _, name))) = super::repo::channel(&v.pool, &channel).await else {
                continue;
            };
            let row: Option<(String, i64)> = sqlx::query_as(
                "SELECT name, afk_timeout_minutes::bigint FROM servers WHERE id = $1",
            )
            .bind(&server)
            .fetch_optional(&v.pool)
            .await
            .ok()
            .flatten();
            let Some((server_name, minutes)) = row else {
                continue;
            };
            policies.insert(
                channel.clone(),
                (
                    Duration::from_secs(minutes.max(0) as u64 * 60),
                    server,
                    name,
                    server_name,
                ),
            );
        }
        let (timeout, server, name, server_name) = policies[&channel].clone();
        if timeout.is_zero() {
            continue;
        }
        if now.duration_since(idle_since) >= timeout {
            kick.push((user, channel, server, name, server_name));
        }
    }
    for (user, channel, server, name, server_name) in kick {
        crate::logx::Rec::info("voice", "AFK kick: idle too long")
            .str("user_id", &user)
            .str("channel_id", &channel)
            .str("server_id", &server)
            .log();
        crate::hub::publish::to_user(
            &user,
            crate::hub::Frame {
                op: "voice_afk_kick",
                data: &crate::goresp::Obj::new()
                    .str("channel_id", &channel)
                    .str("channel_name", &name)
                    .str("server_name", &server_name)
                    .finish(),
                ..crate::hub::Frame::default()
            },
        );
        v.leave(&user, false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operations() -> &'static Operations {
        Box::leak(Box::new(Operations::new()))
    }

    /// voice_usage_operations.go:31-43 and 52-66: closeAndWait closes
    /// admission and waits for what was admitted; while something admitted
    /// is still running a child is still taken in (and waited for), and
    /// once nothing is, a child is refused, so its credit runs in the
    /// caller instead of in a task the exit could cut.
    #[tokio::test]
    async fn closing_admission_refuses_late_credits_once_idle() {
        let ops = operations();
        let first = ops.child().expect("open admission");
        let closer = tokio::spawn(ops.close_and_wait());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closer.is_finished(), "waits for the running credit");
        // Closing, one still running: a child joins it.
        let second = ops.child().expect("joins a running operation");
        drop(first);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closer.is_finished(), "waits for the child too");
        drop(second);
        tokio::time::timeout(Duration::from_secs(2), closer)
            .await
            .expect("returns once idle")
            .expect("join");
        // Closed and idle: refused, for good.
        assert!(ops.child().is_none());
        ops.close_and_wait().await;
        assert!(ops.child().is_none());
    }

    /// voice_usage_operations.go:19-30, 52-66: closeAndWait waits for a
    /// root operation that is running (a leave, say), a credit the root
    /// dispatches after admission closed is admitted as its child and
    /// waited for too, and a new root is refused at once.
    #[tokio::test]
    async fn closing_waits_for_a_running_root_and_its_late_child() {
        let ops = operations();
        let root = ops.begin().expect("open admission");
        let closer = tokio::spawn(ops.close_and_wait());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closer.is_finished(), "waits for the running root");
        assert!(ops.begin().is_none(), "a new root is refused once closing");
        let credit = ops.child().expect("the root's credit is its child");
        drop(root);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closer.is_finished(), "waits for the root's child");
        drop(credit);
        tokio::time::timeout(Duration::from_secs(2), closer)
            .await
            .expect("returns once idle")
            .expect("join");
        assert!(ops.begin().is_none());
        assert!(ops.child().is_none());
    }

    fn voice(pool: sqlx::PgPool) -> Arc<Voice> {
        let audit = crate::audit::Audit::start(pool.clone());
        let app_log = crate::admin::applog::AppLog::start(pool.clone());
        let none = String::new;
        let (url, key, secret) = (none(), none(), none());
        Arc::new(Voice::new(
            pool, [0; 32], url, key, secret, false, audit, app_log,
        ))
    }

    /// "target" in the channel "c" of the server "s".
    fn session() -> super::super::state::VoiceState {
        super::super::state::VoiceState {
            user_id: "target".into(),
            channel_id: "c".into(),
            server_id: "s".into(),
            username: String::new(),
            display_name: String::new(),
            avatar_url: String::new(),
            is_muted: false,
            is_deafened: false,
            is_streaming: false,
            is_server_muted: false,
            is_server_deafened: false,
            last_activity: Instant::now(),
            joined_at: SystemTime::now() - Duration::from_secs(120),
            usage_session_id: "session".into(),
            channel_generation: 0,
            livekit_instance_id: "i".into(),
            livekit_is_cloud: true,
            force_moved: false,
            session: 1,
        }
    }

    /// What a permission of a channel is read from. The role "r" may
    /// everything but administrate, and nothing in the channel "closed".
    const PERMISSIONS: &str = "
        CREATE TABLE channels (id text, server_id text, name text, type text, category_id text,
            topic text, position bigint, user_limit bigint, bitrate bigint, created_at timestamptz,
            parent_channel_id text, starter_message_id text, archived_at timestamptz);
        CREATE TABLE roles (id text, server_id text, name text, color text, position bigint,
            permissions bigint, is_default bigint, is_owner bigint, mentionable bigint,
            created_at timestamptz);
        CREATE TABLE user_roles (user_id text, role_id text, server_id text);
        CREATE TABLE channel_permissions (channel_id text, role_id text, allow bigint, deny bigint);
        INSERT INTO channels SELECT id, 's', id, 'voice', NULL, NULL, 0, 0, 0, now()
            FROM unnest(ARRAY['c', 'open', 'closed']) id;
        INSERT INTO roles VALUES ('r', 's', 'r', '', 1, 2147483135, 0, 0, 0, now());
        INSERT INTO user_roles SELECT 'u' || n, 'r', 's' FROM generate_series(1, 40) n;
        INSERT INTO channel_permissions VALUES ('closed', 'r', 0, 2147483135)";

    /// A recheck of a full channel asks as much as one of a single session,
    /// so a slow link does not run it out of its five seconds.
    #[tokio::test]
    async fn a_recheck_reads_a_channel_at_once() {
        let Some((pool, beside)) = crate::db::tests::schema(1, PERMISSIONS).await else {
            return;
        };
        let users: Vec<String> = (0..=40).map(|n| format!("u{n}")).collect();
        let perms = super::super::state::bulk_perms(&pool, &users, "open").await;
        let perms = perms.unwrap();
        assert_eq!(perms.len(), 41);
        assert_eq!((perms["u0"], perms["u40"]), (0, 2_147_483_135));
        let statements: i64 = sqlx::query_scalar(
            "SELECT sum(generic_plans + custom_plans)::bigint FROM pg_prepared_statements
             WHERE statement NOT LIKE '%pg_prepared_statements%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(statements, 3);
        pool.close().await;
        crate::db::tests::drop_schema(beside).await;
    }

    /// Held by the tests that run counted operations of the voice service:
    /// the count is the process's.
    static COUNTED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn active_is(want: usize) -> bool {
        let began = Instant::now();
        while OPERATIONS.state().active != want {
            if began.elapsed() > Duration::from_secs(30) {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }

    /// A member loses the role that let them into the channel: the recheck
    /// finds a connection, because the caller has given its own back, and
    /// puts them out. The pool has only the one.
    #[tokio::test]
    async fn a_revocation_leaves_its_connection_to_the_recheck() {
        use sqlx::Connection;
        let Some((pool, mut beside)) = crate::db::tests::schema(1, PERMISSIONS).await else {
            return;
        };
        let _counted = COUNTED.lock().await;
        let boss =
            "INSERT INTO roles VALUES ('top', 's', 'top', '', 9, 2147483647, 0, 1, 0, now());
            INSERT INTO user_roles VALUES ('boss', 'top', 's'), ('target', 'r', 's')";
        sqlx::raw_sql(boss).execute(&mut beside).await.unwrap();
        let voice = voice(pool.clone());
        voice.lock().st.states.insert("target".into(), session());
        super::super::TEST_VOICE.set(Some(voice.clone()));
        let audit = crate::audit::Audit::start(pool.clone());
        let servers = crate::servers::Servers::new(pool.clone(), audit, String::new(), [0; 32]);
        // Still allowed: a recheck leaves them.
        super::super::permissions_invalidated("target").await;
        assert!(voice.lock().st.states.contains_key("target"));
        servers.delete_role("s", "boss", "r").await.unwrap();
        assert!(!voice.lock().st.states.contains_key("target"));
        super::super::TEST_VOICE.set(None);
        assert!(active_is(0).await);
        pool.close().await;
        beside.ping().await.unwrap();
        crate::db::tests::drop_schema(beside).await;
    }

    /// The target switches channels while the permission in the old one is
    /// read: what counts is the permission in the new one, for a server
    /// deafen and for a disconnect.
    #[tokio::test]
    async fn a_target_that_moved_is_checked_again() {
        use sqlx::Connection;
        let Some((pool, mut beside)) = crate::db::tests::schema(2, PERMISSIONS).await else {
            return;
        };
        let _counted = COUNTED.lock().await;
        // Open already: the five seconds are for the permissions.
        drop(crate::db::tests::both(&pool).await);
        for (to, kick) in [
            ("open", false),
            ("closed", false),
            ("open", true),
            ("closed", true),
        ] {
            let voice = voice(pool.clone());
            voice.lock().st.states.insert("target".into(), session());
            let mut held = beside.begin().await.unwrap();
            let lock = "LOCK TABLE channel_permissions";
            sqlx::raw_sql(lock).execute(&mut *held).await.unwrap();
            let asking = async {
                let done = match kick {
                    true => voice.admin_disconnect("u1", "target").await,
                    false => {
                        let deafen = Some(true);
                        voice.admin_update_state("u1", "target", None, deafen).await
                    }
                };
                done.map_err(|e| e.message())
            };
            let moving = async {
                let reading = "SELECT count(*) FROM pg_locks
                     WHERE relation = 'channel_permissions'::regclass AND NOT granted";
                crate::db::tests::until(&mut held, reading, 1).await;
                let mut l = voice.lock();
                let s = l.st.states.get_mut("target").unwrap();
                s.channel_id = to.into();
                s.channel_generation += 1;
                drop(l);
                held.rollback().await.unwrap();
            };
            let (got, ()) = tokio::join!(asking, moving);
            let deafened = voice
                .lock()
                .st
                .states
                .get("target")
                .map(|s| s.is_server_deafened);
            match (to, kick) {
                ("open", true) => assert_eq!((got, deafened), (Ok(()), None)),
                ("open", false) => assert_eq!((got, deafened), (Ok(()), Some(true))),
                (_, kick) => {
                    let what = if kick { "move" } else { "deafen" };
                    let refused = format!("forbidden: {what} members permission required");
                    assert_eq!((got, deafened), (Err(refused), Some(false)));
                }
            }
            assert!(active_is(0).await);
        }
        pool.close().await;
        crate::db::tests::drop_schema(beside).await;
    }

    /// Ten seconds for the look-ups and the call of one removal, and for
    /// the look-ups of a mute.
    #[tokio::test]
    async fn the_look_ups_of_a_removal_and_a_mute_have_a_limit() {
        for mute in [false, true] {
            let ((), took) = crate::db::tests::unanswered(async |pool: sqlx::PgPool| {
                let v = voice(pool);
                if mute {
                    apply_server_mute(&v, "c", "u").await;
                } else {
                    remove(&v, "c", "u").await;
                }
            })
            .await;
            assert!(took.as_secs() <= 11, "{took:?}");
            tokio::time::resume();
        }
    }

    /// The voice service's operations are the counted ones: each root
    /// (voice_state.go:167, voice_admin.go:44, 202, 822) is running while it
    /// waits for the database, here one that never answers, and is finished
    /// once it ends; what a leave leaves running in the background
    /// (voice_state.go:721-730) is counted after the leave itself returned.
    #[tokio::test]
    async fn the_voice_operations_are_tracked() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("an ephemeral port");
        let port = listener.local_addr().expect("address").port();
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                open.push(socket);
            }
        });
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(60))
            .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/d"))
            .expect("lazy pool");
        let voice = voice(pool);
        voice.lock().st.states.insert("target".into(), session());
        let _counted = COUNTED.lock().await;
        // What the test before left behind ends with its runtime.
        assert!(active_is(0).await);
        let v = voice.clone();
        let join = async move { drop(v.join("u", "u", "", "", "c", false, false).await) };
        let v = voice.clone();
        let mute = async move { drop(v.admin_update_state("a", "target", Some(true), None).await) };
        let v = voice.clone();
        let moved = async move { drop(v.move_user("a", "target", "c2").await) };
        let v = voice.clone();
        let kick = async move { drop(v.admin_disconnect("a", "target").await) };
        type Root = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;
        let roots: [(&str, Root); 4] = [
            ("JoinChannel", Box::pin(join)),
            ("AdminUpdateState", Box::pin(mute)),
            ("MoveUser", Box::pin(moved)),
            ("AdminDisconnectUser", Box::pin(kick)),
        ];
        for (name, root) in roots {
            let task = tokio::spawn(root);
            assert!(active_is(1).await, "{name} is not counted while it runs");
            task.abort();
            assert!(active_is(0).await, "{name} is still counted after its end");
        }
        voice.leave("target", true).await;
        // The LiveKit removal and the usage credit.
        assert_eq!(OPERATIONS.state().active, 2);
    }

    /// Before the stop nothing is refused, and the wait returns at once
    /// when nothing runs.
    #[tokio::test]
    async fn open_admission_takes_every_credit() {
        let ops = operations();
        for _ in 0..3 {
            drop(ops.child().expect("open"));
        }
        tokio::time::timeout(Duration::from_secs(1), ops.close_and_wait())
            .await
            .expect("nothing to wait for");
    }
}
