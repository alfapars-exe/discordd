//! server/ws: the WebSocket hub (hub*.go), its connections (client*.go,
//! handler.go, bot_gateway.go) and the hub callbacks main.go wires
//! (init_callbacks.go, presence_debounce.go).
//!
//! `Hub` stays a zero-sized handle, because domain code builds it as a bare
//! value (`hub: Hub`); every handle reaches the one process-wide hub state
//! below. The database-backed paths (presence writes, viewer resolution,
//! member_join) use the pool `init` installs; before that, and outside a
//! Tokio runtime (unit tests of other domains), they do nothing.
//!
//! Ordering. Go reserves a per-user callback ticket under Hub.mu and runs the
//! callbacks of one user in that order on a bounded pool. `Serial` keeps that
//! per-key order (unbounded). Broadcasts that need a database lookup before
//! they know their audience (broadcastVisibleChannel, member_join,
//! member_update) are queued per server, and a plain server broadcast made
//! while such a lookup is queued waits behind it, so a client sees the events
//! of one server in the order the domain code made them.

mod conn;
mod inbound;
mod presence;
pub mod waker;

pub(crate) use conn::handshake_refusal;
pub use conn::{handle_bot_connection, handle_connection};

use crate::goresp::Obj;
use sqlx::PgPool;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use tokio::sync::{Notify, mpsc};

/// client.go sendBufferSize.
const SEND_BUFFER: usize = 256;

pub struct Hub;

// ---------------------------------------------------------------- state

struct Inner {
    state: Mutex<State>,
    seq: AtomicI64,
    connection_seq: AtomicU64,
    durable_channel_sends: AtomicBool,
    game_activity_epoch: String,
    /// voiceService.voiceEpoch: one UUID per process.
    voice_epoch: String,
    serial: Serial,
    debouncer: presence::Debouncer,
}

#[derive(Default)]
struct State {
    /// userID -> connection id -> connection (multi-tab).
    clients: HashMap<String, HashMap<u64, Slot>>,
    /// serverID -> the connections of that server's members.
    servers: HashMap<String, HashMap<u64, Arc<Client>>>,
    /// Connected users whose presence is hidden (pref_status offline).
    invisible: HashSet<String>,
    /// cachedUserInfo for typing broadcasts, kept while the user is online.
    infos: HashMap<String, UserInfo>,
    shutting_down: bool,
}

/// What the hub keeps per connection under its lock.
struct Slot {
    client: Arc<Client>,
    server_ids: Vec<String>,
    pref_status: String,
    status: String,
}

#[derive(Clone, Default)]
pub(crate) struct UserInfo {
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
}

