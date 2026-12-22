//! voice_lifecycle.go: the LiveKit side effects of leaving, moderation and
//! server mutes, usage credits, the orphan sweep and the AFK checker.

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
        .forward();
}

/// voiceLogger.Info(msg, "user_id", identity, "room", room): the process
/// log only (an info record never reaches app_logs). These are the lines a
/// stop prints for each voice session it evicts.
fn voice_info(msg: &str, identity: &str, room: &str) {
    eprintln!("INFO voice {msg} user_id={identity} room={room}");
}

/// voiceLogger.Error("credit usage failed", …).
fn credit_failed(instance: &str, seconds: i64, err: &str) {
    crate::logx::Rec::error("voice", "credit usage failed")
        .str("instance_id", instance)
        .raw("seconds", seconds)
        .err("err", err)
        .forward();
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
            eprintln!(
                "ERROR service.voice credit usage failed instance_id={instance} seconds={seconds} err={e}"
            );
            credit_failed(instance, seconds, &e);
        }
        Err(_) => {
            eprintln!(
                "ERROR service.voice credit usage failed instance_id={instance} seconds={seconds} err=context deadline exceeded"
            );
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
    let e = |e: sqlx::Error| e.to_string();
    let mut tx = v.pool.begin().await.map_err(e)?;
    sqlx::query("INSERT INTO voice_usage_credits(credit_id,instance_id,year,month,seconds) VALUES($1,$2,$3,$4,$5) ON CONFLICT(credit_id) DO NOTHING")
        .bind(id)
        .bind(instance)
        .bind(year)
        .bind(month)
        .bind(seconds)
        .execute(&mut *tx)
        .await
        .map_err(|err| format!("record usage identity: {err}"))?;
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
        .map_err(|err| format!("apply usage credit: {err}"))?;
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

/// dispatchUsageCredit: in the background.
pub fn dispatch_credit(
    v: &Arc<Voice>,
    session: &str,
    instance: &str,
    cloud: bool,
    joined: SystemTime,
    ended: SystemTime,
) {
    if !cloud || instance.is_empty() {
        return;
    }
    let (v, s, i) = (v.clone(), session.to_string(), instance.to_string());
    let running = Producer::begin();
    tokio::spawn(async move {
        let _running = running;
        credit(&v, &s, &i, cloud, joined, ended).await
    });
}

/// voiceOperations: the usage credits still being written in the
/// background. ShutdownUsageProducers waits for them.
static PRODUCERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PRODUCERS_IDLE: tokio::sync::Notify = tokio::sync::Notify::const_new();

struct Producer;

impl Producer {
    fn begin() -> Producer {
        PRODUCERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Producer
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        if PRODUCERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            PRODUCERS_IDLE.notify_waiters();
        }
    }
}

/// ShutdownUsageProducers (voiceOperations.closeAndWait): returns when no
/// background credit is in flight.
pub async fn usage_producers_wait() {
    loop {
        let idle = PRODUCERS_IDLE.notified();
        tokio::pin!(idle);
        idle.as_mut().enable();
        if PRODUCERS.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            return;
        }
        idle.await;
    }
}

// ---------------------------------------------------------------- LiveKit

fn not_found(e: &TwirpError) -> bool {
    e.not_found_text()
}

/// The server's instance and a RoomService client, logging failures with
/// the given prefix.
async fn client_for(
    v: &Voice,
    server: &str,
    channel: &str,
    identity: &str,
    prefix: &str,
) -> Option<RoomClient> {
    let inst = match super::repo::instance_by_server(&v.pool, server).await {
        Ok(Some(i)) => i,
        res => {
            let err = match res {
                Err(e) => format!("failed to get livekit instance by server: {e}"),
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

/// removeParticipantFromLiveKitInServer.
pub async fn remove_in_server(
    v: &Voice,
    server: &str,
    channel: &str,
    identity: &str,
    returned: Option<&(dyn Fn() -> bool + Sync)>,
) {
    let Some(client) = client_for(v, server, channel, identity, "removeParticipant").await else {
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
    if let Err(e) = client.remove_participant(&room, identity).await {
        let text = e.to_string();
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
    let server = match super::repo::channel(&v.pool, channel).await {
        Ok(Some((server, _, _))) => server,
        res => {
            let err = match res {
                Err(e) => format!("failed to get channel: {e}"),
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
    remove_in_server(v, &server, channel, identity, None).await;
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
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            remove_in_server(v, server, channel, &identity, Some(&returned)),
        )
        .await;
    }
}

/// applyServerMuteToLiveKit.
pub async fn apply_server_mute(v: &Arc<Voice>, channel: &str, user: &str) {
    let server = match super::repo::channel(&v.pool, channel).await {
        Ok(Some((server, _, _))) => server,
        res => {
            let err = match res {
                Err(e) => format!("failed to get channel: {e}"),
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
    let Some(client) = client_for(v, &server, channel, user, "applyServerMute").await else {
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
    .forward();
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
            let text = e.to_string();
            let m = meta(&[
                ("room", room),
                ("channel_id", channel),
                ("error", &text),
                ("muted", muted_text),
            ]);
            if not_found(&e) {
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
            .map_err(|e| e.to_string())?;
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
        let text = e.to_string();
        let m = meta(&[
            ("room", room),
            ("channel_id", channel),
            ("error", &text),
            ("muted", muted_text),
        ]);
        if not_found(&e) {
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
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(10),
                    remove_in_server(&v, &s, &c, &identity, None),
                )
                .await;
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
        let (v, c, u) = (v.clone(), channel.to_string(), user.to_string());
        tokio::spawn(async move { remove_with_screen_share(&v, &c, &u).await });
        return;
    }
    if v.current_server_mute(user, server) {
        let (v, c, u) = (v.clone(), channel.to_string(), user.to_string());
        tokio::spawn(async move { apply_server_mute(&v, &c, &u).await });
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
        loop {
            ticker.tick().await;
            sweep_orphans(&v).await;
        }
    })
}

async fn sweep_orphans(v: &Arc<Voice>) {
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
    // channel -> (timeout, channel name, server name)
    let mut policies: HashMap<String, (Duration, String, String)> = HashMap::new();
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
                    name,
                    server_name,
                ),
            );
        }
        let (timeout, name, server_name) = policies[&channel].clone();
        if timeout.is_zero() {
            continue;
        }
        if now.duration_since(idle_since) >= timeout {
            kick.push((user, channel, name, server_name));
        }
    }
    for (user, channel, name, server_name) in kick {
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
