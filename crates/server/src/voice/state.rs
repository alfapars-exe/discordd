//! The in-memory half of voiceService (voice_state.go, voice_e2ee.go,
//! voice_screenshare.go, voice_admin.go): who is in which voice channel,
//! the per-room E2EE keys, the screen-share viewers and the force-move
//! grants, all under one mutex, with a revision bumped on every change a
//! snapshot can see.
use crate::logx::err_text;

use super::{Voice, fanout, lifecycle};
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::servers::perm;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

pub const CONNECT_VOICE: i64 = 1 << 6;
pub const SPEAK: i64 = 1 << 7;
pub const STREAM: i64 = 1 << 8;
pub const MOVE_MEMBERS: i64 = 1 << 13;
pub const MUTE_MEMBERS: i64 = 1 << 14;
pub const DEAFEN_MEMBERS: i64 = 1 << 15;

/// models.VoiceState.
#[derive(Clone, Debug)]
pub struct VoiceState {
    pub user_id: String,
    pub channel_id: String,
    pub server_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
    pub is_muted: bool,
    pub is_deafened: bool,
    pub is_streaming: bool,
    pub is_server_muted: bool,
    pub is_server_deafened: bool,
    pub last_activity: Instant,
    pub joined_at: SystemTime,
    pub usage_session_id: String,
    pub channel_generation: u64,
    pub livekit_instance_id: String,
    pub livekit_is_cloud: bool,
    pub force_moved: bool,
    /// Stands for the *models.VoiceState pointer identity Go compares.
    pub session: u64,
}

/// voiceJoinSlowDBPhase, voiceMoveSlowDBPhase.
const SLOW_DB_PHASE: Duration = Duration::from_millis(250);

/// JoinChannel's deferred line about a slow database phase.
struct SlowJoin(Duration);

impl Drop for SlowJoin {
    fn drop(&mut self) {
        if self.0 > SLOW_DB_PHASE {
            crate::logx::Rec::info("voice", "voice join database phase slow")
                .dur("db_phase", self.0)
                .log();
        }
    }
}

impl VoiceState {
    /// models.VoiceState's JSON (GET /voice/states).
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("user_id", &self.user_id)
            .str("channel_id", &self.channel_id)
            .str("server_id", &self.server_id)
            .str("username", &self.username)
            .str("display_name", &self.display_name)
            .str("avatar_url", &self.avatar_url)
            .bool("is_muted", self.is_muted)
            .bool("is_deafened", self.is_deafened)
            .bool("is_streaming", self.is_streaming)
            .bool("is_server_muted", self.is_server_muted)
            .bool("is_server_deafened", self.is_server_deafened)
            .finish()
    }
}

#[derive(Default)]
struct PendingJoin {
    user: String,
    departed: HashSet<String>,
    revoked: bool,
    revoked_servers: HashSet<String>,
}

#[derive(Default)]
pub struct State {
    pub states: HashMap<String, VoiceState>,
    passphrases: HashMap<String, String>,
    key_versions: HashMap<String, u32>,
    key_contexts: HashMap<String, String>,
    pub viewers: HashMap<String, HashSet<String>>,
    grants: HashMap<String, (String, Instant)>,
    pub offline_since: HashMap<String, Instant>,
    revision: u64,
    delete_epoch: u64,
    pending: HashMap<u64, PendingJoin>,
    next_id: u64,
    /// sessionsFinalized (voice_service.go:171): set by the final cleanup of
    /// ShutdownVoiceSessions; no room key may be created after it.
    sessions_finalized: bool,
}

/// ws.VoiceStateUpdateBroadcast.
#[allow(clippy::too_many_arguments)]
pub fn update_json(
    user: &str,
    channel: &str,
    username: &str,
    display: &str,
    avatar: &str,
    flags: [bool; 5],
    action: &str,
) -> String {
    Obj::new()
        .str("user_id", user)
        .str("channel_id", channel)
        .str("username", username)
        .str("display_name", display)
        .str("avatar_url", avatar)
        .bool("is_muted", flags[0])
        .bool("is_deafened", flags[1])
        .bool("is_streaming", flags[2])
        .bool("is_server_muted", flags[3])
        .bool("is_server_deafened", flags[4])
        .str("action", action)
        .finish()
}

fn state_json(s: &VoiceState, flags: [bool; 5], action: &str) -> String {
    update_json(
        &s.user_id,
        &s.channel_id,
        &s.username,
        &s.display_name,
        &s.avatar_url,
        flags,
        action,
    )
}

fn all_flags(s: &VoiceState) -> [bool; 5] {
    [
        s.is_muted,
        s.is_deafened,
        s.is_streaming,
        s.is_server_muted,
        s.is_server_deafened,
    ]
}