impl Inner {
    fn new() -> Inner {
        Inner {
            state: Mutex::new(State::default()),
            seq: AtomicI64::new(0),
            connection_seq: AtomicU64::new(0),
            durable_channel_sends: AtomicBool::new(false),
            game_activity_epoch: uuid::Uuid::new_v4().to_string(),
            voice_epoch: uuid::Uuid::new_v4().to_string(),
            serial: Serial::default(),
            debouncer: presence::Debouncer::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static HUB: LazyLock<Inner> = LazyLock::new(Inner::new);

static POOL: OnceLock<PgPool> = OnceLock::new();

/// main.go: the hub's database and SetDurableChannelSends(true) (the outbox
/// is always on with PostgreSQL).
pub fn init(pool: PgPool) {
    let _ = POOL.set(pool);
    HUB.durable_channel_sends.store(true, Ordering::Relaxed);
}

fn pool() -> Option<PgPool> {
    POOL.get().cloned()
}

fn lock() -> MutexGuard<'static, State> {
    HUB.lock()
}

// ---------------------------------------------------------------- connections

/// How the hub asks a connection to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kick {
    /// removeClient / Shutdown / a full send buffer: the socket is closed.
    Drop,
    /// DisconnectUser / DisconnectSession: close frame 4001 first.
    Close(u16, &'static str),
}

/// One WebSocket connection (ws.Client).
pub(crate) struct Client {
    pub id: u64,
    pub user_id: String,
    pub session_id: String,
    pub is_bot: bool,
    tx: mpsc::Sender<Arc<str>>,
    kick: Mutex<Option<Kick>>,
    kicked: Notify,
    unregister_queued: AtomicBool,
    removed: AtomicBool,
    /// Client.activitySeq: the sequence of this connection's game updates.
    activity_seq: AtomicU64,
}

impl Client {
    pub(crate) fn new(
        user_id: String,
        session_id: String,
        is_bot: bool,
    ) -> (Arc<Client>, mpsc::Receiver<Arc<str>>) {
        let (tx, rx) = mpsc::channel(SEND_BUFFER);
        let client = Arc::new(Client {
            id: HUB.connection_seq.fetch_add(1, Ordering::Relaxed) + 1,
            user_id,
            session_id,
            is_bot,
            tx,
            kick: Mutex::new(None),
            kicked: Notify::new(),
            unregister_queued: AtomicBool::new(false),
            removed: AtomicBool::new(false),
            activity_seq: AtomicU64::new(0),
        });
        (client, rx)
    }

    /// Asks the connection task to end; the first request wins.
    ///
    /// `notify_one` wakes a single waiter, and the connection task is the
    /// only one: it waits either in `kicked` (between frames) or in
    /// `dropped` (inside a write or a session check), never in both.
    pub(crate) fn kick(&self, how: Kick) {
        let mut k = self.kick.lock().unwrap_or_else(|e| e.into_inner());
        if k.is_none() {
            *k = Some(how);
        }
        drop(k);
        self.kicked.notify_one();
    }

    /// Resolves once `kick` was called, with how.
    pub(crate) async fn kicked(&self) -> Kick {
        loop {
            if let Some(k) = *self.kick.lock().unwrap_or_else(|e| e.into_inner()) {
                return k;
            }
            self.kicked.notified().await;
        }
    }

    /// Resolves once the hub retired the connection (`Kick::Drop`:
    /// removeClient closes the socket, which fails a write blocked on a slow
    /// peer). A `Kick::Close` does not resolve it: the close frame waits for
    /// the write in progress, as WriteControl waits for gorilla's writer,
    /// and `kicked` reports it once that write is done.
    pub(crate) async fn dropped(&self) {
        loop {
            if *self.kick.lock().unwrap_or_else(|e| e.into_inner()) == Some(Kick::Drop) {
                return;
            }
            self.kicked.notified().await;
        }
    }

    /// client.sendEvent: no seq; a full buffer drops the connection.
    pub(crate) fn send_event(self: &Arc<Self>, frame: String) {
        if self.removed.load(Ordering::Relaxed) {
            return;
        }
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send(frame.into()) {
            crate::logx::warn(
                "ws.dispatch",
                "send buffer full, dropping connection",
                &[("user_id", &self.user_id)],
            );
            queue_unregister(self);
        }
    }
}

/// Hub.queueUnregister: at most once per connection.
fn queue_unregister(c: &Arc<Client>) {
    if !c.unregister_queued.swap(true, Ordering::Relaxed) {
        c.kick(Kick::Drop);
    }
}

/// Hub.deliver: the bot read-only filter, then a non-blocking enqueue.
fn deliver(c: &Arc<Client>, op: &str, frame: &Arc<str>) {
    if c.is_bot && !BOT_READABLE_OPS.contains(&op) {
        return;
    }
    if c.removed.load(Ordering::Relaxed) {
        return;
    }
    if let Err(mpsc::error::TrySendError::Full(_)) = c.tx.try_send(frame.clone()) {
        queue_unregister(c);
    }
}

/// ws.BotReadableOps.
const BOT_READABLE_OPS: [&str; 14] = [
    "message_create",
    "message_update",
    "message_delete",
    "reaction_update",
    "message_pin",
    "message_unpin",
    "member_join",
    "member_leave",
    "member_update",
    "typing_start",
    "channel_create",
    "channel_update",
    "channel_delete",
    "application_action_invocation",
];

/// statusPriority.
fn priority(status: &str) -> u8 {
    match status {
        "online" => 4,
        "idle" => 3,
        "dnd" => 2,
        "offline" => 1,
        _ => 0,
    }
}

impl State {
    /// computeAggregateStatusLocked.
    fn aggregate(&self, user: &str) -> String {
        let mut best = (0, "offline");
        for slot in self.clients.get(user).into_iter().flat_map(|m| m.values()) {
            let p = priority(&slot.status);
            if p > best.0 {
                best = (p, slot.status.as_str());
            }
        }
        best.1.to_string()
    }

    fn index_add(&mut self, client: &Arc<Client>, server: &str) {
        self.servers
            .entry(server.to_string())
            .or_default()
            .insert(client.id, client.clone());
    }

    fn index_remove(&mut self, client: &Client, server: &str) {
        if let Some(m) = self.servers.get_mut(server) {
            m.remove(&client.id);
            if m.is_empty() {
                self.servers.remove(server);
            }
        }
    }
}

/// Hub.addClient (through the register channel). false when the hub is
/// shutting down or the connection was already removed.
pub(crate) fn add_client(
    client: &Arc<Client>,
    server_ids: Vec<String>,
    pref_status: &str,
    profile: Option<UserInfo>,
) -> bool {
    let mut st = lock();
    if st.shutting_down || client.removed.load(Ordering::Relaxed) {
        drop(st);
        client.removed.store(true, Ordering::Relaxed);
        client.kick(Kick::Drop);
        return false;
    }
    let user = client.user_id.clone();
    let first = st.clients.get(&user).is_none_or(|m| m.is_empty());
    if first && let Some(p) = profile {
        st.infos.insert(user.clone(), p);
    }
    let mut pref = pref_status.to_string();
    if !first && let Some(existing) = st.clients.get(&user).and_then(|m| m.values().next()) {
        pref = existing.pref_status.clone();
    }
    let status = if pref.is_empty() {
        "online".to_string()
    } else {
        pref.clone()
    };
    // A new tab inherits the account preference and never clears a hidden
    // flag another tab established.
    if pref == "offline" {
        st.invisible.insert(user.clone());
    } else if first {
        st.invisible.remove(&user);
    }
    for sid in &server_ids {
        st.index_add(client, sid);
    }
    st.clients.entry(user.clone()).or_default().insert(
        client.id,
        Slot {
            client: client.clone(),
            server_ids,
            pref_status: pref,
            status: status.clone(),
        },
    );
    crate::logx::Rec::info("ws.hub", "client connected")
        .str("user_id", &user)
        .str("status", &status)
        .raw(
            "total_connections",
            st.clients.get(&user).map_or(0, |m| m.len()),
        )
        .log();
    if first {
        HUB.serial
            .submit(&user, presence::first_connect(user.clone(), status));
    } else {
        let aggregate = st.aggregate(&user);
        HUB.serial.submit(
            &user,
            presence::manual_update(user.clone(), aggregate, true),
        );
    }
    // OnGameActivityConnect, after the presence callback (same order).
    HUB.serial
        .submit(&user, crate::game::hub_connect(user.clone(), client.id));
    true
}

/// Hub.removeClient: the presence callback for a full or a partial
/// disconnect. Idempotent.
pub(crate) fn remove_client(client: &Arc<Client>) {
    client.removed.store(true, Ordering::Relaxed);
    let mut st = lock();
    let user = client.user_id.clone();
    let Some(slot) = st.clients.get_mut(&user).and_then(|m| m.remove(&client.id)) else {
        drop(st);
        client.kick(Kick::Drop);
        return;
    };
    for sid in &slot.server_ids {
        st.index_remove(client, sid);
    }
    if st.clients.get(&user).is_none_or(|m| m.is_empty()) {
        st.clients.remove(&user);
        st.invisible.remove(&user);
        st.infos.remove(&user);
        crate::logx::Rec::info("ws.hub", "user fully disconnected")
            .str("user_id", &user)
            .log();
        HUB.serial
            .submit(&user, presence::fully_disconnected(user.clone()));
    } else {
        let aggregate = st.aggregate(&user);
        crate::logx::Rec::info("ws.hub", "client disconnected")
            .str("user_id", &user)
            .raw(
                "remaining_connections",
                st.clients.get(&user).map_or(0, |m| m.len()),
            )
            .str("aggregate_status", &aggregate)
            .log();
        HUB.serial.submit(
            &user,
            presence::manual_update(user.clone(), aggregate, true),
        );
    }
    // OnGameActivityDisconnect, after the presence callback.
    HUB.serial
        .submit(&user, crate::game::hub_disconnect(user.clone(), client.id));
    drop(st);
    client.kick(Kick::Drop);
}

/// Client.handlePresenceUpdate's hub half: an automatic status changes only
/// this connection (and only while the account preference is online); a
/// manual one is account-wide and hides the user at once when offline.
pub(crate) fn client_presence(client: &Client, status: &str, is_auto: bool) {
    let mut st = lock();
    if st.shutting_down {
        return;
    }
    let user = client.user_id.clone();
    let Some(slots) = st.clients.get_mut(&user) else {
        return;
    };
    if is_auto {
        let Some(slot) = slots.get_mut(&client.id) else {
            return;
        };
        if !slot.pref_status.is_empty() && slot.pref_status != "online" {
            return;
        }
        slot.status = status.to_string();
    } else {
        for slot in slots.values_mut() {
            slot.pref_status = status.to_string();
            slot.status = status.to_string();
        }
        if status == "offline" {
            st.invisible.insert(user.clone());
        }
    }
    let aggregate = st.aggregate(&user);
    HUB.serial.submit(
        &user,
        presence::manual_update(user.clone(), aggregate, is_auto),
    );
    drop(st);
    // onGameActivityPresenceChange (`go cb(userID)`) on any offline update.
    if status == "offline" {
        crate::game::spawn(async move {
            crate::game::policy_changed(&user, crate::game::Cx::callback()).await
        });
    }
}

/// Hub.CommitPresenceVisibility: applied only while every connection still
/// has that preference.
fn commit_presence_visibility(user: &str, status: &str) -> bool {
    if !matches!(status, "online" | "idle" | "dnd" | "offline") {
        return false;
    }
    let mut st = lock();
    let Some(slots) = st.clients.get(user).filter(|m| !m.is_empty()) else {
        return false;
    };
    for slot in slots.values() {
        let pref = if slot.pref_status.is_empty() {
            "online"
        } else {
            slot.pref_status.as_str()
        };
        if pref != status {
            return false;
        }
    }
    if status == "offline" {
        st.invisible.insert(user.to_string());
    } else {
        st.invisible.remove(user);
    }
    drop(st);
    // onGameActivityPresenceChange after a committed visibility change.
    let user = user.to_string();
    crate::game::spawn(async move {
        crate::game::policy_changed(&user, crate::game::Cx::callback()).await
    });
    true
}

/// getUserUsername: the cached username ("" when not cached).
pub(crate) fn cached_username(user: &str) -> String {
    lock()
        .infos
        .get(user)
        .map(|i| i.username.clone())
        .unwrap_or_default()
}

/// The cached profile of a connected user (the voice ops read it).
pub(crate) fn cached_user_info(user: &str) -> UserInfo {
    lock().infos.get(user).cloned().unwrap_or_default()
}

/// voiceService.voiceEpoch.
pub(crate) fn voice_epoch() -> &'static str {
    &HUB.voice_epoch
}

/// Hub.GameActivityEpoch.
pub(crate) fn game_activity_epoch() -> &'static str {
    &HUB.game_activity_epoch
}

/// A registered connection of `user` with this physical id (none while
/// shutting down).
fn game_connection(st: &State, user: &str, id: u64) -> Option<Arc<Client>> {
    if st.shutting_down {
        return None;
    }
    st.clients.get(user)?.get(&id).map(|s| s.client.clone())
}

/// Hub.HasGameActivityConnection.
pub(crate) fn game_connection_has(user: &str, id: u64) -> bool {
    game_connection(&lock(), user, id).is_some()
}

/// ValidateGameActivityConnection's hub half: the connection's auth
/// session, for a human connection bound to one (the caller validates it
/// after the lock is released).
pub(crate) fn game_connection_session(user: &str, id: u64) -> Option<String> {
    let c = game_connection(&lock(), user, id)?;
    (!c.is_bot && !c.session_id.is_empty()).then(|| c.session_id.clone())
}

/// Hub.WithGameActivityConnection: `commit` runs under the hub lock while
/// the connection is registered (None when it is not).
pub(crate) fn game_connection_with<T>(
    user: &str,
    id: u64,
    commit: impl FnOnce() -> T,
) -> Option<T> {
    let st = lock();
    game_connection(&st, user, id)?;
    Some(commit())
}

/// registerHubCallbacks' stop function, the hub's part of it:
/// presenceDebouncer.stopAll(). Offline transitions that were waiting out
/// their grace period are dropped, as in Go; the next start resets stale
/// presence.
pub fn stop_callbacks() {
    HUB.debouncer.stop_all();
}

/// Hub.Shutdown (server/ws/hub.go:261-298): closes admission; stops the
/// ordered callbacks, discarding the queued ones and waiting for those
/// running, before anything else (the caller closes the database after
/// this); then closes every connection. Returns how many were closed (the
/// "hub shut down" line's `connections_closed`).
///
/// The connections stay registered while the callbacks finish, as in Go,
/// so what a running callback sends still reaches them.
pub async fn shutdown() -> usize {
    shutdown_of(&HUB).await
}

/// `shutdown` for one hub (the process has one; the tests make their own,
/// as stopping the shared one would stop it for every other test).
async fn shutdown_of(hub: &Inner) -> usize {
    hub.lock().shutting_down = true;
    hub.serial.stop().await;
    let clients: Vec<Arc<Client>> = {
        let mut st = hub.lock();
        let all = st
            .clients
            .values()
            .flat_map(|m| m.values().map(|s| s.client.clone()))
            .collect();
        st.clients.clear();
        st.servers.clear();
        all
    };
    let closed = clients.len();
    for c in clients {
        c.removed.store(true, Ordering::Relaxed);
        c.kick(Kick::Drop);
    }
    closed
}

// ---------------------------------------------------------------- frames

/// ws.Event, marshalled: every field omitempty, in declaration order.
#[derive(Default, Clone, Copy)]
pub struct Frame<'a> {
    /// `json:"dm_sequence,omitempty,string"`.
    pub dm_sequence: i64,
    pub event_id: &'a str,
    pub channel_sequence: i64,
    pub op: &'a str,
    /// The `d` JSON; empty means nil (omitted).
    pub data: &'a str,
    pub seq: i64,
    pub server_id: &'a str,
    pub voice_epoch: &'a str,
    pub voice_revision: u64,
}

impl Frame<'_> {
    pub fn to_json(self) -> String {
        let mut o = Obj::new();
        if self.dm_sequence != 0 {
            o = o.str("dm_sequence", &self.dm_sequence.to_string());
        }
        if !self.event_id.is_empty() {
            o = o.str("event_id", self.event_id);
        }
        if self.channel_sequence != 0 {
            o = o.raw("channel_sequence", &self.channel_sequence.to_string());
        }
        o = o.str("op", self.op);
        if !self.data.is_empty() {
            o = o.raw("d", self.data);
        }
        if self.seq != 0 {
            o = o.raw("seq", &self.seq.to_string());
        }
        if !self.server_id.is_empty() {
            o = o.str("server_id", self.server_id);
        }
        if !self.voice_epoch.is_empty() {
            o = o.str("voice_epoch", self.voice_epoch);
        }
        if self.voice_revision != 0 {
            o = o.raw("voice_revision", &self.voice_revision.to_string());
        }
        o.finish()
    }
}