pub fn json_list(ids: &[String]) -> String {
    format!(
        "[{}]",
        ids.iter()
            .map(|s| json_string(s))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// ws.ScreenShareViewerUpdateData.
fn viewer_json(
    streamer: &str,
    channel: &str,
    count: usize,
    viewer: &str,
    action: &str,
    ids: &[String],
) -> String {
    Obj::new()
        .str("streamer_user_id", streamer)
        .str("channel_id", channel)
        .raw("viewer_count", &count.to_string())
        .str("viewer_user_id", viewer)
        .str("action", action)
        .raw("viewer_user_ids", &json_list(ids))
        .finish()
}

fn room_line(message: &str, room: &str) {
    crate::logx::Rec::info("voice", message)
        .str("room_name", room)
        .log();
}

/// voiceLogger.Info(message, "user_id", user, "channel_id", channel).
pub(super) fn user_line(message: &str, user: &str, channel: &str) {
    crate::logx::Rec::info("voice", message)
        .str("user_id", user)
        .str("channel_id", channel)
        .log();
}

fn random_passphrase() -> String {
    let mut raw = [0u8; 32];
    let _ = getrandom::fill(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// ws.VoicePassphraseRotatedData.
fn rotation_json(channel: &str, passphrase: &str, epoch: u32, context: &str) -> String {
    Obj::new()
        .str("channel_id", channel)
        .str("passphrase", passphrase)
        .raw("key_index", &(epoch % 256).to_string())
        .raw("key_epoch", &epoch.to_string())
        .str("key_context", context)
        .finish()
}

/// A locked view of the state that publishes the way the Go methods
/// ending in "Locked" do.
pub struct Locked<'a> {
    pub st: MutexGuard<'a, State>,
}

impl Locked<'_> {
    pub fn bump(&mut self) -> u64 {
        self.st.revision += 1;
        self.st.revision
    }

    /// broadcastToServerLocked.
    pub fn broadcast(&mut self, server: &str, channel: &str, op: &'static str, data: String) {
        let rev = self.bump();
        fanout::submit(server, channel, op, data, rev);
    }

    fn viewer_ids(&self, streamer: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .st
            .viewers
            .get(streamer)
            .map(|v| v.iter().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// closeOutScreenShareLocked.
    pub fn close_out_screen_share(
        &mut self,
        user: &str,
        channel: &str,
        server: &str,
        was_streaming: bool,
    ) {
        if was_streaming {
            self.st.viewers.remove(user);
            self.broadcast(
                server,
                channel,
                "screen_share_viewer_update",
                viewer_json(user, channel, 0, "", "leave", &[]),
            );
        }
        let streamers: Vec<String> = self
            .st
            .viewers
            .iter()
            .filter(|(_, v)| v.contains(user))
            .map(|(k, _)| k.clone())
            .collect();
        for streamer in streamers {
            let count = {
                let v = self.st.viewers.get_mut(&streamer).expect("present");
                v.remove(user);
                v.len()
            };
            if count == 0 {
                self.st.viewers.remove(&streamer);
            }
            match self.st.states.get(&streamer).cloned() {
                Some(ss) => {
                    let ids = self.viewer_ids(&streamer);
                    self.broadcast(
                        &ss.server_id,
                        &ss.channel_id,
                        "screen_share_viewer_update",
                        viewer_json(&streamer, &ss.channel_id, count, user, "leave", &ids),
                    );
                }
                None => {
                    self.bump();
                }
            }
        }
    }

    fn ensure_context(&mut self, room: &str, initial: &str) {
        if self.st.key_contexts.get(room).is_none_or(String::is_empty) {
            let sum = Sha256::digest(format!("hichat-room-context-v1:{initial}").as_bytes());
            self.st
                .key_contexts
                .insert(room.to_string(), URL_SAFE_NO_PAD.encode(sum));
        }
    }

    /// getOrCreateRoomPassphraseLocked + the key version and context.
    pub fn room_media_key(&mut self, room: &str) -> (String, u32, String) {
        let passphrase = match self.st.passphrases.get(room).cloned() {
            Some(p) => {
                self.ensure_context(room, &p);
                p
            }
            None => {
                let p = random_passphrase();
                self.st.passphrases.insert(room.to_string(), p.clone());
                self.ensure_context(room, &p);
                self.st.key_versions.insert(room.to_string(), 0);
                room_line("created E2EE passphrase for room", room);
                p
            }
        };
        let version = self.st.key_versions.get(room).copied().unwrap_or(0);
        let context = self.st.key_contexts.get(room).cloned().unwrap_or_default();
        (passphrase, version, context)
    }

    /// cleanupRoomPassphraseIfEmpty.
    pub fn cleanup_passphrase_if_empty(&mut self, channel: &str) {
        if self.st.states.values().any(|s| s.channel_id == channel) {
            return;
        }
        let suffix = format!(":{channel}");
        let rooms: Vec<String> = self
            .st
            .passphrases
            .keys()
            .filter(|r| r.ends_with(&suffix))
            .cloned()
            .collect();
        for room in rooms {
            self.st.passphrases.remove(&room);
            self.st.key_versions.remove(&room);
            self.st.key_contexts.remove(&room);
            room_line("cleaned up E2EE passphrase for room", &room);
        }
    }

    /// rotateOrCleanupPassphrase: (room, new passphrase, epoch, context).
    pub fn rotate_or_cleanup(&mut self, channel: &str) -> Vec<(String, String, u32, String)> {
        if !self.st.states.values().any(|s| s.channel_id == channel) {
            self.cleanup_passphrase_if_empty(channel);
            return Vec::new();
        }
        let suffix = format!(":{channel}");
        let rooms: Vec<String> = self
            .st
            .passphrases
            .keys()
            .filter(|r| r.ends_with(&suffix))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for room in rooms {
            let fresh = random_passphrase();
            let old = self.st.passphrases.get(&room).cloned().unwrap_or_default();
            self.ensure_context(&room, &old);
            self.st.passphrases.insert(room.clone(), fresh.clone());
            let v = self.st.key_versions.entry(room.clone()).or_insert(0);
            *v = v.wrapping_add(1);
            let epoch = *v;
            let context = self.st.key_contexts.get(&room).cloned().unwrap_or_default();
            room_line(
                "rotated E2EE passphrase for room (within-session forward secrecy)",
                &room,
            );
            out.push((room, fresh, epoch, context));
        }
        out
    }

    pub fn remaining(&self, channel: &str) -> Vec<String> {
        self.st
            .states
            .iter()
            .filter(|(_, s)| s.channel_id == channel)
            .map(|(k, _)| k.clone())
            .collect()
    }

    fn channel_empty(&self, channel: &str) -> bool {
        !self.st.states.values().any(|s| s.channel_id == channel)
    }
}

/// What a removal leaves to do once the lock is gone.
pub struct Departure {
    pub user: String,
    pub server: String,
    pub channel: String,
    pub usage_session: String,
    pub instance: String,
    pub cloud: bool,
    pub joined_at: SystemTime,
    pub channel_empty: bool,
}

/// One permission read of a moderation event. The deadline is that of the
/// services.BroadcastContext the hub gives the whole callback
/// (server/voice_callback_wiring.go:44-68).
pub(crate) async fn bounded_perms(
    pool: &sqlx::PgPool,
    deadline: tokio::time::Instant,
    user: &str,
    channel: &str,
) -> Result<i64, String> {
    let read = super::repo::channel_perms(pool, user, channel);
    crate::db::by(deadline, "context deadline exceeded".into(), read).await
}

/// currentVoiceBulkPermissions: the current permissions of a channel's
/// sessions for a recheck, read together whatever their number, under one
/// BroadcastContext (voice_state.go:1023).
pub(crate) async fn bulk_perms(
    pool: &sqlx::PgPool,
    users: &[String],
    channel: &str,
) -> Result<HashMap<String, i64>, String> {
    let read = async {
        let mut conn = pool.acquire().await.map_err(|e| err_text(&e))?;
        crate::servers::overrides::resolve_channel_bulk(&mut conn, channel, users).await
    };
    let deadline = crate::db::broadcast_deadline();
    crate::db::by(deadline, "context deadline exceeded".into(), read).await
}

impl Voice {
    /// voiceService.logError for a moderation permission read: AppLogger.Log
    /// directly (category voice, the actor as the user).
    fn perm_resolve_failed(
        &self,
        actor: &str,
        message: &str,
        target: &str,
        channel: &str,
        err: &str,
    ) {
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("target_user".to_string(), target.to_string());
        meta.insert("channel_id".to_string(), channel.to_string());
        meta.insert("error".to_string(), crate::redact::redact_secrets(err));
        self.app_log.log(
            crate::admin::applog::Level::Error,
            "voice",
            Some(actor),
            None,
            message,
            &meta,
            "",
        );
    }

    pub fn lock(&self) -> Locked<'_> {
        Locked {
            st: self.st.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    // ------------------------------------------------------------ reads

    pub fn user_state(&self, user: &str) -> Option<VoiceState> {
        self.lock().st.states.get(user).cloned()
    }

    pub fn all_states(&self) -> Vec<VoiceState> {
        self.lock().st.states.values().cloned().collect()
    }

    pub fn channel_participants(&self, channel: &str) -> Vec<VoiceState> {
        self.lock()
            .st
            .states
            .values()
            .filter(|s| s.channel_id == channel)
            .cloned()
            .collect()
    }

    /// GetVoiceStateSnapshot.
    pub fn snapshot(&self) -> (Vec<VoiceState>, HashMap<String, Vec<String>>, u64) {
        let l = self.lock();
        let states = l.st.states.values().cloned().collect();
        let viewers =
            l.st.viewers
                .iter()
                .map(|(k, v)| (k.clone(), v.iter().cloned().collect()))
                .collect();
        (states, viewers, l.st.revision)
    }

    /// GetScreenShareStats.
    pub fn screen_share_stats(&self) -> (usize, usize) {
        let l = self.lock();
        let streamers = l.st.states.values().filter(|s| s.is_streaming).count();
        let viewers = l.st.viewers.values().map(HashSet::len).sum();
        (streamers, viewers)
    }

    pub fn current_server_mute(&self, user: &str, server: &str) -> bool {
        self.lock()
            .st
            .states
            .get(user)
            .is_some_and(|s| s.server_id == server && s.is_server_muted)
    }

    fn has_grant(&self, user: &str, channel: &str) -> bool {
        self.lock()
            .st
            .grants
            .get(user)
            .is_some_and(|(c, exp)| c == channel && Instant::now() < *exp)
    }

    /// checkConnectPermission.
    pub fn check_connect(&self, user: &str, channel: &str, perms: i64) -> Result<(), GoError> {
        if perm::has(perms, CONNECT_VOICE) {
            return Ok(());
        }
        let placed = self
            .lock()
            .st
            .states
            .get(user)
            .is_some_and(|s| s.channel_id == channel && s.force_moved);
        if placed || self.has_grant(user, channel) {
            return Ok(());
        }
        Err(GoError::new(
            Sentinel::Forbidden,
            "missing voice connect permission",
        ))
    }

    /// The force-move grant consumption of GenerateToken.
    pub fn consume_grant(&self, user: &str, channel: &str) -> bool {
        let mut l = self.lock();
        let consumed = matches!(l.st.grants.remove(user), Some((c, exp)) if c == channel && Instant::now() < exp);
        drop(l);
        if consumed {
            user_line("force-move grant consumed", user, channel);
        }
        consumed
    }

    pub fn room_media_key(&self, room: &str) -> (String, u32, String) {
        self.lock().room_media_key(room)
    }

    /// MusicRoomKey (for the music bot). Once the sessions are finalized
    /// it fails with context.Canceled, as getOrCreateRoomPassphraseLocked
    /// does (voice_e2ee.go:17-20, 45-53), and creates nothing.
    pub fn music_room_key(&self, room: &str) -> Result<(String, u32), String> {
        let mut l = self.lock();
        if l.st.sessions_finalized {
            return Err("context canceled".to_string());
        }
        let (p, v, _) = l.room_media_key(room);
        Ok((p, v))
    }

    fn already_in(&self, user: &str, channel: &str) -> bool {
        self.lock()
            .st
            .states
            .get(user)
            .is_some_and(|s| s.channel_id == channel)
    }

    // ------------------------------------------------------------ join

    /// JoinChannel.
    #[allow(clippy::too_many_arguments)]
    pub async fn join(
        self: &Arc<Self>,
        user: &str,
        username: &str,
        display: &str,
        avatar: &str,
        channel: &str,
        muted: bool,
        deafened: bool,
    ) -> Result<(), GoError> {
        // voice_state.go:166-171: a root operation, refused with
        // context.Canceled once ShutdownUsageProducers closed admission.
        let Some(_operation) = lifecycle::begin() else {
            return Err(GoError::chain(
                Sentinel::Internal,
                crate::export::pgcancel::CANCELED,
            ));
        };
        let (pending_id, delete_epoch) = {
            let mut l = self.lock();
            l.st.next_id += 1;
            let id = l.st.next_id;
            l.st.pending.insert(
                id,
                PendingJoin {
                    user: user.to_string(),
                    ..PendingJoin::default()
                },
            );
            (id, l.st.delete_epoch)
        };
        let result = self
            .join_inner(
                user,
                username,
                display,
                avatar,
                channel,
                muted,
                deafened,
                pending_id,
                delete_epoch,
            )
            .await;
        self.lock().st.pending.remove(&pending_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn join_inner(
        self: &Arc<Self>,
        user: &str,
        username: &str,
        display: &str,
        avatar: &str,
        channel: &str,
        muted: bool,
        deafened: bool,
        pending_id: u64,
        delete_epoch: u64,
    ) -> Result<(), GoError> {
        let db_start = Instant::now();
        // loadVoiceJoin: the token access read, else the plain admission.
        let access = super::repo::token_access(&self.pool, user, channel).await;
        let (admission, instance) = match access {
            Ok(Some((a, i, _))) => (Ok(Some(a)), Some(i)),
            Ok(None) => (
                super::repo::admission(&self.pool, user, channel).await,
                None,
            ),
            Err(e) => (Err(e), None),
        };
        let admission = match admission {
            Ok(Some(a)) => a,
            other => {
                let not_found = matches!(other, Ok(None));
                if !self.already_in(user, channel) || not_found {
                    self.leave(user, false).await;
                }
                return Err(GoError::new(Sentinel::NotFound, "channel not found"));
            }
        };
        let server = admission.server_id.clone();
        let mut check = super::token::validate_admission(&admission);
        if check.is_ok() {
            check = self.check_connect(user, channel, admission.permissions);
        }
        if let Err(e) = check {
            if !self.already_in(user, channel) || e.sentinel == Sentinel::Forbidden {
                self.leave(user, false).await;
            }
            return Err(e);
        }
        let (lk_id, lk_cloud) = instance
            .map(|i| (i.id, i.is_platform_managed))
            .unwrap_or_default();

        // Dropped after the lock, on every way out from here.
        let _slow = SlowJoin(db_start.elapsed());
        let mut l = self.lock();
        let pending = l.st.pending.get(&pending_id);
        if pending.is_some_and(|p| p.departed.contains(&server)) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "membership changed during voice join",
            ));
        }
        if pending.is_some_and(|p| p.revoked || p.revoked_servers.contains(&server)) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "voice access revoked during voice join",
            ));
        }
        if l.st.delete_epoch != delete_epoch {
            return Err(GoError::new(
                Sentinel::NotFound,
                "channel changed during voice join",
            ));
        }
        let mut generation = 1;
        let mut was_server_muted = false;
        let mut was_server_deafened = false;
        let mut old: Option<VoiceState> = None;
        let mut old_channel_empty = false;
        if let Some(existing) = l.st.states.get(user).cloned() {
            generation = existing.channel_generation + 1;
            if existing.server_id == server {
                was_server_muted = existing.is_server_muted;
                was_server_deafened = existing.is_server_deafened;
            }
            if existing.channel_id == channel {
                if let Some(s) = l.st.states.get_mut(user) {
                    s.username = username.to_string();
                    s.display_name = display.to_string();
                    s.avatar_url = avatar.to_string();
                    s.last_activity = Instant::now();
                }
                l.bump();
                user_line("same-channel rejoin (no broadcast)", user, channel);
                return Ok(());
            }
            l.st.grants.remove(user);
            l.st.states.remove(user);
            l.broadcast(
                &existing.server_id,
                &existing.channel_id,
                "voice_state_update",
                update_json(
                    user,
                    &existing.channel_id,
                    username,
                    display,
                    avatar,
                    [
                        false,
                        false,
                        false,
                        existing.is_server_muted,
                        existing.is_server_deafened,
                    ],
                    "leave",
                ),
            );
            l.close_out_screen_share(
                user,
                &existing.channel_id,
                &existing.server_id,
                existing.is_streaming,
            );
            l.cleanup_passphrase_if_empty(&existing.channel_id);
            old_channel_empty = l.channel_empty(&existing.channel_id);
            old = Some(existing);
        }
        l.st.next_id += 1;
        let session = l.st.next_id;
        let now = Instant::now();
        l.st.states.insert(
            user.to_string(),
            VoiceState {
                user_id: user.to_string(),
                channel_id: channel.to_string(),
                server_id: server.clone(),
                username: username.to_string(),
                display_name: display.to_string(),
                avatar_url: avatar.to_string(),
                is_muted: muted,
                is_deafened: deafened,
                is_streaming: false,
                is_server_muted: was_server_muted,
                is_server_deafened: was_server_deafened,
                last_activity: now,
                joined_at: SystemTime::now(),
                usage_session_id: uuid::Uuid::new_v4().to_string(),
                channel_generation: generation,
                livekit_instance_id: lk_id,
                livekit_is_cloud: lk_cloud,
                force_moved: false,
                session,
            },
        );
        l.broadcast(
            &server,
            channel,
            "voice_state_update",
            update_json(
                user,
                channel,
                username,
                display,
                avatar,
                [
                    muted,
                    deafened,
                    false,
                    was_server_muted,
                    was_server_deafened,
                ],
                "join",
            ),
        );
        drop(l);
        super::entrance::on_voice_joined(self.clone(), user, &server, channel);
        if let Some(o) = old {
            let v = self.clone();
            let (os, oc, u) = (o.server_id.clone(), o.channel_id.clone(), user.to_string());
            lifecycle::spawn_child(
                async move { lifecycle::remove_departed(&v, &os, &oc, &u).await },
            );
            if let Some(late) = lifecycle::dispatch_credit(
                self,
                &o.usage_session_id,
                &o.livekit_instance_id,
                o.livekit_is_cloud,
                o.joined_at,
                SystemTime::now(),
            ) {
                // Not reached: this join is an admitted root operation, so
                // its credit is always admitted as a child.
                late.spawn();
            }
            if old_channel_empty {
                super::music_stop_all_for_channel(&o.channel_id);
            }
            user_line("user left voice channel", user, &o.channel_id);
        }
        user_line("user joined voice channel", user, channel);
        Ok(())
    }

    // ------------------------------------------------------------ leave

    /// leaveChannel: `departure` is the user's own voice_leave.
    pub async fn leave(self: &Arc<Self>, user: &str, departure: bool) {
        // voice_state.go:655-660: a root operation; refused (context.Canceled,
        // which every caller drops) once admission is closed.
        let Some(_operation) = lifecycle::begin() else {
            return;
        };
        let d = {
            let mut l = self.lock();
            let Some(s) = l.st.states.get(user).cloned() else {
                return;
            };
            l.st.grants.remove(user);
            l.st.states.remove(user);
            l.broadcast(
                &s.server_id,
                &s.channel_id,
                "voice_state_update",
                update_json(
                    user,
                    &s.channel_id,
                    &s.username,
                    &s.display_name,
                    &s.avatar_url,
                    [false; 5],
                    "leave",
                ),
            );
            l.close_out_screen_share(user, &s.channel_id, &s.server_id, s.is_streaming);
            l.cleanup_passphrase_if_empty(&s.channel_id);
            Departure {
                channel_empty: l.channel_empty(&s.channel_id),
                user: user.to_string(),
                server: s.server_id,
                channel: s.channel_id,
                usage_session: s.usage_session_id,
                instance: s.livekit_instance_id,
                cloud: s.livekit_is_cloud,
                joined_at: s.joined_at,
            }
        };
        let v = self.clone();
        let (server, channel, u) = (d.server.clone(), d.channel.clone(), d.user.clone());
        lifecycle::spawn_child(async move {
            if departure {
                lifecycle::remove_departed(&v, &server, &channel, &u).await;
            } else {
                lifecycle::remove_with_screen_share(&v, &channel, &u).await;
            }
        });
        if let Some(late) = lifecycle::dispatch_credit(
            self,
            &d.usage_session,
            &d.instance,
            d.cloud,
            d.joined_at,
            SystemTime::now(),
        ) {
            late.run().await;
        }
        if d.channel_empty {
            super::music_stop_all_for_channel(&d.channel);
        }
        user_line("user left voice channel", user, &d.channel);
    }

    // ------------------------------------------------------------ update

    /// UpdateState.
    pub async fn update_state(
        self: &Arc<Self>,
        user: &str,
        muted: Option<bool>,
        deafened: Option<bool>,
        streaming: Option<bool>,
    ) -> Result<(), GoError> {
        let starting = {
            let l = self.lock();
            let Some(s) = l.st.states.get(user) else {
                return Ok(());
            };
            (streaming == Some(true) && !s.is_streaming)
                .then(|| (s.channel_id.clone(), s.channel_generation, s.session))
        };
        let checked = match starting {
            Some((channel, generation, session)) => Some((
                super::repo::channel_perms(&self.pool, user, &channel).await,
                channel,
                generation,
                session,
            )),
            None => None,
        };
        let mut l = self.lock();
        if let Some((p, channel, generation, session)) = checked {
            let p = p.map_err(|e| GoError::chain(Sentinel::Internal, e))?;
            let same = l.st.states.get(user).is_some_and(|s| {
                s.session == session
                    && s.channel_id == channel
                    && s.channel_generation == generation
            });
            if !same {
                return Err(GoError::new(Sentinel::BadRequest, "voice session changed"));
            }
            if !perm::has(p, STREAM) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "stream permission required",
                ));
            }
        }
        let Some(s) = l.st.states.get_mut(user) else {
            return Ok(());
        };
        let was_streaming = s.is_streaming;
        if let Some(m) = muted {
            s.is_muted = m;
        }
        if let Some(d) = deafened {
            s.is_deafened = d;
        }
        if let Some(st) = streaming {
            s.is_streaming = st;
        }
        let s = s.clone();
        l.broadcast(
            &s.server_id,
            &s.channel_id,
            "voice_state_update",
            state_json(&s, all_flags(&s), "update"),
        );
        if was_streaming && !s.is_streaming {
            l.st.viewers.remove(user);
            l.broadcast(
                &s.server_id,
                &s.channel_id,
                "screen_share_viewer_update",
                viewer_json(user, &s.channel_id, 0, "", "leave", &[]),
            );
        }
        Ok(())
    }

    /// UpdateActivity.
    pub fn update_activity(&self, user: &str) {
        if let Some(s) = self.lock().st.states.get_mut(user) {
            s.last_activity = Instant::now();
        }
    }

    /// WatchScreenShare.
    pub fn watch_screen_share(&self, viewer: &str, streamer: &str, watching: bool) {
        let mut l = self.lock();
        let Some(ss) = l.st.states.get(streamer).cloned() else {
            return;
        };
        if !ss.is_streaming {
            return;
        }
        if l.st
            .states
            .get(viewer)
            .is_none_or(|v| v.channel_id != ss.channel_id)
        {
            return;
        }
        if watching {
            l.st.viewers
                .entry(streamer.to_string())
                .or_default()
                .insert(viewer.to_string());
        } else if let Some(v) = l.st.viewers.get_mut(streamer) {
            v.remove(viewer);
            if v.is_empty() {
                l.st.viewers.remove(streamer);
            }
        }
        let count = l.st.viewers.get(streamer).map_or(0, HashSet::len);
        let rev = l.bump();
        let ids = l.viewer_ids(streamer);
        drop(l);
        let action = if watching { "join" } else { "leave" };
        fanout::submit(
            &ss.server_id,
            &ss.channel_id,
            "screen_share_viewer_update",
            viewer_json(streamer, &ss.channel_id, count, viewer, action, &ids),
            rev,
        );
    }

    // ------------------------------------------------------------ moderation

    /// disconnectVoiceLocked: consumes the lock. A usage credit refused
    /// admission is returned to the caller, whose own it is (Go runs it in
    /// the caller, voice_usage_operations.go:68-78).
    #[must_use = "a refused credit is the caller's own: await it or spawn it"]
    pub fn disconnect_locked(
        self: &Arc<Self>,
        mut l: Locked<'_>,
        target: &str,
    ) -> Option<lifecycle::LateCredit> {
        let s = l.st.states.remove(target)?;
        l.st.grants.remove(target);
        l.broadcast(
            &s.server_id,
            &s.channel_id,
            "voice_state_update",
            update_json(
                target,
                &s.channel_id,
                &s.username,
                &s.display_name,
                &s.avatar_url,
                [false; 5],
                "leave",
            ),
        );
        l.close_out_screen_share(target, &s.channel_id, &s.server_id, s.is_streaming);
        let rotated = l.rotate_or_cleanup(&s.channel_id);
        let remaining = l.remaining(&s.channel_id);
        drop(l);
        crate::hub::publish::to_user(
            target,
            crate::hub::Frame {
                op: "voice_force_disconnect",
                ..crate::hub::Frame::default()
            },
        );
        for (_, pass, epoch, context) in &rotated {
            crate::hub::publish::to_users(
                &remaining,
                crate::hub::Frame {
                    op: "voice_passphrase_rotated",
                    data: &rotation_json(&s.channel_id, pass, *epoch, context),
                    ..crate::hub::Frame::default()
                },
            );
        }
        let v = self.clone();
        let (channel, user) = (s.channel_id.clone(), target.to_string());
        lifecycle::spawn_child(async move {
            lifecycle::remove_with_screen_share(&v, &channel, &user).await
        });
        let late = lifecycle::dispatch_credit(
            self,
            &s.usage_session_id,
            &s.livekit_instance_id,
            s.livekit_is_cloud,
            s.joined_at,
            SystemTime::now(),
        );
        if remaining.is_empty() {
            super::music_stop_all_for_channel(&s.channel_id);
        }
        late
    }

    /// The lock, with `target` in the voice session `actor` was found to have
    /// the permissions for. Go resolves them holding s.mu (voice_admin.go:51,
    /// 831), so a target that switches channels meanwhile switches before or
    /// after; here such a target is looked up and checked again.
    pub(super) async fn lock_permitted(
        &self,
        actor: &str,
        target: &str,
        failure: &str,
        allowed: impl Fn(i64) -> Result<(), &'static str>,
    ) -> Result<Locked<'_>, GoError> {
        let deadline = crate::db::broadcast_deadline();
        loop {
            let Some(seen) = self.user_state(target) else {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "target user is not in a voice channel",
                ));
            };
            let channel = &seen.channel_id;
            let perms = bounded_perms(&self.pool, deadline, actor, channel)
                .await
                .map_err(|e| {
                    self.perm_resolve_failed(actor, failure, target, channel, &e);
                    GoError::chain(
                        Sentinel::Internal,
                        format!("failed to resolve permissions: {e}", e = err_text(&e)),
                    )
                })?;
            allowed(perms).map_err(|e| GoError::new(Sentinel::Forbidden, e))?;
            let l = self.lock();
            if l.st.states.get(target).is_some_and(|s| {
                (s.session, s.channel_generation, &s.channel_id)
                    == (seen.session, seen.channel_generation, channel)
            }) {
                return Ok(l);
            }
        }
    }

    /// AdminUpdateState.
    pub async fn admin_update_state(
        self: &Arc<Self>,
        admin: &str,
        target: &str,
        server_muted: Option<bool>,
        server_deafened: Option<bool>,
    ) -> Result<(), GoError> {
        // voice_admin.go:44-48: a root operation.
        let Some(_operation) = lifecycle::begin() else {
            return Err(GoError::chain(
                Sentinel::Internal,
                crate::export::pgcancel::CANCELED,
            ));
        };
        let allowed = |perms| {
            if server_muted.is_some() && !perm::has(perms, MUTE_MEMBERS) {
                return Err("mute members permission required");
            }
            if server_deafened.is_some() && !perm::has(perms, DEAFEN_MEMBERS) {
                return Err("deafen members permission required");
            }
            Ok(())
        };
        let (s, mute_changed, deafen_changed, rev) = {
            let what = "AdminUpdateState: permission resolve failed";
            let mut l = self.lock_permitted(admin, target, what, allowed).await?;
            let s = l.st.states.get_mut(target).expect("checked");
            let (prev_muted, prev_deafened) = (s.is_server_muted, s.is_server_deafened);
            if let Some(m) = server_muted {
                s.is_server_muted = m;
            }
            if let Some(d) = server_deafened {
                s.is_server_deafened = d;
            }
            let s = s.clone();
            let mute_changed = server_muted.is_some_and(|m| m != prev_muted);
            let deafen_changed = server_deafened.is_some_and(|d| d != prev_deafened);
            let rev = l.bump();
            (s, mute_changed, deafen_changed, rev)
        };
        if mute_changed && !s.is_server_muted {
            lifecycle::apply_server_mute(self, &s.channel_id, target).await;
        }
        fanout::submit(
            &s.server_id,
            &s.channel_id,
            "voice_state_update",
            state_json(&s, all_flags(&s), "update"),
            rev,
        );
        let entry = |event: &'static str| crate::audit::Entry {
            server_id: s.server_id.clone(),
            actor_user_id: Some(admin.to_string()),
            target_user_id: Some(target.to_string()),
            event_type: event,
            metadata: String::new(),
            actor_snapshot: None,
            target_snapshot: None,
        };
        if mute_changed {
            self.audit.emit(
                "voice",
                entry(if s.is_server_muted {
                    "server_mute"
                } else {
                    "server_unmute"
                }),
            );
            if s.is_server_muted {
                let (v, c, t) = (self.clone(), s.channel_id.clone(), target.to_string());
                lifecycle::spawn_child(
                    async move { lifecycle::apply_server_mute(&v, &c, &t).await },
                );
            }
        }
        if deafen_changed {
            self.audit.emit(
                "voice",
                entry(if s.is_server_deafened {
                    "server_deafen"
                } else {
                    "server_undeafen"
                }),
            );
        }
        crate::logx::Rec::info("voice", "admin updated server voice state")
            .str("admin_id", admin)
            .str("target_id", target)
            .raw("muted", s.is_server_muted)
            .raw("deafened", s.is_server_deafened)
            .log();
        Ok(())
    }

    /// AdminDisconnectUser.
    pub async fn admin_disconnect(
        self: &Arc<Self>,
        actor: &str,
        target: &str,
    ) -> Result<(), GoError> {
        // voice_admin.go:822-826: a root operation.
        let Some(_operation) = lifecycle::begin() else {
            return Err(GoError::chain(
                Sentinel::Internal,
                crate::export::pgcancel::CANCELED,
            ));
        };
        let allowed = |perms| match perm::has(perms, MOVE_MEMBERS) {
            true => Ok(()),
            false => Err("move members permission required"),
        };
        // The lock ends inside the block: a guard must not live across an
        // await.
        let (late, channel, server) = {
            let what = "AdminDisconnectUser: permission resolve failed";
            let l = self.lock_permitted(actor, target, what, allowed).await?;
            let cur = l.st.states.get(target).expect("checked");
            let (channel, server) = (cur.channel_id.clone(), cur.server_id.clone());
            (self.disconnect_locked(l, target), channel, server)
        };
        if let Some(late) = late {
            late.run().await;
        }
        self.audit.emit(
            "voice",
            crate::audit::Entry {
                server_id: server,
                actor_user_id: Some(actor.to_string()),
                target_user_id: Some(target.to_string()),
                event_type: "voice_kick",
                metadata: format!("{{\"channel_id\":{}}}", go_quote(&channel)),
                actor_snapshot: None,
                target_snapshot: None,
            },
        );
        crate::logx::Rec::info("voice", "admin disconnected user from voice channel")
            .str("admin_id", actor)
            .str("target_id", target)
            .str("channel_id", &channel)
            .log();
        Ok(())
    }

    /// MoveUser.
    pub async fn move_user(
        self: &Arc<Self>,
        mover: &str,
        target: &str,
        target_channel: &str,
    ) -> Result<(), GoError> {
        // voice_admin.go:202-206: a root operation.
        let Some(_operation) = lifecycle::begin() else {
            return Err(GoError::chain(
                Sentinel::Internal,
                crate::export::pgcancel::CANCELED,
            ));
        };
        let deadline = crate::db::broadcast_deadline();
        let self_move = mover == target;
        // startMoveReads.
        let source_channel = if self_move {
            None
        } else {
            self.user_state(target).map(|s| s.channel_id)
        };
        let read_at = Instant::now();
        let db_start = read_at;
        let read = super::repo::token_access(&self.pool, target, target_channel);
        let access = crate::db::by(deadline, sqlx::Error::PoolTimedOut, read)
            .await
            .map_err(|e| {
                GoError::chain(
                    Sentinel::Internal,
                    format!("load voice move access: {e}", e = err_text(&e)),
                )
            })?;
        let (admission, instance, used) = match access {
            Some((a, i, u)) => (Some(a), Some(i), u),
            None => (
                crate::db::by(
                    deadline,
                    sqlx::Error::PoolTimedOut,
                    super::repo::admission(&self.pool, target, target_channel),
                )
                .await
                .map_err(|e| {
                    GoError::chain(
                        Sentinel::Internal,
                        format!("load voice move access: {e}", e = err_text(&e)),
                    )
                })?,
                None,
                0,
            ),
        };
        let mut snapshot_at = Instant::now();
        let _ = read_at;
        let Some(admission) = admission else {
            return Err(GoError::new(Sentinel::NotFound, "target channel not found"));
        };
        if admission.kind != "voice" {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "target is not a voice channel",
            ));
        }
        let (source, generation, session) = {
            let l = self.lock();
            let Some(s) = l.st.states.get(target) else {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "target user is not in a voice channel",
                ));
            };
            if s.channel_id == target_channel {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "user is already in that channel",
                ));
            }
            if admission.server_id != s.server_id {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "cannot move a user to a voice channel on a different server",
                ));
            }
            (s.channel_id.clone(), s.channel_generation, s.session)
        };
        let mut needs_grant = false;
        if self_move {
            if !perm::has(admission.permissions, CONNECT_VOICE) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "connect voice permission required in target channel",
                ));
            }
        } else {
            let resolve = |channel: String| {
                let pool = self.pool.clone();
                let mover = mover.to_string();
                async move { bounded_perms(&pool, deadline, &mover, &channel).await }
            };
            let _ = source_channel;
            let source_perms = resolve(source.clone()).await.map_err(|e| {
                GoError::chain(
                    Sentinel::Internal,
                    format!(
                        "failed to resolve source channel permissions: {e}",
                        e = err_text(&e)
                    ),
                )
            })?;
            if !perm::has(source_perms, MOVE_MEMBERS) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "move members permission required in source channel",
                ));
            }
            let target_perms = resolve(target_channel.to_string()).await.map_err(|e| {
                GoError::chain(
                    Sentinel::Internal,
                    format!(
                        "failed to resolve target channel permissions: {e}",
                        e = err_text(&e)
                    ),
                )
            })?;
            if !perm::has(target_perms, MOVE_MEMBERS) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "move members permission required in target channel",
                ));
            }
            if !perm::has(target_perms, CONNECT_VOICE) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "connect voice permission required in target channel",
                ));
            }
            needs_grant = !perm::has(admission.permissions, CONNECT_VOICE);
        }
        let db_phase = db_start.elapsed();
        let (state, new_generation, target_server, source_server, rotated, remaining) = {
            let mut l = self.lock();
            let same = l.st.states.get(target).is_some_and(|s| {
                s.session == session && s.channel_id == source && s.channel_generation == generation
            });
            if !same {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "voice session changed during move",
                ));
            }
            let target_server = admission.server_id.clone();
            let (state, was_streaming, new_generation) = {
                let s = l.st.states.get_mut(target).expect("checked");
                let was = s.is_streaming;
                s.is_streaming = false;
                s.channel_generation += 1;
                s.channel_id = target_channel.to_string();
                s.force_moved = needs_grant;
                s.server_id = target_server.clone();
                (s.clone(), was, s.channel_generation)
            };
            let source_server = {
                // The pre-move server: the move never crosses servers.
                target_server.clone()
            };
            let rotated = l.rotate_or_cleanup(&source);
            let remaining = l.remaining(&source);
            l.broadcast(
                &source_server,
                &source,
                "voice_state_update",
                update_json(
                    target,
                    &source,
                    &state.username,
                    &state.display_name,
                    &state.avatar_url,
                    [
                        false,
                        false,
                        false,
                        state.is_server_muted,
                        state.is_server_deafened,
                    ],
                    "leave",
                ),
            );
            l.broadcast(
                &target_server,
                target_channel,
                "voice_state_update",
                state_json(&state, all_flags(&state), "join"),
            );
            l.close_out_screen_share(target, &source, &source_server, was_streaming);
            l.st.grants.remove(target);
            if needs_grant {
                l.st.grants.insert(
                    target.to_string(),
                    (
                        target_channel.to_string(),
                        Instant::now() + Duration::from_secs(30),
                    ),
                );
            }
            (
                state,
                new_generation,
                target_server,
                source_server,
                rotated,
                remaining,
            )
        };
        for (_, pass, epoch, context) in &rotated {
            crate::hub::publish::to_users(
                &remaining,
                crate::hub::Frame {
                    op: "voice_passphrase_rotated",
                    data: &rotation_json(&source, pass, *epoch, context),
                    ..crate::hub::Frame::default()
                },
            );
        }
        // moveCredentials.
        let not_embedded = |err: &str| {
            crate::logx::Rec::warn("voice", "voice move credentials not embedded")
                .str("channel_id", target_channel)
                .err("err", err)
                .log();
        };
        let mint_start = Instant::now();
        let mut credentials = "snapshot";
        let mut voice_json = None;
        if let Some(mut inst) = instance {
            let mut adm = admission.clone();
            let mut used = used;
            let mut ok = true;
            if snapshot_at.elapsed() > Duration::from_millis(150) {
                match tokio::time::timeout_at(
                    deadline.min(tokio::time::Instant::now() + Duration::from_millis(750)),
                    super::repo::token_access(&self.pool, target, target_channel),
                )
                .await
                {
                    Ok(Ok(Some((a, i, u))))
                        if a.channel_id == adm.channel_id && a.server_id == adm.server_id =>
                    {
                        adm = a;
                        inst = i;
                        used = u;
                        snapshot_at = Instant::now();
                        credentials = "refreshed";
                    }
                    Ok(Err(e)) => {
                        not_embedded(&err_text(&e));
                        ok = false;
                    }
                    Err(_) => {
                        not_embedded("context deadline exceeded");
                        ok = false;
                    }
                    Ok(Ok(_)) => ok = false,
                }
            }
            if ok
                && !adm.server_id.is_empty()
                && super::token::validate_admission(&adm).is_ok()
                && (perm::has(adm.permissions, CONNECT_VOICE) || needs_grant)
                && !(inst.is_platform_managed
                    && inst.auto_switch_enabled
                    && super::token::near_quota(&inst, used))
                && let Ok((key, secret)) = super::token::credentials(self, target, &inst)
                    .inspect_err(|e| not_embedded(&e.message()))
            {
                let resp = super::token::issue(
                    self,
                    super::token::Issue {
                        user: target,
                        username: &state.username,
                        display: &state.display_name,
                        server: &adm.server_id,
                        channel: &adm.channel_id,
                        url: &inst.url,
                        key: &key,
                        secret: &secret,
                        permissions: adm.permissions,
                    },
                )
                .inspect_err(|e| not_embedded(&e.message()));
                let placed = self.lock().st.states.get(target).is_some_and(|s| {
                    s.session == session && s.channel_generation == new_generation
                });
                if let Ok(r) = resp
                    && placed
                    && snapshot_at.elapsed() <= Duration::from_millis(150)
                {
                    voice_json = Some(r);
                }
            }
        }
        let mint_time = mint_start.elapsed();
        let superseded = self
            .lock()
            .st
            .states
            .get(target)
            .is_some_and(|s| s.session == session && s.channel_generation != new_generation);
        if !superseded {
            let mut o = Obj::new()
                .str("channel_id", target_channel)
                .str("server_id", &target_server);
            if let Some(v) = &voice_json {
                o = o.raw("voice", v);
            }
            crate::hub::publish::to_user(
                target,
                crate::hub::Frame {
                    op: "voice_force_move",
                    data: &o.finish(),
                    ..crate::hub::Frame::default()
                },
            );
        }
        if db_phase > SLOW_DB_PHASE {
            let embedded = voice_json.is_some();
            crate::logx::Rec::info("voice", "voice move database phase slow")
                .dur("db_phase", db_phase)
                .raw("credentials_embedded", embedded)
                .str("credentials", if embedded { credentials } else { "none" })
                .dur("credentials_mint", mint_time)
                .log();
        }
        if remaining.is_empty() {
            super::music_stop_all_for_channel(&source);
        }
        let (v, ss, sc, t) = (
            self.clone(),
            source_server.clone(),
            source.clone(),
            target.to_string(),
        );
        lifecycle::spawn_child(async move { lifecycle::remove_departed(&v, &ss, &sc, &t).await });
        if !self_move {
            self.audit.emit(
                "voice",
                crate::audit::Entry {
                    server_id: target_server,
                    actor_user_id: Some(mover.to_string()),
                    target_user_id: Some(target.to_string()),
                    event_type: "voice_move",
                    metadata: format!(
                        "{{\"from_channel_id\":{},\"to_channel_id\":{}}}",
                        go_quote(&source),
                        go_quote(target_channel)
                    ),
                    actor_snapshot: None,
                    target_snapshot: None,
                },
            );
        }
        crate::logx::Rec::info("voice", "user moved another user between voice channels")
            .str("mover_id", mover)
            .str("target_id", target)
            .str("from_channel", &source)
            .str("to_channel", target_channel)
            .log();
        Ok(())
    }

    // ------------------------------------------------------------ revocation

    /// DisconnectServerMember.
    pub fn disconnect_server_member(self: &Arc<Self>, server: &str, user: &str) {
        // voice_state.go:894-898: tracked when admitted; a late revocation
        // goes on unadmitted.
        let _operation = lifecycle::begin();
        let mut l = self.lock();
        for p in l.st.pending.values_mut() {
            if p.user == user {
                p.departed.insert(server.to_string());
            }
        }
        if l.st.states.get(user).is_none_or(|s| s.server_id != server) {
            return;
        }
        if let Some(late) = self.disconnect_locked(l, user) {
            late.spawn();
        }
    }

    /// DisconnectUser.
    pub async fn disconnect_user(self: &Arc<Self>, user: &str) {
        {
            let mut l = self.lock();
            for p in l.st.pending.values_mut() {
                if p.user == user {
                    p.revoked = true;
                }
            }
        }
        self.leave(user, false).await;
    }

    /// DisconnectSanctionedMember's pending-join revocation.
    pub fn mark_sanctioned(&self, server: &str, user: &str) {
        let mut l = self.lock();
        for p in l.st.pending.values_mut() {
            if p.user == user {
                p.revoked_servers.insert(server.to_string());
            }
        }
    }

    /// DisconnectSanctionedMember.
    pub async fn disconnect_sanctioned(self: &Arc<Self>, server: &str, user: &str) {
        self.mark_sanctioned(server, user);
        self.leave(user, false).await;
    }

    /// recheckVoiceAccess: sessions that lost ConnectVoice are dropped.
    pub async fn recheck_access(self: &Arc<Self>, user: &str, channel: &str) {
        // voice_state.go:999-1003: tracked when admitted; a late revocation
        // goes on unadmitted.
        let _operation = lifecycle::begin();
        let mut by_channel: HashMap<String, Vec<(String, u64, u64)>> = HashMap::new();
        {
            let l = self.lock();
            for (id, s) in &l.st.states {
                if (user.is_empty() || user == id)
                    && (channel.is_empty() || channel == s.channel_id)
                    && !s.force_moved
                {
                    by_channel.entry(s.channel_id.clone()).or_default().push((
                        id.clone(),
                        s.session,
                        s.channel_generation,
                    ));
                }
            }
        }
        for (ch, sessions) in by_channel {
            let users: Vec<String> = sessions.iter().map(|(id, _, _)| id.clone()).collect();
            let perms = match bulk_perms(&self.pool, &users, &ch).await {
                Ok(p) => p,
                Err(e) => {
                    crate::logx::Rec::error("voice", "voice permission recheck failed")
                        .str("channel_id", &ch)
                        .err("err", &e)
                        .log();
                    continue;
                }
            };
            for (id, session, generation) in sessions {
                if perms.get(&id).is_some_and(|p| perm::has(*p, CONNECT_VOICE)) {
                    continue;
                }
                let late = {
                    let l = self.lock();
                    let current = l.st.states.get(&id).is_some_and(|s| {
                        s.session == session
                            && s.channel_generation == generation
                            && s.channel_id == ch
                            && !s.force_moved
                    });
                    if !current {
                        continue;
                    }
                    self.disconnect_locked(l, &id)
                };
                if let Some(late) = late {
                    late.run().await;
                }
            }
        }
    }

    /// DeleteVoiceChannel.
    pub fn delete_voice_channel(self: &Arc<Self>, server: &str, channel: &str) {
        // voice_channel_delete.go:35-38, 61-66: tracked when admitted, and
        // the credits and cleanup run as its child, which closeAndWait
        // waits for. Once refused (a late deletion) the caller owns them;
        // the caller is synchronous here, so they run in a task that is
        // not counted.
        let operation = lifecycle::begin();
        if server.is_empty() || channel.is_empty() {
            return;
        }
        let ended = SystemTime::now();
        let removed = self.detach_channel(server, channel);
        let count = removed.len();
        let v = self.clone();
        let gone = channel.to_string();
        lifecycle::spawn_child(async move {
            for s in &removed {
                v.credit_detached(s, ended).await;
            }
            v.finish_detached(&gone, &removed).await;
        });
        // Go returns before this line when admission was closed.
        if operation.is_some() {
            crate::logx::Rec::info("voice", "removed voice state for deleted channel")
                .str("server_id", server)
                .str("channel_id", channel)
                .raw("participant_count", count)
                .log();
        }
    }

    /// detachVoiceChannel: fences joins and takes the channel's sessions.
    fn detach_channel(&self, server: &str, channel: &str) -> Vec<VoiceState> {
        let mut removed = Vec::new();
        let mut l = self.lock();
        l.st.delete_epoch += 1;
        let ids: Vec<String> =
            l.st.states
                .iter()
                .filter(|(_, s)| s.channel_id == channel && s.server_id == server)
                .map(|(k, _)| k.clone())
                .collect();
        let mut changed = false;
        for id in &ids {
            let s = l.st.states.remove(id).expect("listed");
            l.st.offline_since.remove(id);
            l.close_out_screen_share(id, channel, server, s.is_streaming);
            changed = true;
            removed.push(s);
        }
        l.st.grants.retain(|_, (c, _)| c != channel);
        let gone: HashSet<&String> = ids.iter().collect();
        let mut pruned = false;
        let streamers: Vec<String> = l.st.viewers.keys().cloned().collect();
        for streamer in streamers {
            if gone.contains(&streamer) {
                l.st.viewers.remove(&streamer);
                pruned = true;
                continue;
            }
            let v = l.st.viewers.get_mut(&streamer).expect("listed");
            let before = v.len();
            v.retain(|u| !gone.contains(u));
            if v.len() != before {
                pruned = true;
                if v.is_empty() {
                    l.st.viewers.remove(&streamer);
                }
            }
        }
        if changed || pruned {
            l.bump();
        }
        l.cleanup_passphrase_if_empty(channel);
        removed
    }

    async fn credit_detached(self: &Arc<Self>, s: &VoiceState, ended: SystemTime) {
        lifecycle::credit(
            self,
            &s.usage_session_id,
            &s.livekit_instance_id,
            s.livekit_is_cloud,
            s.joined_at,
            ended,
        )
        .await;
    }

    /// The media half: stop the music bot, evict both identities.
    async fn finish_detached(self: &Arc<Self>, channel: &str, removed: &[VoiceState]) {
        super::music_stop_all_for_channel(channel);
        for s in removed {
            for identity in [s.user_id.clone(), format!("{}_ss", s.user_id)] {
                // removeDeletedChannelParticipant: ten seconds each.
                let deadline = lifecycle::removal_deadline();
                lifecycle::remove_in_server(
                    self,
                    deadline,
                    &s.server_id,
                    &s.channel_id,
                    &identity,
                    None,
                )
                .await;
            }
        }
    }

    /// ShutdownVoiceSessions: every remaining session is credited, then
    /// evicted, and the room metadata is forgotten.
    pub async fn shutdown(self: &Arc<Self>) {
        let channels: std::collections::BTreeSet<(String, String)> = self
            .lock()
            .st
            .states
            .values()
            .map(|s| (s.server_id.clone(), s.channel_id.clone()))
            .collect();
        let ended = SystemTime::now();
        let mut detached = Vec::new();
        for (server, channel) in channels {
            let removed = self.detach_channel(&server, &channel);
            for s in &removed {
                self.credit_detached(s, ended).await;
            }
            detached.push((channel, removed));
        }
        for (channel, removed) in &detached {
            self.finish_detached(channel, removed).await;
        }
        // clearFinalVoiceMetadata (voice_shutdown.go:78-90).
        let mut l = self.lock();
        l.st.sessions_finalized = true;
        if !l.st.viewers.is_empty() {
            l.bump();
        }
        l.st.passphrases.clear();
        l.st.key_contexts.clear();
        l.st.key_versions.clear();
        l.st.viewers.clear();
        l.st.grants.clear();
        l.st.offline_since.clear();
    }

    /// The orphan sweep's locked half: the sessions offline past the grace.
    pub fn sweep_orphans_locked(&self, online: &HashSet<String>) -> Vec<(Departure, Duration)> {
        let now = Instant::now();
        let mut l = self.lock();
        let ids: Vec<String> = l.st.states.keys().cloned().collect();
        for id in ids {
            if online.contains(&id) {
                l.st.offline_since.remove(&id);
            } else {
                l.st.offline_since.entry(id).or_insert(now);
            }
        }
        let mut out = Vec::new();
        let tracked: Vec<(String, Instant)> =
            l.st.offline_since
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();
        for (id, since) in tracked {
            if now.duration_since(since) < lifecycle::ORPHAN_GRACE {
                continue;
            }
            let Some(s) = l.st.states.remove(&id) else {
                l.st.offline_since.remove(&id);
                continue;
            };
            l.st.grants.remove(&id);
            l.st.offline_since.remove(&id);
            l.broadcast(
                &s.server_id,
                &s.channel_id,
                "voice_state_update",
                update_json(
                    &id,
                    &s.channel_id,
                    &s.username,
                    &s.display_name,
                    &s.avatar_url,
                    [false; 5],
                    "leave",
                ),
            );
            l.close_out_screen_share(&id, &s.channel_id, &s.server_id, s.is_streaming);
            l.cleanup_passphrase_if_empty(&s.channel_id);
            let offline = now.duration_since(since);
            crate::logx::Rec::info("voice", "orphan cleanup: removed stale voice state")
                .str("user_id", &id)
                .str("channel_id", &s.channel_id)
                .dur(
                    "offline_for",
                    Duration::from_secs((offline.as_millis() as u64 + 500) / 1000),
                )
                .log();
            out.push((
                Departure {
                    channel_empty: l.channel_empty(&s.channel_id),
                    user: id,
                    server: s.server_id,
                    channel: s.channel_id,
                    usage_session: s.usage_session_id,
                    instance: s.livekit_instance_id,
                    cloud: s.livekit_is_cloud,
                    joined_at: s.joined_at,
                },
                offline,
            ));
        }
        let stale: Vec<String> =
            l.st.offline_since
                .keys()
                .filter(|k| !l.st.states.contains_key(*k))
                .cloned()
                .collect();
        for k in stale {
            l.st.offline_since.remove(&k);
        }
        out
    }
}

/// fmt.Sprintf("%q", s): strconv.Quote.
pub fn go_quote(s: &str) -> String {
    crate::social::go_quote(s)
}