fn next_seq() -> i64 {
    HUB.seq.fetch_add(1, Ordering::Relaxed) + 1
}

/// `json.Marshal(PresenceData{...})`.
fn presence_json(user: &str, status: &str, is_auto: bool) -> String {
    Obj::new()
        .str("user_id", user)
        .str("status", status)
        .bool("is_auto", is_auto)
        .finish()
}

// ---------------------------------------------------------------- broadcasts

/// The ws.Broadcaster and ws.UserStateProvider halves of the hub, as plain
/// functions for domain code (each mirrors the Go method of the same name).
/// `frame.seq` is ignored: the hub assigns it.
#[allow(
    dead_code,
    reason = "the publication API the other domains call as they are ported"
)]
pub mod publish {
    use super::*;

    /// BroadcastToAll.
    pub fn to_all(frame: Frame<'_>) {
        let json: Arc<str> = Frame {
            seq: next_seq(),
            ..frame
        }
        .to_json()
        .into();
        let st = lock();
        for slot in st.clients.values().flat_map(|m| m.values()) {
            deliver(&slot.client, frame.op, &json);
        }
    }

    /// BroadcastToAllExcept.
    pub fn to_all_except(exclude: &str, frame: Frame<'_>) {
        let json: Arc<str> = Frame {
            seq: next_seq(),
            ..frame
        }
        .to_json()
        .into();
        let st = lock();
        for (user, m) in &st.clients {
            if user != exclude {
                for slot in m.values() {
                    deliver(&slot.client, frame.op, &json);
                }
            }
        }
    }

    /// BroadcastToUser.
    pub fn to_user(user: &str, frame: Frame<'_>) {
        let json: Arc<str> = Frame {
            seq: next_seq(),
            ..frame
        }
        .to_json()
        .into();
        let st = lock();
        for slot in st.clients.get(user).into_iter().flat_map(|m| m.values()) {
            deliver(&slot.client, frame.op, &json);
        }
    }

    /// BroadcastToUsers: nothing (not even a seq) for an empty list.
    pub fn to_users(users: &[String], frame: Frame<'_>) {
        if users.is_empty() {
            return;
        }
        let json: Arc<str> = Frame {
            seq: next_seq(),
            ..frame
        }
        .to_json()
        .into();
        let unique: HashSet<&str> = users.iter().map(String::as_str).collect();
        let st = lock();
        for user in unique {
            for slot in st.clients.get(user).into_iter().flat_map(|m| m.values()) {
                deliver(&slot.client, frame.op, &json);
            }
        }
    }

    /// BroadcastToServer: server_id is set on the event.
    pub fn to_server(server: &str, frame: Frame<'_>) {
        to_server_except(server, "", frame);
    }

    /// BroadcastToServerExcept ("" excludes nobody).
    pub fn to_server_except(server: &str, exclude: &str, frame: Frame<'_>) {
        let json: Arc<str> = Frame {
            seq: next_seq(),
            server_id: server,
            ..frame
        }
        .to_json()
        .into();
        let st = lock();
        for c in st.servers.get(server).into_iter().flat_map(|m| m.values()) {
            if exclude.is_empty() || c.user_id != exclude {
                deliver(c, frame.op, &json);
            }
        }
    }

    /// GetOnlineUserIDs (invisible users included), sorted.
    pub fn online_user_ids() -> Vec<String> {
        let mut ids: Vec<String> = lock().clients.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// GetVisibleOnlineUserIDs.
    pub fn visible_online_user_ids() -> Vec<String> {
        let st = lock();
        let mut ids: Vec<String> = st
            .clients
            .keys()
            .filter(|u| !st.invisible.contains(*u))
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    /// GetOnlineUserIDsForServer: the distinct users with a connection
    /// indexed under the server.
    pub fn online_user_ids_for_server(server: &str) -> Vec<String> {
        let st = lock();
        let mut ids: Vec<String> = st
            .servers
            .get(server)
            .into_iter()
            .flat_map(|m| m.values().map(|c| c.user_id.clone()))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ids.sort();
        ids
    }

    /// IsVisibleOnline.
    pub fn is_visible_online(user: &str) -> bool {
        let st = lock();
        !st.shutting_down && !st.invisible.contains(user) && st.clients.contains_key(user)
    }

    /// IsInvisible.
    pub fn is_invisible(user: &str) -> bool {
        lock().invisible.contains(user)
    }

    /// SetInvisible.
    pub fn set_invisible(user: &str, invisible: bool) {
        let mut st = lock();
        if invisible {
            st.invisible.insert(user.to_string());
        } else {
            st.invisible.remove(user);
        }
    }

    /// DisconnectUser: close 4001 session_revoked on every connection. Go
    /// pairs every hub.DisconnectUser with voiceService.DisconnectUser
    /// (sessions revoked, platform ban, account deletion), so it runs here.
    pub fn disconnect_user(user: &str) {
        disconnect(user, None);
        if let Some(v) = crate::voice::get()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let user = user.to_string();
            tokio::spawn(async move { v.disconnect_user(&user).await });
        }
    }

    /// DisconnectSession: only the connections of one auth session.
    pub fn disconnect_session(user: &str, session: &str) {
        disconnect(user, Some(session));
    }

    fn disconnect(user: &str, session: Option<&str>) {
        let clients: Vec<Arc<Client>> = lock()
            .clients
            .get(user)
            .into_iter()
            .flat_map(|m| m.values())
            .filter(|s| session.is_none_or(|sid| s.client.session_id == sid))
            .map(|s| s.client.clone())
            .collect();
        for c in clients {
            c.kick(Kick::Close(4001, "session_revoked"));
            remove_client(&c);
        }
    }

    /// AddClientServerID.
    pub fn add_client_server_id(user: &str, server: &str) {
        let mut guard = lock();
        let st = &mut *guard;
        let mut added = Vec::new();
        for slot in st
            .clients
            .get_mut(user)
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            if !slot.server_ids.iter().any(|s| s == server) {
                slot.server_ids.push(server.to_string());
                added.push(slot.client.clone());
            }
        }
        for c in added {
            st.index_add(&c, server);
        }
    }

    /// RemoveClientServerID.
    pub fn remove_client_server_id(user: &str, server: &str) {
        let mut guard = lock();
        let st = &mut *guard;
        let mut removed = Vec::new();
        for slot in st
            .clients
            .get_mut(user)
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            if let Some(i) = slot.server_ids.iter().position(|s| s == server) {
                slot.server_ids.remove(i);
                removed.push(slot.client.clone());
            }
        }
        for c in removed {
            st.index_remove(&c, server);
        }
    }

    /// UpdateUserInfo: only for a user the hub already caches (online).
    pub fn update_user_info(user: &str, username: &str, display_name: &str, avatar_url: &str) {
        let mut st = lock();
        if let Some(info) = st.infos.get_mut(user) {
            *info = UserInfo {
                username: username.to_string(),
                display_name: display_name.to_string(),
                avatar_url: avatar_url.to_string(),
            };
        }
    }

    /// Why allowedViewers could not name a channel's viewers, with the text
    /// Go puts in the record's `err` attribute.
    #[derive(Debug, PartialEq, Eq)]
    pub enum ViewersError {
        /// channelRepo.GetByID failed ("not found" for a missing row).
        ChannelFetch(String),
        /// ResolveChannelPermissionsBulk failed.
        Resolve(String),
    }

    impl ViewersError {
        /// The message of messageService.allowedViewers' error record.
        pub fn message(&self) -> &'static str {
            match self {
                ViewersError::ChannelFetch(_) => "allowedViewers channel fetch failed",
                ViewersError::Resolve(_) => "bulk permission resolve failed",
            }
        }

        /// pkg.ErrText(err) of that record.
        pub fn text(&self) -> &str {
            match self {
                ViewersError::ChannelFetch(text) | ViewersError::Resolve(text) => text,
            }
        }

        /// sqliteChannelRepo.GetByID's wrap of a database error.
        fn fetch(e: &sqlx::Error) -> ViewersError {
            ViewersError::ChannelFetch(format!(
                "failed to get channel by id: {}",
                crate::logx::err_text(e)
            ))
        }
    }

    /// messageService.allowedViewers: the online members of the channel's
    /// server who may view and read it (cached permissions, as in Go). The
    /// error is Go's `ok == false`, with what failed and why so the caller
    /// can write the record Go writes.
    pub async fn channel_readers(
        pool: &PgPool,
        channel: &str,
    ) -> Result<Vec<String>, ViewersError> {
        let mut conn = pool.acquire().await.map_err(|e| ViewersError::fetch(&e))?;
        channel_readers_on(&mut conn, channel).await
    }

    /// `channel_readers` on a connection the caller already holds, so a
    /// request never needs a second one for its broadcast audience.
    pub async fn channel_readers_on(
        conn: &mut sqlx::PgConnection,
        channel: &str,
    ) -> Result<Vec<String>, ViewersError> {
        let ch = match crate::servers::repo::channel_by_id(conn, channel).await {
            Ok(Some(ch)) => ch,
            Ok(None) => return Err(ViewersError::ChannelFetch("not found".to_string())),
            Err(e) => return Err(ViewersError::fetch(&e)),
        };
        server_channel_readers(conn, &ch.server_id, channel)
            .await
            .map_err(ViewersError::Resolve)
    }

    /// allowedViewers after the channel fetch, for a caller that already
    /// holds the channel's server (reactionService.ToggleReaction): the
    /// error is the bulk resolver's text.
    pub async fn server_channel_readers(
        conn: &mut sqlx::PgConnection,
        server: &str,
        channel: &str,
    ) -> Result<Vec<String>, String> {
        let online = online_user_ids_for_server(server);
        // ResolveChannelPermissionsBulk through the permission cache: only
        // the viewers without a cached entry are read (three queries).
        let perms = crate::permcache::channel_bulk(conn, channel, &online).await?;
        Ok(online
            .into_iter()
            .filter(|u| perms.get(u).is_some_and(|p| can_read(*p)))
            .collect())
    }

    /// Runs `job` after every queued per-server broadcast of `server`, so
    /// one server's events keep their order. For domain code that resolves an
    /// audience itself before broadcasting.
    pub fn in_server_order<Fut>(server: &str, job: Fut)
    where
        Fut: Future<Output = ()> + Send + 'static,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            HUB.serial.submit(&server_key(server), job);
        }
    }
}

/// models.PermCanReadChannel.
fn can_read(p: i64) -> bool {
    use crate::servers::perm;
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

fn server_key(server: &str) -> String {
    format!("\u{0}server:{server}")
}

/// A server broadcast made now, or behind the queued ones of that server.
fn server_ordered(server: &str, run: impl FnOnce() + Send + 'static) {
    let key = server_key(server);
    if HUB.serial.busy(&key) && tokio::runtime::Handle::try_current().is_ok() {
        HUB.serial.submit(&key, async move { run() });
    } else {
        run();
    }
}

// ---------------------------------------------------------------- the seams

/// The seams take `ws.Event.Data` as JSON: "" and "null" both stand for a
/// nil Data, which `omitempty` leaves out.
fn seam_data(data: String) -> String {
    if data == "null" { String::new() } else { data }
}

impl Hub {
    /// Hub.BroadcastToServer(server, ws.Event{Op: op, Data: data()}).
    pub fn to_server(&self, server: &str, op: &'static str, data: impl FnOnce() -> String) {
        let data = seam_data(data());
        let server = server.to_string();
        server_ordered(&server.clone(), move || {
            publish::to_server(
                &server,
                Frame {
                    op,
                    data: &data,
                    ..Frame::default()
                },
            );
        });
    }

    /// broadcastVisibleChannel: the online members of the channel's server
    /// who may view it (and read it, for a thread). With nobody online Go
    /// returns before any lookup.
    pub fn channel_to_viewers(
        &self,
        server: &str,
        channel: &str,
        op: &'static str,
        data: impl FnOnce() -> String,
    ) {
        if publish::online_user_ids_for_server(server).is_empty() {
            return;
        }
        let Some(pool) = pool() else { return };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let data = seam_data(data());
        let (server, channel) = (server.to_string(), channel.to_string());
        let key = server_key(&server);
        HUB.serial.submit(&key, async move {
            let online = publish::online_user_ids_for_server(&server);
            if online.is_empty() {
                return;
            }
            let Ok(mut conn) = pool.acquire().await else {
                return;
            };
            let thread = match crate::servers::repo::channel_by_id(&mut conn, &channel).await {
                Ok(Some(c)) => c.kind == "thread",
                // The channel row is gone (a delete): Go still has the struct
                // and resolves against its overrides, which are gone too.
                Ok(None) => false,
                Err(_) => return,
            };
            let perms =
                match crate::servers::overrides::resolve_channel_bulk(&mut conn, &channel, &online)
                    .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        crate::logx::Rec::error(
                            "service.channel",
                            "channel event permission lookup failed",
                        )
                        .str("channel_id", &channel)
                        .err("error", &crate::logx::err_text(&e))
                        .log();
                        return;
                    }
                };
            let mut visible = Vec::new();
            for user in online {
                let p = perms.get(&user).copied().unwrap_or(0);
                use crate::servers::perm;
                if perm::has(p, perm::VIEW_CHANNEL)
                    && (!thread || perm::has(p, perm::bit("PermReadMessages").unwrap_or(0)))
                {
                    visible.push(user);
                }
            }
            publish::to_users(
                &visible,
                Frame {
                    op,
                    data: &data,
                    server_id: &server,
                    ..Frame::default()
                },
            );
        });
    }

    /// VoiceChannelDeletionHandler.DeleteVoiceChannel.
    pub fn voice_channel_deleted(&self, server: &str, channel: &str) {
        if let Some(v) = crate::voice::get() {
            v.delete_voice_channel(server, channel);
        }
    }

    /// MemberVoiceDisconnecter.DisconnectSanctionedMember.
    pub fn member_sanctioned(&self, server: &str, user: &str) {
        let Some(v) = crate::voice::get() else { return };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (server, user) = (server.to_string(), user.to_string());
        v.mark_sanctioned(&server, &user);
        tokio::spawn(async move { v.disconnect_sanctioned(&server, &user).await });
    }

    /// cachingPermResolver.invalidateChannelCache: drop the channel's
    /// cached permissions, then the voice recheck (afterInvalidation).
    pub fn channel_permissions_changed(&self, channel: &str) {
        crate::permcache::invalidate_channel(channel);
        let Some(v) = crate::voice::get() else { return };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let channel = channel.to_string();
        tokio::spawn(async move { v.recheck_access("", &channel).await });
    }

    /// GameActivityService.MembershipRemoved and RemoveClientServerID.
    pub fn membership_removed(&self, server: &str, user: &str) {
        crate::game::spawn(crate::game::membership_removed(
            server.to_string(),
            user.to_string(),
        ));
        let (server, user) = (server.to_string(), user.to_string());
        server_ordered(&server.clone(), move || {
            publish::remove_client_server_id(&user, &server);
        });
    }

    /// serverService.membershipVoiceCleanup: DisconnectServerMember.
    pub fn membership_voice_cleanup(&self, server: &str, user: &str) {
        if let Some(v) = crate::voice::get() {
            v.disconnect_server_member(server, user);
        }
    }

    /// AddClientServerID, then GameActivityService.MembershipAdded.
    pub fn membership_added(&self, server: &str, user: &str) {
        let (server, user) = (server.to_string(), user.to_string());
        let (s, u) = (server.clone(), user.clone());
        server_ordered(&server.clone(), move || {
            publish::add_client_server_id(&user, &server);
        });
        crate::game::spawn(crate::game::membership_added(s, u));
    }

    /// broadcastJoinedServerMember: the user's member view with their roles,
    /// redacted, as member_join to the server.
    pub fn member_joined(&self, server: &str, user: &str) {
        let Some(pool) = pool() else { return };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (server, user) = (server.to_string(), user.to_string());
        HUB.serial.submit(&server_key(&server), async move {
            let Ok(mut conn) = pool.acquire().await else {
                return;
            };
            let u = match crate::auth::repo::user_by_id(&mut conn, &user).await {
                Ok(Some(u)) => u,
                other => {
                    let err = match &other {
                        Err(e) => crate::logx::err_text(e),
                        _ => "not found".to_string(),
                    };
                    crate::logx::Rec::error(
                        "service.server",
                        "failed to get user for member_join broadcast",
                    )
                    .str("user_id", &user)
                    .err("err", &err)
                    .log();
                    return;
                }
            };
            let roles = crate::servers::repo::member_roles(&mut conn, &user, &server)
                .await
                .unwrap_or_default();
            let mut member = crate::servers::members::Member::from_user(&u, roles);
            member.redact();
            publish::to_server(
                &server,
                Frame {
                    op: "member_join",
                    data: &member.to_json(),
                    ..Frame::default()
                },
            );
        });
    }

    /// GameActivityService.ServerDeleted.
    pub fn server_deleted(&self, server: &str) {
        crate::game::spawn(crate::game::server_deleted(server.to_string()));
    }

    /// Hub.BroadcastToUser(user, ws.Event{Op: op, Data: data()}).
    pub fn to_user(&self, user: &str, op: &'static str, data: impl FnOnce() -> String) {
        publish::to_user(
            user,
            Frame {
                op,
                data: &seam_data(data()),
                ..Frame::default()
            },
        );
    }

    /// The hub side of memberService.UpdateProfile: Hub.UpdateUserInfo and
    /// the redacted member_update to each of the user's servers.
    /// profile_audience_invalidated needs the audience the users domain
    /// computes and is not sent from here.
    pub fn profile_updated(&self, user: &str, member: impl FnOnce() -> String) {
        let member = member();
        let Some(fields) = crate::gojson::parse_document(member.as_bytes()) else {
            return;
        };
        let text = |key: &str| -> String {
            match &fields {
                crate::gojson::Value::Object(m) => m
                    .iter()
                    .rev()
                    .find(|(k, _)| k == key)
                    .and_then(|(_, v)| match v {
                        crate::gojson::Value::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_default(),
                _ => String::new(),
            }
        };
        publish::update_user_info(
            user,
            &text("username"),
            &text("display_name"),
            &text("avatar_url"),
        );
        let redacted = redact_member_json(&member);
        let Some(pool) = pool() else { return };
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let user = user.to_string();
        tokio::spawn(async move {
            let Ok(mut conn) = pool.acquire().await else {
                return;
            };
            let Ok(servers) = server_ids_of(&mut conn, &user).await else {
                return;
            };
            for server in servers {
                let data = redacted.clone();
                server_ordered(&server.clone(), move || {
                    publish::to_server(
                        &server,
                        Frame {
                            op: "member_update",
                            data: &data,
                            ..Frame::default()
                        },
                    );
                });
            }
        });
    }

    /// GameActivityService.RelationshipChanged.
    pub fn relationship_changed(&self, a: &str, b: &str) {
        crate::game::spawn(crate::game::relationship_changed(
            a.to_string(),
            b.to_string(),
        ));
    }
}

/// MemberWithRoles.RedactProfileFields on a marshalled member: the six
/// profile fields become null and profile_fields_redacted is set.
fn redact_member_json(member: &str) -> String {
    const REDACTED: [&str; 6] = [
        "avatar_animated_url",
        "banner_url",
        "banner_animated_url",
        "bio",
        "pronouns",
        "accent_color",
    ];
    let Some(spans) = crate::gojson::object_spans(member.as_bytes()) else {
        return member.to_string();
    };
    let mut o = Obj::new();
    for (k, r) in &spans {
        if k == "profile_fields_redacted" {
            continue;
        }
        if REDACTED.contains(&k.as_str()) {
            o = o.raw(k, "null");
        } else {
            o = o.raw(k, &member[r.clone()]);
        }
    }
    o.bool("profile_fields_redacted", true).finish()
}

/// GetUserServers' ids, in its order.
async fn server_ids_of(conn: &mut sqlx::PgConnection, user: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT s.id FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
         WHERE sm.user_id = $1 ORDER BY sm.position ASC, sm.joined_at ASC",
    )
    .bind(user)
    .fetch_all(conn)
    .await
}

// ---------------------------------------------------------------- ordered jobs

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

/// presenceCallbackDispatcher: the jobs of one key run one at a time, in
/// submission order; different keys run concurrently.
///
/// A user's key holds the callbacks Go runs on that dispatcher (presence,
/// game activity, the voice, typing, P2P and game join callbacks). The
/// per-server keys (`server_key`) order this hub's own server broadcasts;
/// Go has no dispatcher for those, and `stop` leaves them alone.
#[derive(Default)]
struct Serial {
    state: Mutex<SerialState>,
    /// Woken when the last running user callback ends after `stop`.
    idle: Notify,
}

#[derive(Default)]
struct SerialState {
    queues: HashMap<String, VecDeque<Job>>,
    /// presenceCallbackDispatcher.stopping.
    stopping: bool,
    /// User callbacks running now (Go's busy workers, workerWG).
    running: usize,
}

/// Whether `key` is a user's (a dispatcher key), not a `server_key`.
fn dispatcher_key(key: &str) -> bool {
    !key.starts_with('\u{0}')
}

impl Serial {
    fn lock(&self) -> MutexGuard<'_, SerialState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn busy(&self, key: &str) -> bool {
        self.lock().queues.contains_key(key)
    }

    /// reserve + submit. A user callback submitted after `stop` is dropped,
    /// as reserve gives no ticket once the dispatcher is stopping.
    fn submit(&'static self, key: &str, job: impl Future<Output = ()> + Send + 'static) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let user = dispatcher_key(key);
        let mut st = self.lock();
        if user && st.stopping {
            return;
        }
        if let Some(q) = st.queues.get_mut(key) {
            q.push_back(Box::pin(job));
            return;
        }
        st.queues.insert(key.to_string(), VecDeque::new());
        drop(st);
        let key = key.to_string();
        rt.spawn(async move {
            let mut next: Option<Job> = Some(Box::pin(job));
            while let Some(job) = next {
                {
                    let mut st = self.lock();
                    if user && st.stopping {
                        // Its turn came after stop: discarded, like a
                        // pending ticket (and stop cleared the rest).
                        st.queues.remove(&key);
                        drop(st);
                        drop(job);
                        return;
                    }
                    if user {
                        st.running += 1;
                    }
                }
                // A panicking job must not stall the key.
                let _ = tokio::spawn(job).await;
                let mut st = self.lock();
                if user {
                    st.running -= 1;
                    if st.stopping {
                        st.queues.remove(&key);
                        let last = st.running == 0;
                        drop(st);
                        if last {
                            self.idle.notify_waiters();
                        }
                        return;
                    }
                }
                next = st.queues.get_mut(&key).and_then(VecDeque::pop_front);
                if next.is_none() {
                    st.queues.remove(&key);
                }
            }
        });
    }

    /// presenceCallbackDispatcher.shutdown (hub_presence_callbacks.go:
    /// 279-305): admission stops, the queued user callbacks are discarded
    /// without running, and the running ones are waited for. Like Go's, the
    /// wait has no bound of its own: "a callback that never returns cannot
    /// be canceled"; each callback is bounded by its own contexts. A second
    /// call waits as the first does.
    async fn stop(&self) {
        let discarded: Vec<Job> = {
            let mut st = self.lock();
            st.stopping = true;
            st.queues
                .iter_mut()
                .filter(|(key, _)| dispatcher_key(key))
                .flat_map(|(_, q)| q.drain(..))
                .collect()
        };
        // Dropped outside the lock: a job's captures may take it.
        drop(discarded);
        loop {
            let idle = self.idle.notified();
            if self.lock().running == 0 {
                return;
            }
            idle.await;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A connection of `user` in the hub, and the frames it is sent.
    pub(crate) fn listen(user: &str) -> mpsc::Receiver<Arc<str>> {
        let (client, frames) = Client::new(user.into(), String::new(), false);
        let slot = Slot {
            client: client.clone(),
            server_ids: vec![],
            pref_status: String::new(),
            status: "online".into(),
        };
        let mut st = lock();
        st.clients
            .entry(user.into())
            .or_default()
            .insert(client.id, slot);
        frames
    }

    /// Go's Hub.Shutdown joins the presence callbacks before main closes
    /// the database (hub.go:270-275, hub_presence_callbacks.go:279-305): a
    /// running callback finishes before `stop` returns, one still queued is
    /// discarded, a later one is refused, and the server broadcasts (not
    /// Go's dispatcher) go on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_waits_for_the_running_callback_and_discards_the_queued() {
        use std::sync::atomic::AtomicUsize;
        let serial: &'static Serial = Box::leak(Box::default());
        let finished = Arc::new(AtomicBool::new(false));
        let ran_after = Arc::new(AtomicUsize::new(0));
        let (started, running) = tokio::sync::oneshot::channel();
        let f = finished.clone();
        serial.submit("u1", async move {
            let _ = started.send(());
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            f.store(true, Ordering::SeqCst);
        });
        for key in ["u1", "u1"] {
            let r = ran_after.clone();
            serial.submit(key, async move {
                r.fetch_add(1, Ordering::SeqCst);
            });
        }
        running.await.unwrap();
        let begun = std::time::Instant::now();
        serial.stop().await;
        assert!(
            finished.load(Ordering::SeqCst),
            "returned before the running callback ended"
        );
        assert!(begun.elapsed() >= std::time::Duration::from_millis(150));
        let r = ran_after.clone();
        serial.submit("u3", async move {
            r.fetch_add(1, Ordering::SeqCst);
        });
        let (sent, broadcast) = tokio::sync::oneshot::channel();
        serial.submit(&server_key("s1"), async move {
            let _ = sent.send(());
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), broadcast)
            .await
            .expect("server broadcasts still run")
            .unwrap();
        serial.stop().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // u1's two queued callbacks and u3's never ran.
        assert_eq!(ran_after.load(Ordering::SeqCst), 0);
        assert!(!serial.busy("u1") && !serial.busy("u3"));
    }

    /// Hub.Shutdown (hub.go:261-298) itself, on a hub of the test's own:
    /// the flag first, then presenceCallbacks.shutdown() joins the running
    /// user callback (which still finds its connection registered and can
    /// send to it) and discards the queued one, and only then are the
    /// connections collected and closed. Without the join the connection
    /// is gone before the callback's frame is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hub_shutdown_joins_the_running_callback_before_closing_connections() {
        let hub: &'static Inner = Box::leak(Box::new(Inner::new()));
        let (client, mut rx) = Client::new("u1".into(), String::new(), false);
        hub.lock().clients.entry("u1".into()).or_default().insert(
            client.id,
            Slot {
                client: client.clone(),
                server_ids: vec![],
                pref_status: String::new(),
                status: "online".into(),
            },
        );
        let (started, running) = tokio::sync::oneshot::channel();
        let seen = Arc::new(Mutex::new(None::<(bool, bool)>));
        let (s, c) = (seen.clone(), client.clone());
        hub.serial.submit("u1", async move {
            let _ = started.send(());
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let registered = hub.lock().clients.contains_key("u1");
            let open = c.kick.lock().unwrap().is_none();
            deliver(&c, "presence_update", &Arc::from("callback"));
            *s.lock().unwrap() = Some((registered, open));
        });
        let queued_ran = Arc::new(AtomicBool::new(false));
        let q = queued_ran.clone();
        hub.serial
            .submit("u1", async move { q.store(true, Ordering::SeqCst) });
        running.await.unwrap();

        assert_eq!(shutdown_of(hub).await, 1);
        assert_eq!(
            *seen.lock().unwrap(),
            Some((true, true)),
            "the callback ran to its end with its connection registered and open"
        );
        assert_eq!(rx.try_recv().ok().as_deref(), Some("callback"));
        assert!(hub.lock().shutting_down && hub.lock().clients.is_empty());
        assert!(client.removed.load(Ordering::Relaxed));
        assert_eq!(*client.kick.lock().unwrap(), Some(Kick::Drop));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!queued_ran.load(Ordering::SeqCst), "the queued one ran");
    }

    #[test]
    fn viewer_errors_carry_the_go_record_and_text() {
        use publish::ViewersError;
        let fetch = ViewersError::ChannelFetch("not found".into());
        assert_eq!(fetch.message(), "allowedViewers channel fetch failed");
        assert_eq!(fetch.text(), "not found");
        let resolve = ViewersError::Resolve("failed to get roles for users: boom".into());
        assert_eq!(resolve.message(), "bulk permission resolve failed");
        assert_eq!(resolve.text(), "failed to get roles for users: boom");
    }

    #[tokio::test]
    async fn channel_readers_reports_an_unreachable_database_as_the_channel_fetch() {
        // Nothing listens on port 1: the acquire fails and the error text is
        // kept (it used to be dropped), under GetByID's wrap.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        match publish::channel_readers(&pool, "ch").await {
            Err(publish::ViewersError::ChannelFetch(text)) => {
                assert!(
                    text.starts_with("failed to get channel by id: ") && text.len() > 29,
                    "{text}"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn frames_marshal_like_ws_event() {
        assert_eq!(
            Frame {
                op: "heartbeat_ack",
                ..Frame::default()
            }
            .to_json(),
            r#"{"op":"heartbeat_ack"}"#
        );
        assert_eq!(
            Frame {
                dm_sequence: 7,
                event_id: "12",
                channel_sequence: 3,
                op: "message_create",
                data: r#"{"a":1}"#,
                seq: 9,
                server_id: "s<1>",
                ..Frame::default()
            }
            .to_json(),
            r#"{"dm_sequence":"7","event_id":"12","channel_sequence":3,"op":"message_create","d":{"a":1},"seq":9,"server_id":"s\u003c1\u003e"}"#
        );
    }

    #[test]
    fn member_redaction() {
        assert_eq!(
            redact_member_json(
                r##"{"id":"u","bio":"x","roles":[],"pronouns":null,"accent_color":"#fff"}"##
            ),
            r#"{"id":"u","bio":null,"roles":[],"pronouns":null,"accent_color":null,"profile_fields_redacted":true}"#
        );
    }

    #[test]
    fn aggregate_takes_the_most_active_status() {
        let mut st = State::default();
        for (i, s) in ["dnd", "idle"].iter().enumerate() {
            let (c, _rx) = Client::new("u".into(), String::new(), false);
            st.clients.entry("u".into()).or_default().insert(
                i as u64,
                Slot {
                    client: c,
                    server_ids: vec![],
                    pref_status: String::new(),
                    status: s.to_string(),
                },
            );
        }
        assert_eq!(st.aggregate("u"), "idle");
        assert_eq!(st.aggregate("nobody"), "offline");
    }

    #[test]
    fn full_buffers_drop_the_connection_and_bots_only_read() {
        let (c, mut rx) = Client::new("u".into(), String::new(), false);
        let frame: Arc<str> = "x".into();
        for _ in 0..SEND_BUFFER {
            deliver(&c, "message_create", &frame);
        }
        assert!(c.kick.lock().unwrap().is_none());
        deliver(&c, "message_create", &frame);
        assert_eq!(*c.kick.lock().unwrap(), Some(Kick::Drop));
        assert!(rx.try_recv().is_ok());

        let (bot, mut rx) = Client::new("b".into(), String::new(), true);
        deliver(&bot, "presence_update", &frame);
        assert!(rx.try_recv().is_err());
        deliver(&bot, "typing_start", &frame);
        assert!(rx.try_recv().is_ok());
    }
}
