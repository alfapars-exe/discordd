//! The RTC engine: server-sdk-go v2.19.0's `RTCEngine` in its two
//! peer-connection mode (plan-v2 §8.1-8.4), as far as the join needs it.
//!
//! - [`ConnectionManager`]: connection_manager.go's states and connection
//!   plans.
//! - [`Signal`]: signaltransport_websocket.go, one WebSocket and one
//!   reader that handles every message in turn, on its own task, as Go's
//!   readWorker does.
//! - [`Engine::join`] (engine.go:207-345): dial, first message, then the
//!   primary connection's ICE state within what is left of the 10 s
//!   connect timeout; validate's text when the dial failed.
//! - the message handlers (signalhandler.go:52-125, engine.go:1461-1665):
//!   subscriber-primary negotiation, trickle both ways, Leave, token
//!   refresh. What the room above acts on goes to [`EngineEvents`].
//!
//! The SDK has no ping: the client never sends one, and ignores the
//! server's ping interval and timeout (nothing in the SDK reads them).
//!
//! - [`Engine::publish_track`] (localparticipant.go:59-222): the one track,
//!   and its binding when an answer accepts it.
//! - [`ReadyGate`]: kept up to date here, where each of its three
//!   conditions changes.
//! - what the server says of our own track (room.go:1144-1149, 1276-1314):
//!   its mutes, the resync of a mute flag that differs, and
//!   TrackUnpublished ([`Engine::unpublish_track`]).
//!
//! - recovery (engine.go:841-1043): [`recover`] is the worker's loop;
//!   [`Engine::resume_connection`] keeps both connections and restarts
//!   their ICE, [`Engine::restart_connection`] joins again, and
//!   OnRestarted publishes the track on the new publisher.
//!
//! webrtc-rs alone: the task that drives a connection can end by itself (an
//! error it cannot go on from). Nothing reports that and the last ICE state
//! stays, so the end of a data channel's events is taken for it, and a full
//! reconnect asked for ([`Engine::keep_channel`]).
//!
//! Vectors: the `cm` lines of tests/lk_engine_go_vectors.txt, made by the
//! SDK's own connectionManager, and tests/lk_recovery_go_vectors.txt, by its
//! recovery worker.

use super::super::service::CallerCtx;
use super::pc::{PcEvents, PcParams, PcTransport, RegistryHook};
use super::proto::{
    self, CandidateInit, ClientConfiguration, IceServer, JoinResponse, LeaveRequest,
    ParticipantInfo, ReconnectResponse, RegionInfo, Response, SessionDescription, TrackInfo,
    TrickleRequest,
};
use super::pump::ReadyGate;
use super::remotes::Remotes;
use super::track::MusicTrack;
use super::{logs, url, validate, ws};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};
use tokio::time::Instant;
use webrtc::data_channel::{DataChannel, RTCDataChannelInit};
use webrtc::media_stream::track_remote::TrackRemote;
use webrtc::peer_connection::{
    RTCConfiguration, RTCConfigurationBuilder, RTCIceConnectionState, RTCIceServer,
    RTCIceTransportPolicy, RTCPeerConnectionState, RTCSessionDescription,
};
use webrtc::rtp_transceiver::RtpSender;

/// ErrConnectionTimeout (errors.go).
pub const ERR_CONNECTION_TIMEOUT: &str = "could not connect after timeout";
/// ErrNoPeerConnection, ErrTrackPublishTimeout (errors.go).
pub const ERR_NO_PEER_CONNECTION: &str = "peer connection not established";
pub const ERR_TRACK_PUBLISH_TIMEOUT: &str = "timed out publishing track";
/// ErrCannotFindTrack (errors.go).
const ERR_CANNOT_FIND_TRACK: &str = "could not find the track";
/// trackPublishTimeout (localparticipant.go).
const TRACK_PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after Close the socket stays open for the server's answer to
/// our Leave. In Go nothing waits for it, but closing the two pion
/// connections first takes 2.5-4 ms, in which a near server's Leave (2 ms)
/// is read and OnDisconnected reported; ours close in less. Not longer
/// than Go's: the bot recovers itself on an OnDisconnected it did not
/// expect (music_bot_pipeline.go:60-71).
const LEAVE_ANSWER: Duration = Duration::from_millis(4);
/// cOriginalRegion.
pub const ORIGINAL_REGION: &str = "__original__";
/// livekit.DisconnectReason SIGNAL_CLOSE: what the engine reports when it
/// gives recovery up (engine.go:922).
pub const SIGNAL_CLOSE: i32 = 9;

/// maxReconnectCount, initialReconnectInterval, maxReconnectInterval
/// (engine.go:94-96).
const MAX_RECONNECT_COUNT: u32 = 10;
const INITIAL_RECONNECT_INTERVAL: Duration = Duration::from_millis(300);
const MAX_RECONNECT_INTERVAL: Duration = Duration::from_secs(60);
/// ErrInvalidMessageType (signalling/errors.go).
const ERR_INVALID_MESSAGE_TYPE: &str = "invalid message type";

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----------------------------------------------------- connection manager

/// connectionManagerState.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Initial,
    Connected,
    Resuming,
    Reconnecting,
    /// Terminal.
    Closed,
}

impl State {
    /// connectionManagerState.String.
    fn name(self) -> &'static str {
        match self {
            State::Initial => "INITIAL",
            State::Connected => "CONNECTED",
            State::Resuming => "RESUMING",
            State::Reconnecting => "RECONNECTING",
            State::Closed => "CLOSED",
        }
    }
}

/// Room.ConnectionState (room.go:534-549).
#[allow(dead_code)] // tests: Go's three states; the gate reads `State` itself
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomState {
    Disconnected,
    Connected,
    Reconnecting,
}

/// One entry of a connection plan (connectionAttemptParams).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// The join runs under the caller's context; a resume or a reconnect
    /// under context.Background().
    pub under_caller: bool,
    pub backoff_wait: Duration,
    pub region: RegionInfo,
    pub token: String,
}

struct ManagerInner {
    url: String,
    token: String,
    state: State,
    /// RegionSettings: None is Go's nil, Some(empty) a message without
    /// regions.
    region_settings: Option<Vec<RegionInfo>>,
    connected_region: Option<RegionInfo>,
    /// A recovery worker is running.
    recovering: bool,
}

impl ManagerInner {
    /// updateState (:373-387). The regions are logged through the
    /// protocol's Proto wrapper, of which stdr writes `{}`.
    fn update_state(&mut self, state: State) {
        if self.state == state {
            return;
        }
        logs::info(
            "connection manager state change",
            &[
                ("old", &logs::q(self.state.name())),
                ("new", &logs::q(state.name())),
                ("regionSettings", logs::EMPTY),
                ("connectedRegion", logs::EMPTY),
            ],
        );
        self.state = state;
    }

    /// setResumingLocked (connection_manager.go:221-247).
    fn set_resuming(&mut self, regions: Option<Vec<RegionInfo>>) {
        match self.state {
            State::Resuming => {
                if regions.is_some() {
                    self.region_settings = regions;
                }
            }
            State::Connected => {
                self.region_settings = regions;
                self.update_state(State::Resuming);
            }
            State::Closed | State::Reconnecting | State::Initial => {}
        }
    }

    /// setReconnectingLocked (:256-287).
    fn set_reconnecting(&mut self, regions: Option<Vec<RegionInfo>>) {
        match self.state {
            State::Closed | State::Initial => {}
            State::Reconnecting if regions.is_none() => {}
            _ => {
                self.region_settings = regions;
                self.update_state(State::Reconnecting);
            }
        }
    }

    fn needs_recovery(&self) -> bool {
        matches!(self.state, State::Resuming | State::Reconnecting)
    }
}

/// connectionManager (connection_manager.go:101-395), without the region
/// provider of LiveKit Cloud (plan-v2 §20 item 9).
///
/// The gate's `room_connected` follows the state under the same lock, so it
/// is never behind it.
pub struct ConnectionManager(StdMutex<ManagerInner>, Arc<ReadyGate>);

impl ConnectionManager {
    pub fn new(url: &str, token: &str, gate: Arc<ReadyGate>) -> ConnectionManager {
        let inner = ManagerInner {
            url: url.to_string(),
            token: token.to_string(),
            state: State::Initial,
            region_settings: None,
            connected_region: None,
            recovering: false,
        };
        ConnectionManager(StdMutex::new(inner), gate)
    }

    /// Called with the lock held, after every change of the state.
    fn publish_state(&self, m: &ManagerInner) {
        self.1
            .room_connected
            .store(m.state == State::Connected, Ordering::SeqCst);
    }

    pub fn state(&self) -> State {
        lock(&self.0).state
    }

    #[allow(dead_code)] // tests: Go's three states; the gate reads `State` itself
    pub fn room_state(&self) -> RoomState {
        match self.state() {
            State::Initial | State::Closed => RoomState::Disconnected,
            State::Resuming | State::Reconnecting => RoomState::Reconnecting,
            State::Connected => RoomState::Connected,
        }
    }

    pub fn set_token(&self, token: &str) {
        lock(&self.0).token = token.to_string();
    }

    /// setConnected (:175-196).
    pub fn set_connected(&self, region: &RegionInfo) {
        let mut m = lock(&self.0);
        if m.state == State::Closed {
            return;
        }
        m.region_settings = None;
        m.connected_region = Some(region.clone());
        m.update_state(State::Connected);
        self.publish_state(&m);
    }

    /// setResumed (:198-219): nothing unless still Resuming.
    pub fn set_resumed(&self, region: &RegionInfo) {
        let mut m = lock(&self.0);
        if m.state != State::Resuming {
            return;
        }
        m.region_settings = None;
        m.connected_region = Some(region.clone());
        m.update_state(State::Connected);
        self.publish_state(&m);
    }

    pub fn set_reconnecting(&self, regions: Option<Vec<RegionInfo>>) {
        let mut m = lock(&self.0);
        m.set_reconnecting(regions);
        self.publish_state(&m);
    }

    pub fn is_reconnecting(&self) -> bool {
        self.state() == State::Reconnecting
    }

    /// requestRecovery (:303-321): true when the caller has to start the
    /// worker.
    pub fn request_recovery(&self, full: bool, regions: Option<Vec<RegionInfo>>) -> bool {
        let mut m = lock(&self.0);
        if full {
            m.set_reconnecting(regions);
        } else {
            m.set_resuming(regions);
        }
        self.publish_state(&m);
        if !m.needs_recovery() || m.recovering {
            return false;
        }
        m.recovering = true;
        true
    }

    /// recoveryWorkerShouldContinue (:323-338).
    pub fn recovery_worker_should_continue(&self) -> bool {
        let mut m = lock(&self.0);
        if m.needs_recovery() {
            return true;
        }
        m.recovering = false;
        false
    }

    pub fn stop_recovery_worker(&self) {
        lock(&self.0).recovering = false;
    }

    pub fn is_recovering(&self) -> bool {
        lock(&self.0).recovering
    }

    pub fn set_closed(&self) {
        let mut m = lock(&self.0);
        m.region_settings = None;
        m.update_state(State::Closed);
        self.publish_state(&m);
    }

    /// getConnectionPlan (:397-440 and the three planners).
    pub fn plan(&self) -> Result<Vec<Attempt>, String> {
        let m = lock(&self.0);
        if m.url.is_empty() {
            return Err(validate::ERR_ORIGINAL_URL_NOT_SET.to_string());
        }
        let mut regions = match m.state {
            State::Initial => Vec::new(),
            State::Resuming | State::Reconnecting => match &m.region_settings {
                Some(r) => {
                    if m.state == State::Resuming
                        && let (Some(first), Some(connected)) = (r.first(), &m.connected_region)
                        && first.url != connected.url
                    {
                        logs::info(
                            "first region in settings does not match connected region for resume",
                            &[
                                ("firstRegion", logs::EMPTY),
                                ("connectedRegion", logs::EMPTY),
                            ],
                        );
                    }
                    r.clone()
                }
                None => m.connected_region.iter().cloned().collect(),
            },
            State::Connected | State::Closed => return Err("invalid state".to_string()),
        };
        regions.push(RegionInfo {
            region: ORIGINAL_REGION.to_string(),
            url: m.url.clone(),
            distance: -1,
        });
        Ok(build_plan(m.state == State::Initial, regions, &m.token))
    }
}

/// buildConnectionPlan: one attempt a region name, 100 ms doubling to 6.4 s
/// between them.
fn build_plan(under_caller: bool, regions: Vec<RegionInfo>, token: &str) -> Vec<Attempt> {
    let mut plan: Vec<Attempt> = Vec::new();
    for region in regions {
        if plan.iter().any(|a| a.region.region == region.region) {
            continue;
        }
        let backoff_wait = match plan.len() {
            0 => Duration::ZERO,
            i => Duration::from_millis(100) * (1 << (i - 1).min(6)),
        };
        plan.push(Attempt {
            under_caller,
            backoff_wait,
            region,
            token: token.to_string(),
        });
    }
    plan
}

// ------------------------------------------------------- signal transport

#[derive(Default)]
struct SignalState {
    writer: Option<ws::Writer>,
    /// Held here from the dial until the reader starts.
    reader: Option<ws::Reader>,
    /// pendingResponse: what a resume was answered with instead of a
    /// ReconnectResponse; the reader starts with it.
    pending: Option<Response>,
    /// readerClosedCh of the running reader.
    reader_closed: Option<watch::Receiver<bool>>,
}

/// signalTransportWebSocket.
pub struct Signal {
    dialer: ws::Dialer,
    started: AtomicBool,
    state: StdMutex<SignalState>,
}

impl Signal {
    fn new(dialer: ws::Dialer) -> Signal {
        Signal {
            dialer,
            started: AtomicBool::new(false),
            state: StdMutex::new(SignalState::default()),
        }
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// SendMessage: the encoded SignalRequest in one binary message.
    pub async fn send(&self, msg: &[u8]) -> Result<(), String> {
        let writer = lock(&self.state).writer.clone();
        match writer {
            Some(w) => w.write_binary(msg).await,
            None => Err("signal transport is not connected".to_string()),
        }
    }

    /// Close: the connection, then the reader's end if it runs.
    pub async fn close(&self) {
        let started = self.is_started();
        let (writer, closed) = {
            let s = lock(&self.state);
            (s.writer.clone(), s.reader_closed.clone())
        };
        if let Some(w) = writer {
            w.close().await;
        }
        if started && let Some(mut c) = closed {
            let _ = c.wait_for(|c| *c).await;
        }
    }

    /// connect (signaltransport_websocket.go:172-241): the dial under the
    /// context, then the first message under no deadline at all.
    async fn connect(
        &self,
        ctx: &CallerCtx,
        url: &str,
        token: &str,
    ) -> Result<Option<Response>, String> {
        let started = Instant::now();
        let conn = tokio::select! {
            c = self.dialer.dial(url, token, ctx.deadline) => c,
            e = ctx.done() => Err(ws::DialError::from(e.to_string())),
        };
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                let took = logs::q(&crate::duration::format_go(started.elapsed()));
                let status = e.status.map(|s| s.to_string());
                let body = logs::q(&crate::gojson::go_lossy(&e.body));
                let mut kv = vec![("duration", took.as_str())];
                if let Some(s) = &status {
                    kv.extend([("status", s.as_str()), ("response", body.as_str())]);
                }
                logs::error("error establishing signal connection", &e.text, &kv);
                return Err(e.text);
            }
        };
        self.close().await;
        let mut reader = conn.reader;
        lock(&self.state).writer = Some(conn.writer);
        let first = read_response(&mut reader).await.map_err(|e| e.text)?;
        lock(&self.state).reader = Some(reader);
        Ok(first)
    }
}

/// readResponse: None for a message that is neither text nor binary.
async fn read_response(reader: &mut ws::Reader) -> Result<Option<Response>, ReadFailed> {
    let (op, payload) = reader.read_message().await.map_err(|e| ReadFailed {
        quiet: e.ignored(),
        text: e.text(),
    })?;
    ws::decode(op, &payload)
        .map(Some)
        .map_err(|text| ReadFailed { quiet: false, text })
}

struct ReadFailed {
    /// isIgnoredWebsocketError: an ordinary end.
    quiet: bool,
    text: String,
}

// ----------------------------------------------------------------- engine

/// ConnectParams, the ones the bot sets, and what tests put in their place.
#[derive(Clone)]
pub struct ConnectParams {
    /// WithConnectTimeout(10 s) (services/music_bot_pipeline.go:78).
    pub connect_timeout: Duration,
    pub dialer: ws::Dialer,
    pub extra_interceptors: Option<RegistryHook>,
}

impl Default for ConnectParams {
    fn default() -> ConnectParams {
        ConnectParams {
            connect_timeout: Duration::from_secs(10),
            dialer: ws::Dialer::default(),
            extra_interceptors: None,
        }
    }
}

/// engineHandler: what the engine tells the room. Called on the signal
/// reader's task (messages) or a connection's driver (tracks), in the
/// order things happen; none may wait on the engine.
pub trait EngineEvents: Send + Sync + 'static {
    /// OnRoomJoined.
    fn on_room_joined(&self, _join: &JoinResponse) {}
    /// OnRestarted, after OnRoomJoined of a full reconnect.
    fn on_restarted(&self, _join: &JoinResponse) {}
    /// OnDisconnected, with the DisconnectReason. The engine closes itself
    /// right after (Room.OnDisconnected's cleanup, room.go:1063-1072).
    fn on_disconnected(&self, reason: i32);
    /// Every other message, for the room's own state (participant updates,
    /// mutes, unpublished tracks, room updates), after the engine has acted
    /// on what it says of our own track.
    fn on_message(&self, _message: &Response) {}
    /// OnMediaTrack: a remote track of the subscriber connection.
    fn on_media_track(&self, _track: Arc<dyn TrackRemote>) {}
    /// PeerConnection.OnConnectionStateChange.
    fn on_connection_state(&self, _target: u64, _state: RTCPeerConnectionState) {}
}

#[derive(Default)]
struct Pcs {
    publisher: Option<Arc<PcTransport>>,
    subscriber: Option<Arc<PcTransport>>,
    subscriber_primary: bool,
}

/// The error of a failed join: its text, and what errors.Is says of it.
pub type JoinError = validate::ValidateError;

fn plain(text: impl Into<String>) -> JoinError {
    JoinError {
        text: text.into(),
        deadline: false,
        canceled: false,
    }
}

fn ctx_error(e: super::pump::CtxErr) -> JoinError {
    use super::pump::CtxErr;
    JoinError {
        text: e.to_string(),
        deadline: e == CtxErr::DeadlineExceeded,
        canceled: e == CtxErr::Canceled,
    }
}

/// A data channel: its connection's target, its label.
pub type Channel = (u64, String, Arc<dyn DataChannel>);

/// A track-published listener's message.
pub type Published = Option<TrackInfo>;

pub struct Engine {
    params: ConnectParams,
    events: Arc<dyn EngineEvents>,
    manager: ConnectionManager,
    signal: Signal,
    /// pclock.
    pcs: Mutex<Pcs>,
    /// `_lossy` and `_reliable`, the publisher's and the subscriber's.
    channels: StdMutex<Vec<Channel>>,
    remotes: StdMutex<Remotes>,
    track_published: StdMutex<HashMap<String, oneshot::Sender<Published>>>,
    /// Set when the publisher sends its first offer (engine.go:510-519),
    /// not when a track is published.
    has_publish: AtomicBool,
    /// Our Leave went out; the server's was read.
    leave_sent: AtomicBool,
    leave_read: Notify,
    closed: AtomicBool,
    gate: Arc<ReadyGate>,
    /// Which pair of connections is the current one (the publisher is made
    /// first and let go of first): a closed one's late states do not count.
    publisher_generation: StdMutex<u64>,
    /// The last pair a connection of which stopped by itself. A stop during
    /// a join finds nothing to recover; `connected` looks here.
    stopped_generation: StdMutex<Option<u64>>,
    /// The published track and its sender on the current publisher.
    local: StdMutex<Option<LocalTrack>>,
    /// LocalParticipant's publication, which outlives a publisher
    /// connection: PublishTrack makes it, TrackUnpublished removes it.
    publication: StdMutex<Option<Publication>>,
    /// Our own participant's sid and identity, as last told.
    own: StdMutex<(String, String)>,
}

struct LocalTrack {
    track: Arc<MusicTrack>,
    sender: Arc<dyn RtpSender>,
}

/// LocalTrackPublication, as far as the server's messages reach it.
struct Publication {
    sid: String,
    muted: bool,
    /// As the server published it; its mutes are not written into it.
    info: Option<TrackInfo>,
    track: Arc<MusicTrack>,
}

impl Engine {
    pub fn new(
        url: &str,
        token: &str,
        params: ConnectParams,
        events: Arc<dyn EngineEvents>,
    ) -> Arc<Engine> {
        let gate = Arc::new(ReadyGate::default());
        Arc::new(Engine {
            manager: ConnectionManager::new(url, token, gate.clone()),
            signal: Signal::new(params.dialer.clone()),
            params,
            events,
            pcs: Mutex::new(Pcs::default()),
            channels: StdMutex::new(Vec::new()),
            remotes: StdMutex::default(),
            track_published: StdMutex::new(HashMap::new()),
            leave_sent: AtomicBool::new(false),
            leave_read: Notify::new(),
            has_publish: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            gate,
            publisher_generation: StdMutex::new(0),
            stopped_generation: StdMutex::new(None),
            local: StdMutex::new(None),
            publication: StdMutex::new(None),
            own: StdMutex::default(),
        })
    }

    /// The three conditions of Go's `ready` (music_bot_pipeline.go:689-700).
    pub fn gate(&self) -> &Arc<ReadyGate> {
        &self.gate
    }

    #[allow(dead_code)] // tests and examples/lk-join.rs
    pub fn signal(&self) -> &Signal {
        &self.signal
    }

    pub async fn publisher(&self) -> Option<Arc<PcTransport>> {
        self.pcs.lock().await.publisher.clone()
    }

    pub async fn subscriber(&self) -> Option<Arc<PcTransport>> {
        self.pcs.lock().await.subscriber.clone()
    }

    #[allow(dead_code)] // tests and examples/lk-join.rs
    pub fn has_publish(&self) -> bool {
        self.has_publish.load(Ordering::SeqCst)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// RegisterTrackPublishedListener: the TrackPublished of `cid`.
    pub fn register_track_published(&self, cid: &str) -> oneshot::Receiver<Published> {
        let (tx, rx) = oneshot::channel();
        lock(&self.track_published).insert(cid.to_string(), tx);
        rx
    }

    pub fn unregister_track_published(&self, cid: &str) {
        lock(&self.track_published).remove(cid);
    }

    /// PublishTrack (localparticipant.go:59-222) for the music track: the
    /// sender and its codec preferences, the listener, AddTrackRequest, the
    /// offer (20 ms later, or after the outstanding one is answered), then
    /// at most 10 s for TrackPublishedResponse. It does not observe the
    /// caller's context, nor does Go's.
    pub async fn publish_track(&self, track: &Arc<MusicTrack>) -> Result<TrackInfo, String> {
        let transport = self.publisher().await.ok_or(ERR_NO_PEER_CONNECTION)?;
        let sender = transport.add_audio_track(track.local()).await?;
        // The sender has its context and its RTCP stream from here on.
        track.start();
        *lock(&self.local) = Some(LocalTrack {
            track: track.clone(),
            sender,
        });
        let published = self.register_track_published(track.cid());
        let request = proto::add_track(&proto::AddTrackRequest::music(track.cid()));
        if let Err(e) = self.signal.send(&request).await {
            self.unregister_track_published(track.cid());
            return Err(e);
        }
        transport.negotiate();
        let answer = tokio::time::timeout(TRACK_PUBLISH_TIMEOUT, published).await;
        self.unregister_track_published(track.cid());
        match answer {
            Ok(Ok(info)) => {
                let published = info.clone();
                let info = info.unwrap_or_default();
                *lock(&self.publication) = Some(Publication {
                    sid: info.sid.clone(),
                    muted: info.muted,
                    info: published,
                    track: track.clone(),
                });
                logs::info(
                    "published track",
                    &[
                        ("name", &logs::q("music")),
                        ("source", &logs::q("MICROPHONE")),
                        ("trackID", &logs::q(&info.sid)),
                    ],
                );
                Ok(info)
            }
            // The sender of the listener is dropped with the engine only.
            Ok(Err(_)) | Err(_) => Err(ERR_TRACK_PUBLISH_TIMEOUT.to_string()),
        }
    }

    /// republishTracks (localparticipant.go:562-593): the publication goes
    /// first, so one that fails is not tried again by a later reconnect.
    async fn republish_track(&self) {
        let Some(p) = lock(&self.publication).take() else {
            return;
        };
        if let Err(e) = self.publish_track(&p.track).await {
            logs::info(
                "could not republish track",
                &[("track", &logs::q(&p.sid)), ("error", &logs::q(&e))],
            );
        }
    }

    /// OnTrackRemoteMuted (room.go:1299-1307): only the flag. Sending goes
    /// on, in Go as well.
    fn track_remote_muted(&self, sid: &str, muted: bool) {
        if let Some(p) = lock(&self.publication).as_mut()
            && p.sid == sid
        {
            p.muted = muted;
        }
    }

    /// OnParticipantUpdate (room.go:1143-1187).
    async fn participants_updated(&self, list: &[ParticipantInfo]) {
        for p in list {
            let ours = {
                let own = lock(&self.own);
                p.sid == own.0 || p.identity == own.1
            };
            if ours {
                self.own_updated(p).await;
            } else {
                lock(&self.remotes).update(p);
            }
        }
    }

    /// LocalParticipant.updateInfo (localparticipant.go:748-761): a track
    /// the server has with another mute flag than ours is told ours. Go
    /// does it for an outdated update too.
    async fn own_updated(&self, info: &ParticipantInfo) {
        *lock(&self.own) = (info.sid.clone(), info.identity.clone());
        for t in &info.tracks {
            let muted = match lock(&self.publication).as_ref() {
                Some(p) if p.sid == t.sid => p.muted,
                _ => continue,
            };
            if muted != t.muted {
                let _ = self.signal.send(&proto::mute(&t.sid, muted)).await;
            }
        }
    }

    /// UnpublishTrack (localparticipant.go:675-705), which only the
    /// server's TrackUnpublished calls: the sender is removed, which
    /// unbinds the track, then a new offer goes out whatever came of that,
    /// and the track ends. Nothing publishes it again: the gate stays shut
    /// and the stall watchdog ends the song.
    async fn unpublish_track(&self, sid: &str) -> Result<(), String> {
        let publication = {
            let mut p = lock(&self.publication);
            if !p.as_ref().is_some_and(|p| p.sid == sid) {
                return Err(ERR_CANNOT_FIND_TRACK.to_string());
            }
            p.take()
        };
        let transport = self.publisher().await.ok_or(ERR_NO_PEER_CONNECTION)?;
        let local = lock(&self.local).take();
        self.gate.bound.store(false, Ordering::SeqCst);
        let removed = match &local {
            Some(l) => transport.remove_track(&l.sender).await,
            None => Ok(()),
        };
        transport.negotiate();
        if let Some(p) = publication {
            p.track.close();
        }
        logs::info(
            "unpublished track",
            &[("name", &logs::q("music")), ("trackID", &logs::q(sid))],
        );
        removed
    }

    /// What pion does inside SetRemoteDescription(answer) for a sender that
    /// was negotiated and has not sent (peerconnection.go:1399-1407,
    /// 1923-1934; rtpsender.go:301-375), the only place LocalTrack.Bind runs.
    /// webrtc-rs reports nothing of the kind, so the applied answer decides:
    /// the track's own section has to be in it and accepted. An answer to
    /// the earlier offer without the track does not have it, even if the
    /// next offer has given the transceiver its mid by now.
    async fn bind_local(&self, transport: &PcTransport, answer: &str) {
        let Some((track, sender)) = lock(&self.local)
            .as_ref()
            .map(|l| (l.track.clone(), l.sender.clone()))
        else {
            return;
        };
        if self.gate.bound.load(Ordering::SeqCst) {
            return;
        }
        let mut mid = None;
        for t in transport.pc().get_transceivers().await {
            if matches!(t.sender().await, Ok(Some(s)) if s.id() == sender.id()) {
                mid = t.mid().await.ok().flatten();
            }
        }
        if !mid.is_some_and(|m| accepts(answer, &m)) {
            return;
        }
        let Ok(parameters) = sender.get_parameters().await else {
            return;
        };
        let opus = parameters
            .rtp_parameters
            .codecs
            .iter()
            .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case("audio/opus"));
        match opus {
            Some(c) => track.bind(c.payload_type, &self.gate),
            // pion's Bind fails, and SetRemoteDescription with it; the track
            // stays unbound.
            None => logs::error(
                "could not set remote description",
                "unable to start track, codec is not supported by remote",
                &[],
            ),
        }
    }

    /// The publisher is gone: pion's PeerConnection.Close stops the senders,
    /// which unbinds the track (rtpsender.go:404-440).
    fn publisher_gone(&self) {
        let mut generation = lock(&self.publisher_generation);
        *generation += 1;
        self.gate.publisher_connected.store(false, Ordering::SeqCst);
        self.gate.bound.store(false, Ordering::SeqCst);
        *lock(&self.local) = None;
    }

    /// IsConnected (engine.go:390-401).
    pub async fn is_connected(&self) -> bool {
        let pcs = self.pcs.lock().await;
        match (&pcs.publisher, &pcs.subscriber) {
            (Some(p), Some(s)) => {
                if pcs.subscriber_primary {
                    s.is_connected()
                } else {
                    p.is_connected()
                }
            }
            _ => false,
        }
    }

    /// waitUntilConnected (engine.go:1674-1696): at once, then every 10 ms.
    pub async fn wait_until_connected(&self, timeout: Duration) -> Result<(), String> {
        if self.is_connected().await {
            return Ok(());
        }
        let end = tokio::time::sleep(timeout);
        tokio::pin!(end);
        loop {
            tokio::select! {
                _ = &mut end => return Err(ERR_CONNECTION_TIMEOUT.to_string()),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {
                    if self.is_connected().await {
                        return Ok(());
                    }
                }
            }
        }
    }

    fn attempting(&self, msg: &str) {
        logs::info(
            msg,
            &[
                ("attempt", logs::EMPTY),
                ("connParams", &conn_params(self.params.connect_timeout)),
            ],
        );
    }

    /// The Infow after a failed step of an attempt.
    fn attempt_failed(&self, msg: &str, err: &str, timeout: Option<Duration>) {
        let (err, params) = (logs::q(err), conn_params(self.params.connect_timeout));
        let timeout = timeout.map(|t| logs::q(&crate::duration::format_go(t)));
        let mut kv = vec![
            ("error", err.as_str()),
            ("attempt", logs::EMPTY),
            ("connParams", params.as_str()),
        ];
        if let Some(t) = &timeout {
            kv.push(("timeout", t));
        }
        logs::info(msg, &kv);
    }

    /// join (engine.go:207-345).
    pub async fn join(self: &Arc<Self>, ctx: &CallerCtx) -> Result<(), JoinError> {
        let plan = self.manager.plan().map_err(|e| {
            logs::error("could not get connection plan to join", &e, &[]);
            plain(e)
        })?;
        let mut report: Option<JoinError> = None;
        for attempt in plan {
            self.attempting("attempting join plan");
            let background = CallerCtx::default();
            let ctx = if attempt.under_caller {
                ctx
            } else {
                &background
            };
            if !attempt.backoff_wait.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(attempt.backoff_wait) => {}
                    e = ctx.done() => return Err(ctx_error(e)),
                }
            }
            if let Some(e) = ctx.err() {
                return Err(ctx_error(e));
            }
            // context.WithTimeout(attempt.ctx, connectTimeout).
            let own = Instant::now() + self.params.connect_timeout;
            let deadline = ctx.deadline.map_or(own, |d| d.min(own));
            let join_ctx = CallerCtx {
                cancel: ctx.cancel.clone(),
                deadline: Some(deadline),
            };
            if let Err(e) = self.signal_join(&join_ctx, &attempt).await {
                self.attempt_failed("signal transport join failed", &e, None);
                let v = validate::validate(attempt.region.url.clone(), attempt.token.clone()).await;
                if let Err(e) = &v {
                    self.attempt_failed("signal transport validate failed", &e.text, None);
                }
                report = Some(validate::attempt_error(v));
                self.cleanup_connection().await;
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(e) = self.wait_until_connected(left).await {
                self.cleanup_connection().await;
                self.attempt_failed(
                    "waiting for connection establishment failed",
                    &e,
                    Some(left),
                );
                report = Some(plain(e));
                continue;
            }
            self.connected(&attempt.region);
            return Ok(());
        }
        Err(report.unwrap_or_else(|| plain(validate::ERR_CANNOT_CONNECT_SIGNAL)))
    }

    /// SignalTransport.Reconnect (signaltransport_websocket.go:111-161): the
    /// new connection is dialled before the old one is closed. A server that
    /// does not answer with a ReconnectResponse has resumed all the same,
    /// unless it says Leave.
    async fn signal_reconnect(
        self: &Arc<Self>,
        ctx: &CallerCtx,
        attempt: &Attempt,
    ) -> Result<(), String> {
        let sid = lock(&self.own).0.clone();
        let target = url::resume_url(&attempt.region.url, &sid)?;
        let first = self.signal.connect(ctx, &target, &attempt.token).await?;
        lock(&self.signal.state).pending = None;
        match first {
            None => Err(ERR_INVALID_MESSAGE_TYPE.to_string()),
            Some(r @ Response::Reconnect(_)) => self.handle_message(r).await,
            Some(Response::Leave(l)) => {
                let reason = l.reason_name();
                self.on_leave(l);
                Err(format!("reconnect received leave, reason: {reason}"))
            }
            Some(other) => {
                lock(&self.signal.state).pending = Some(other);
                Ok(())
            }
        }
    }

    /// SignalTransport.Join: connect, then the first message, whatever it
    /// is, through the ordinary handler.
    async fn signal_join(
        self: &Arc<Self>,
        ctx: &CallerCtx,
        attempt: &Attempt,
    ) -> Result<(), String> {
        if attempt.region.url.is_empty() {
            return Err(url::ERR_URL_NOT_PROVIDED.to_string());
        }
        let target = url::join_url(&attempt.region.url)?;
        match self.signal.connect(ctx, &target, &attempt.token).await? {
            Some(m) => self.handle_message(m).await,
            None => Ok(()),
        }
    }

    /// Start: the read worker, unless it runs.
    fn start_signal(self: &Arc<Self>) {
        if self.signal.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let (closed_tx, closed_rx) = watch::channel(false);
        let reader = {
            let mut s = lock(&self.signal.state);
            s.reader_closed = Some(closed_rx);
            s.reader.take()
        };
        let pending = lock(&self.signal.state).pending.take();
        let e = self.clone();
        tokio::spawn(async move { e.read_worker(reader, pending, closed_tx).await });
    }

    /// readWorker (signaltransport_websocket.go:247-277).
    async fn read_worker(
        self: Arc<Self>,
        reader: Option<ws::Reader>,
        pending: Option<Response>,
        closed: watch::Sender<bool>,
    ) {
        if let Some(m) = pending {
            let _ = self.handle_message(m).await;
        }
        if let Some(mut reader) = reader {
            loop {
                match read_response(&mut reader).await {
                    Ok(Some(m)) => {
                        let _ = self.handle_message(m).await;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        if !e.quiet {
                            logs::info(
                                "error while reading from signal client",
                                &[("error", &logs::q(&e.text))],
                            );
                        }
                        break;
                    }
                }
            }
        }
        self.signal.started.store(false, Ordering::SeqCst);
        lock(&self.signal.state).writer = None;
        let _ = closed.send(true);
        // OnTransportClose.
        self.handle_disconnect(false, None);
    }

    /// SignalHandler.HandleMessage (signalhandler.go:52-125). Only a bad
    /// trickle is an error; OnJoinResponse's own error is dropped there.
    async fn handle_message(self: &Arc<Self>, message: Response) -> Result<(), String> {
        match message {
            Response::Join(j) => self.on_join_response(j).await,
            Response::Reconnect(r) => self.on_reconnect_response(&r).await,
            Response::Answer(sd) => self.on_answer(sd).await,
            Response::Offer(sd) => self.on_offer(sd).await,
            Response::Trickle(t) => {
                let init = CandidateInit::parse(&t.candidate_init).inspect_err(|e| {
                    logs::info(
                        "could not unmarshal ICE candidate",
                        &[("error", &logs::q(e))],
                    );
                })?;
                self.on_trickle(init, t.target).await;
            }
            Response::TrackPublished(cid, track) => {
                // Go's listener channel stays registered until the
                // publisher unregisters it; it reads one message.
                if let Some(tx) = lock(&self.track_published).remove(&cid) {
                    let _ = tx.send(track);
                }
            }
            Response::Leave(l) => self.on_leave(l),
            Response::RefreshToken(t) => self.manager.set_token(&t),
            other => {
                match &other {
                    Response::Update(list) => self.participants_updated(list).await,
                    Response::Mute(sid, muted) => self.track_remote_muted(sid, *muted),
                    Response::TrackUnpublished(sid) => {
                        if let Err(e) = self.unpublish_track(sid).await {
                            logs::error(
                                "could not unpublish track",
                                &e,
                                &[("trackID", &logs::q(sid))],
                            );
                        }
                    }
                    Response::RoomMoved(m) => {
                        let name = m.room.as_ref().map_or("", |r| r.name.as_str());
                        logs::info("room moved", &[("newRoom", &logs::q(name))]);
                        self.manager.set_token(&m.token);
                        lock(&self.remotes).clear();
                        if let Some(p) = &m.participant {
                            self.participants_updated(std::slice::from_ref(p)).await;
                        }
                        self.participants_updated(&m.other_participants).await;
                    }
                    _ => {}
                }
                self.events.on_message(&other);
            }
        }
        Ok(())
    }

    /// OnJoinResponse (engine.go:1466-1511).
    async fn on_join_response(self: &Arc<Self>, join: JoinResponse) {
        let restarting = self.manager.is_reconnecting();
        if let Err(e) = self.configure(&join).await {
            logs::info("could not configure", &[("error", &logs::q(&e))]);
            return;
        }
        if let Some(p) = &join.participant {
            self.own_updated(p).await;
        }
        for p in &join.other_participants {
            lock(&self.remotes).update(p);
        }
        self.events.on_room_joined(&join);
        self.start_signal();
        if (!join.subscriber_primary || join.fast_publish)
            && let Some(p) = self.publisher().await
        {
            p.negotiate();
        }
        if restarting {
            // OnRestarted (room.go:1085-1108) goes over the participants
            // once more and publishes the track, while the join waits: the
            // reader already runs.
            if let Some(p) = &join.participant {
                self.own_updated(p).await;
            }
            self.participants_updated(&join.other_participants).await;
            self.republish_track().await;
            self.events.on_restarted(&join);
        }
    }

    /// configure (engine.go:424-464).
    async fn configure(self: &Arc<Self>, join: &JoinResponse) -> Result<(), String> {
        let configuration =
            rtc_configuration(&join.ice_servers, join.client_configuration.as_ref());
        let mut pcs = self.pcs.lock().await;
        pcs.subscriber_primary = join.subscriber_primary;
        match &pcs.publisher {
            // setConfiguration drops the error.
            Some(p) => drop(p.set_configuration(configuration.clone()).await),
            None => {
                let p = self
                    .create_transport(proto::PUBLISHER, configuration.clone())
                    .await?;
                pcs.publisher = Some(p.clone());
                self.create_data_channels(&p).await?;
            }
        }
        match &pcs.subscriber {
            Some(s) => drop(s.set_configuration(configuration).await),
            None => {
                pcs.subscriber = Some(
                    self.create_transport(proto::SUBSCRIBER, configuration)
                        .await?,
                );
            }
        }
        Ok(())
    }

    /// createPublisherPCLocked / createSubscriberPCLocked (engine.go:
    /// 466-541, 565-633): the transport, its candidates and its offers or
    /// answers.
    async fn create_transport(
        self: &Arc<Self>,
        target: u64,
        configuration: RTCConfiguration,
    ) -> Result<Arc<PcTransport>, String> {
        let (candidates, mut rx) = mpsc::unbounded_channel::<CandidateInit>();
        let generation = {
            let mut g = lock(&self.publisher_generation);
            if target == proto::PUBLISHER {
                *g += 1;
            }
            *g
        };
        let t = PcTransport::new(PcParams {
            configuration,
            // The SDK gives a round trip to its NACK generator only;
            // webrtc-rs' generator has no such input.
            on_rtt: Arc::new(|_| {}),
            extra_interceptors: self.params.extra_interceptors.clone(),
            transport: target_name(target),
            events: Arc::new(Callbacks {
                engine: Arc::downgrade(self),
                target,
                generation,
                candidates,
            }),
        })
        .await?;
        // The candidates leave in the order they were gathered; the task
        // ends with the transport, which owns the sender.
        let engine = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(init) = rx.recv().await {
                let Some(e) = engine.upgrade() else { return };
                let msg = proto::trickle(&TrickleRequest {
                    candidate_init: init.to_json(),
                    target,
                    final_: false,
                });
                if let Err(err) = e.signal.send(&msg).await {
                    logs::error(
                        "could not send ICE candidate",
                        &err,
                        &[("transport", &logs::q(target_name(target)))],
                    );
                }
            }
        });
        let engine = Arc::downgrade(self);
        if target == proto::PUBLISHER {
            t.on_offer(Box::new(move |sd| {
                let engine = engine.clone();
                Box::pin(async move {
                    let Some(e) = engine.upgrade() else { return };
                    e.has_publish.store(true, Ordering::SeqCst);
                    let msg = proto::offer(&description("offer", sd.sdp));
                    if let Err(err) = e.signal.send(&msg).await {
                        logs::error("could not send offer for publisher pc", &err, &[]);
                    }
                })
            }));
        } else {
            let sub = Arc::downgrade(&t);
            t.on_remote_description_settled(Box::new(move || {
                let (engine, sub) = (engine.clone(), sub.clone());
                Box::pin(async move {
                    let (Some(e), Some(t)) = (engine.upgrade(), sub.upgrade()) else {
                        return Ok(());
                    };
                    let answer = t.create_answer().await?;
                    let msg = proto::answer(&description("answer", answer.sdp));
                    if let Err(err) = e.signal.send(&msg).await {
                        logs::error("could not send answer for subscriber pc", &err, &[]);
                    }
                    Ok(())
                })
            }));
        }
        Ok(t)
    }

    /// `_lossy`, then `_reliable` (engine.go:543-562).
    async fn create_data_channels(self: &Arc<Self>, publisher: &PcTransport) -> Result<(), String> {
        let generation = *lock(&self.publisher_generation);
        for (label, init) in [
            (
                "_lossy",
                RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(1),
                    ..Default::default()
                },
            ),
            (
                "_reliable",
                RTCDataChannelInit {
                    ordered: true,
                    ..Default::default()
                },
            ),
        ] {
            let dc = publisher
                .pc()
                .create_data_channel(label, Some(init))
                .await
                .map_err(|e| e.to_string())?;
            self.keep_channel(proto::PUBLISHER, generation, label.to_string(), dc);
        }
        Ok(())
    }

    /// Keeps a data channel (SyncState lists them) and reads it empty: the
    /// bot acts on no data packet. Its events end with the task that drives
    /// the connection. If we have not closed that connection, it is dead and
    /// says so nowhere else; pion has no such task to lose.
    fn keep_channel(
        self: &Arc<Self>,
        target: u64,
        generation: u64,
        label: String,
        dc: Arc<dyn DataChannel>,
    ) {
        {
            let current = lock(&self.publisher_generation);
            if *current != generation {
                return;
            }
            lock(&self.channels).push((target, label, dc.clone()));
        }
        let engine = Arc::downgrade(self);
        tokio::spawn(async move {
            while dc.poll().await.is_some() {}
            let Some(e) = engine.upgrade() else { return };
            e.connection_stopped(target, generation);
        });
    }

    fn connection_stopped(self: &Arc<Self>, target: u64, generation: u64) {
        {
            let current = lock(&self.publisher_generation);
            if *current != generation || self.is_closed() {
                return;
            }
            *lock(&self.stopped_generation) = Some(generation);
        }
        // webrtc-rs only: Go has no line, as it has no such task.
        crate::logx::Rec::warn(
            "service.musicbot",
            "a peer connection has stopped, reconnecting",
        )
        .str("transport", target_name(target))
        .log();
        self.handle_disconnect(true, None);
    }

    /// The end of a join. A connection that stopped while the join ran has
    /// to be replaced all the same: nothing else would say so again.
    fn connected(self: &Arc<Self>, region: &RegionInfo) {
        self.manager.set_connected(region);
        let current = *lock(&self.publisher_generation);
        if *lock(&self.stopped_generation) == Some(current) {
            self.handle_disconnect(true, None);
        }
    }

    /// The data channels: (target, label, channel).
    #[allow(dead_code)] // examples/lk-join.rs
    pub fn data_channels(&self) -> Vec<Channel> {
        lock(&self.channels).clone()
    }

    /// OnReconnectResponse (engine.go:1513-1535).
    async fn on_reconnect_response(&self, r: &ReconnectResponse) {
        let c = rtc_configuration(&r.ice_servers, r.client_configuration.as_ref());
        let pcs = self.pcs.lock().await;
        if let Some(p) = &pcs.publisher
            && let Err(e) = p.set_configuration(c.clone()).await
        {
            logs::error("could not set rtc configuration for publisher", &e, &[]);
            return;
        }
        if let Some(s) = &pcs.subscriber
            && let Err(e) = s.set_configuration(c).await
        {
            logs::error("could not set rtc configuration for subscriber", &e, &[]);
        }
    }

    /// OnAnswer (engine.go:1537-1548).
    async fn on_answer(&self, sd: SessionDescription) {
        if self.is_closed() {
            return;
        }
        if let Some(p) = self.publisher().await {
            let sdp = sd.sdp.clone();
            if apply(&p, sd).await {
                self.bind_local(&p, &sdp).await;
            }
        }
    }

    /// OnOffer (engine.go:1550-1561): the answer goes out inside
    /// SetRemoteDescription.
    async fn on_offer(&self, sd: SessionDescription) {
        if self.is_closed() {
            return;
        }
        if let Some(s) = self.subscriber().await {
            apply(&s, sd).await;
        }
    }

    /// OnTrickle (engine.go:1563-1585).
    async fn on_trickle(&self, init: CandidateInit, target: u64) {
        if self.is_closed() {
            return;
        }
        let transport = match target {
            proto::PUBLISHER => self.publisher().await,
            proto::SUBSCRIBER => self.subscriber().await,
            _ => None,
        };
        if let Some(t) = transport
            && let Err(e) = t.add_ice_candidate(init).await
        {
            logs::error("could not add ICE candidate", &e, &[]);
        }
    }

    /// OnLeave (engine.go:1626-1648).
    fn on_leave(self: &Arc<Self>, l: LeaveRequest) {
        self.leave_read.notify_one();
        if l.action as u64 != proto::DISCONNECT {
            logs::info("received leave request", &[("leave", logs::EMPTY)]);
        }
        match l.action as u64 {
            proto::DISCONNECT => {
                self.close();
                logs::info(
                    "server initiated leave",
                    &[("reason", &logs::q(&l.reason_name()))],
                );
                self.disconnected(l.reason);
            }
            proto::RECONNECT => self.handle_disconnect(true, l.regions),
            proto::RESUME => self.handle_disconnect(false, l.regions),
            _ => {}
        }
    }

    /// OnDisconnected, and the cleanup Room.OnDisconnected ends with.
    fn disconnected(self: &Arc<Self>, reason: i32) {
        self.events.on_disconnected(reason);
        self.close();
    }

    /// handleDisconnect (engine.go:841-924): nothing during the first join
    /// (the state is Initial) or once closed.
    fn handle_disconnect(self: &Arc<Self>, full: bool, regions: Option<Vec<RegionInfo>>) {
        if self.is_closed() || !self.manager.request_recovery(full, regions) {
            return;
        }
        let e = self.clone();
        tokio::spawn(async move { e.recovery_worker().await });
    }

    async fn recovery_worker(self: Arc<Self>) {
        if recover(&self).await {
            return;
        }
        // gave up (or closed): the slot is free before the report, so a
        // later disconnect can start another worker.
        self.manager.stop_recovery_worker();
        self.disconnected(SIGNAL_CLOSE);
    }

    /// resumeConnection (engine.go:926-1029).
    async fn resume_connection(self: &Arc<Self>) -> Result<(), String> {
        let mut report = None;
        let plan = self.manager.plan().inspect_err(|e| {
            logs::error("could not get connection plan to resume connection", e, &[]);
        })?;
        for attempt in plan {
            self.attempting("attempting resume plan");
            tokio::time::sleep(attempt.backoff_wait).await;
            let deadline = Instant::now() + self.params.connect_timeout;
            let ctx = CallerCtx {
                deadline: Some(deadline),
                ..CallerCtx::default()
            };
            if let Err(e) = self.signal_reconnect(&ctx, &attempt).await {
                self.attempt_failed("signal transport resume failed", &e, None);
                let v = validate::validate(attempt.region.url.clone(), attempt.token.clone()).await;
                if let Err(e) = &v {
                    self.attempt_failed("signal transport validate failed", &e.text, None);
                }
                report = Some(validate::attempt_error(v).text);
                continue;
            }
            self.start_signal();
            let publisher = {
                let pcs = self.pcs.lock().await;
                let offers = !pcs.subscriber_primary || self.has_publish();
                pcs.publisher.clone().filter(|_| offers)
            };
            if let Some(p) = publisher {
                p.create_and_send_offer(true).await?;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            self.wait_until_connected(left).await.inspect_err(|e| {
                self.attempt_failed(
                    "waiting for connection establishment failed in resume",
                    e,
                    Some(left),
                );
            })?;
            // Nothing if a full reconnect was asked for meanwhile.
            self.manager.set_resumed(&attempt.region);
            self.send_sync_state().await;
            return Ok(());
        }
        Err(report.unwrap_or_else(|| validate::ERR_CANNOT_CONNECT_SIGNAL.to_string()))
    }

    /// restartConnection (engine.go:1040-1043).
    async fn restart_connection(self: &Arc<Self>) -> Result<(), String> {
        self.cleanup_connection().await;
        self.join(&CallerCtx::default()).await.map_err(|e| e.text)
    }

    /// sendSyncState (room.go:707-782), after a resume.
    async fn send_sync_state(&self) {
        let Some(s) = self.subscriber().await else {
            return;
        };
        let (Some(offer), Some(answer)) = (
            s.pc().remote_description().await,
            s.pc().local_description().await,
        ) else {
            return;
        };
        let publisher = match self.publisher().await {
            Some(p) => p.channel_ids().await,
            None => Vec::new(),
        };
        let subscriber = s.channel_ids().await;
        let mut data_channels = Vec::new();
        for (target, ids) in [
            (proto::PUBLISHER, publisher),
            (proto::SUBSCRIBER, subscriber),
        ] {
            for label in ["_reliable", "_lossy"] {
                if let Some((_, id)) = ids.iter().rfind(|(l, _)| l == label) {
                    data_channels.push(proto::DataChannelInfo {
                        label: label.to_string(),
                        id: u32::from(*id),
                        target,
                    });
                }
            }
        }
        let publish_tracks = lock(&self.publication)
            .iter()
            .map(|p| (p.track.cid().to_string(), p.info.clone()))
            .collect();
        let state = proto::SyncState {
            offer: Some(description(&offer.sdp_type.to_string(), offer.sdp)),
            answer: Some(description(&answer.sdp_type.to_string(), answer.sdp)),
            subscription: Some(proto::UpdateSubscription {
                track_sids: lock(&self.remotes).unsubscribed(),
                subscribe: false,
            }),
            publish_tracks,
            data_channels,
            track_sids_disabled: Vec::new(),
        };
        // Room.sendSyncState drops the engine's error, and so does its caller.
        if let Ok(m) = proto::sync_state(&state) {
            let _ = self.signal.send(&m).await;
        }
    }

    /// SendLeaveWithReason.
    pub async fn send_leave(&self, reason: u64) -> Result<(), String> {
        self.signal.send(&proto::leave(reason)).await
    }

    /// cleanupConnection (engine.go:1031-1038).
    async fn cleanup_connection(&self) {
        if self.signal.is_started() {
            let _ = self.send_leave(proto::UNKNOWN_REASON).await;
        }
        self.signal.close().await;
        self.close_peer_connections().await;
    }

    /// closePeerConnections (engine.go:670-692).
    async fn close_peer_connections(&self) {
        let mut pcs = self.pcs.lock().await;
        if let Some(p) = pcs.publisher.take() {
            self.publisher_gone();
            p.close().await;
        }
        self.has_publish.store(false, Ordering::SeqCst);
        if let Some(s) = pcs.subscriber.take() {
            s.close().await;
        }
        lock(&self.channels).clear();
    }

    /// Room.Disconnect (room.go:522-532): Leave CLIENT_INITIATED, then
    /// Close.
    pub async fn disconnect(self: &Arc<Self>) {
        let sent = self.send_leave(proto::CLIENT_INITIATED).await.is_ok();
        self.leave_sent.store(sent, Ordering::SeqCst);
        self.close();
    }

    /// Close (engine.go:355-389): once; the connections are shut down on a
    /// task of their own, after a running recovery worker has ended.
    pub fn close(self: &Arc<Self>) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.manager.set_closed();
        let answer_by = Instant::now() + LEAVE_ANSWER;
        let e = self.clone();
        tokio::spawn(async move {
            while e.manager.is_recovering() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Go leaves the closed transports in place; a transport still
            // held here would keep its Arc only.
            if let Some(p) = e.publisher().await {
                e.publisher_gone();
                p.close().await;
            }
            if let Some(s) = e.subscriber().await {
                s.close().await;
            }
            if e.leave_sent.load(Ordering::SeqCst) && e.signal.is_started() {
                let _ = tokio::time::timeout_at(answer_by, e.leave_read.notified()).await;
            }
            e.signal.close().await;
        });
    }
}

/// What the recovery worker does with an engine; the tests script it.
trait Recovery {
    fn closed(&self) -> bool;
    fn reconnecting(&self) -> bool;
    /// OnRestarting. OnResuming has nothing to do.
    fn restarting(&self);
    fn resume(&self) -> impl Future<Output = Result<(), String>> + Send;
    fn restart(&self) -> impl Future<Output = Result<(), String>> + Send;
    fn should_continue(&self) -> bool;
    /// setReconnecting(nil).
    fn escalate(&self);
}

impl Recovery for Arc<Engine> {
    fn closed(&self) -> bool {
        self.is_closed()
    }
    fn reconnecting(&self) -> bool {
        self.manager.is_reconnecting()
    }
    fn restarting(&self) {
        lock(&self.remotes).clear();
    }
    fn resume(&self) -> impl Future<Output = Result<(), String>> + Send {
        self.resume_connection()
    }
    fn restart(&self) -> impl Future<Output = Result<(), String>> + Send {
        self.restart_connection()
    }
    fn should_continue(&self) -> bool {
        self.manager.recovery_worker_should_continue()
    }
    fn escalate(&self) {
        self.manager.set_reconnecting(None);
    }
}

/// The worker's loop (engine.go:867-917): true when the connection is back,
/// false when it gave up or the engine was closed. Go's `reconnectCount = 0;
/// continue` still runs the loop's increment, so what follows an escalation
/// or a success that a new disconnect overtook starts at 1: OnRestarting is
/// not called, and one try less is left. The sleep does not end with Close.
async fn recover(e: &impl Recovery) -> bool {
    let mut count = 0;
    while count < MAX_RECONNECT_COUNT && !e.closed() {
        if e.reconnecting() {
            if count == 0 {
                e.restarting();
            }
            logs::info(
                "restarting connection...",
                &[("reconnectCount", &count.to_string())],
            );
            match e.restart().await {
                Ok(()) if e.should_continue() => {
                    count = 1;
                    continue;
                }
                Ok(()) => return true,
                Err(err) => logs::error("restart connection failed", &err, &[]),
            }
        } else {
            logs::info(
                "resuming connection...",
                &[("reconnectCount", &count.to_string())],
            );
            match e.resume().await {
                Ok(()) if !e.should_continue() => return true,
                Ok(()) => {}
                Err(err) => {
                    logs::error("resume connection failed", &err, &[]);
                    e.escalate();
                }
            }
            count = 1;
            continue;
        }
        let delay = INITIAL_RECONNECT_INTERVAL * (count * count);
        if delay > MAX_RECONNECT_INTERVAL {
            break;
        }
        if count < MAX_RECONNECT_COUNT - 1 {
            logs::info(
                "reconnecting...",
                &[
                    ("reconnectCount", &count.to_string()),
                    ("delay", &logs::q(&crate::duration::format_go(delay))),
                ],
            );
            tokio::time::sleep(delay).await;
        }
        count += 1;
    }
    false
}

/// Whether `mid`'s section of an answer accepts what we send: a port, and a
/// direction that receives.
fn accepts(answer: &str, mid: &str) -> bool {
    let mut port = false;
    let mut found = false;
    let mut receives = true;
    for l in answer.lines().map(str::trim_end) {
        if let Some(m) = l.strip_prefix("m=") {
            if found {
                break;
            }
            port = m.split(' ').nth(1).is_some_and(|p| p != "0");
            receives = true;
        } else if let Some(m) = l.strip_prefix("a=mid:") {
            found = m == mid;
        } else if l == "a=inactive" || l == "a=sendonly" {
            receives = false;
        }
    }
    found && port && receives
}

/// SetRemoteDescription; an error is logged and dropped, as Go does. True
/// when the description was applied.
async fn apply(t: &Arc<PcTransport>, sd: SessionDescription) -> bool {
    let parsed = match sd.kind.as_str() {
        "offer" => RTCSessionDescription::offer(sd.sdp),
        "answer" => RTCSessionDescription::answer(sd.sdp),
        other => {
            // pion refuses the type inside SetRemoteDescription.
            logs::error(
                "could not set remote description",
                &format!("unexpected session description type {other:?}"),
                &[],
            );
            return false;
        }
    };
    let r = match parsed {
        Ok(p) => t.set_remote_description(p).await,
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = &r {
        logs::error("could not set remote description", e, &[]);
    }
    r.is_ok()
}

/// The connParams of every line about an attempt, as stdr writes the bot's:
/// ConnectParams' exported fields.
fn conn_params(timeout: Duration) -> String {
    let timeout = crate::duration::format_go(timeout);
    format!(
        "{{\"AutoSubscribe\"=true \"Reconnect\"=false \"DisableRegionDiscovery\"=false \
         \"ConnectTimeout\"={} \"RetransmitBufferSize\"=0 \"Metadata\"=\"\" \
         \"Attributes\"={{}} \"Pacer\"=null \"Interceptors\"=[] \
         \"IncludeDefaultInterceptors\"=false \"ICETransportPolicy\"=\"all\" \
         \"DisableTURN\"=false \"IPv6Only\"=false \"DTLSEllipticCurves\"=[] \
         \"DataEncryptionKeyProvider\"=null \"UseSinglePeerConnection\"=false \
         \"Codecs\"=[] \"Logger\"=null}}",
        logs::q(&timeout)
    )
}

/// livekit.SignalTarget.String.
fn target_name(target: u64) -> &'static str {
    if target == proto::PUBLISHER {
        "PUBLISHER"
    } else {
        "SUBSCRIBER"
    }
}

/// ToProtoSessionDescription(sd, 0, nil).
fn description(kind: &str, sdp: String) -> SessionDescription {
    SessionDescription {
        kind: kind.to_string(),
        sdp,
        id: 0,
    }
}

/// makeRTCConfiguration (engine.go:1062-1080).
fn rtc_configuration(
    servers: &[IceServer],
    client: Option<&ClientConfiguration>,
) -> RTCConfiguration {
    let servers = servers
        .iter()
        .map(|s| RTCIceServer {
            urls: s.urls.clone(),
            username: s.username.clone(),
            credential: s.credential.clone(),
        })
        .collect();
    let mut b = RTCConfigurationBuilder::new().with_ice_servers(servers);
    if client.is_some_and(|c| c.force_relay as u64 == proto::ENABLED) {
        b = b.with_ice_transport_policy(RTCIceTransportPolicy::Relay);
    }
    b.build()
}

/// A connection's callbacks (engine.go:480-508, 594-633).
struct Callbacks {
    engine: Weak<Engine>,
    target: u64,
    /// The pair's number (Engine::publisher_generation).
    generation: u64,
    candidates: mpsc::UnboundedSender<CandidateInit>,
}

impl PcEvents for Callbacks {
    fn on_candidate(&self, init: CandidateInit) {
        let _ = self.candidates.send(init);
    }

    /// handleICEConnectionStateChange (engine.go:635-668). A connection we
    /// have let go of has no say (pion reports nothing after its Close).
    fn on_ice_state(&self, state: RTCIceConnectionState) {
        if state == RTCIceConnectionState::Failed
            && let Some(e) = self.engine.upgrade()
            && *lock(&e.publisher_generation) == self.generation
        {
            e.handle_disconnect(false, None);
        }
    }

    fn on_connection_state(&self, state: RTCPeerConnectionState) {
        if let Some(e) = self.engine.upgrade() {
            if self.target == proto::PUBLISHER {
                let current = lock(&e.publisher_generation);
                if *current == self.generation {
                    let connected = state == RTCPeerConnectionState::Connected;
                    e.gate
                        .publisher_connected
                        .store(connected, Ordering::SeqCst);
                }
            }
            e.events.on_connection_state(self.target, state);
        }
    }

    /// The gate shuts with the restart itself; the state's next Connected
    /// opens it.
    fn on_ice_restart(&self, path: bool) {
        if self.target == proto::PUBLISHER
            && let Some(e) = self.engine.upgrade()
        {
            let current = lock(&e.publisher_generation);
            if *current == self.generation {
                e.gate.publisher_connected.store(path, Ordering::SeqCst);
            }
        }
    }

    fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let Some(e) = self.engine.upgrade() else {
            return;
        };
        e.events.on_media_track(track.clone());
        let generation = self.generation;
        tokio::spawn(async move {
            let (stream, id) = (track.stream_id().await, track.track_id().await);
            let current = lock(&e.publisher_generation);
            if *current == generation {
                lock(&e.remotes).media(&stream, &id);
            }
        });
    }

    fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let Some(e) = self.engine.upgrade() else {
            return;
        };
        let (target, generation) = (self.target, self.generation);
        tokio::spawn(async move {
            let label = dc.label().await.unwrap_or_default();
            if label == "_reliable" || label == "_lossy" {
                e.keep_channel(target, generation, label, dc);
            } else {
                while dc.poll().await.is_some() {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    //! U9, the connection manager's half: every operation in every state,
    //! against the SDK's connectionManager.

    use super::*;
    use std::sync::atomic::AtomicUsize;

    const VECTORS: &str = include_str!("../../../tests/lk_engine_go_vectors.txt");
    const URL: &str = "ws://127.0.0.1:7880";

    fn state(n: &str) -> State {
        match n {
            "0" => State::Initial,
            "1" => State::Connected,
            "2" => State::Resuming,
            "3" => State::Reconnecting,
            "4" => State::Closed,
            other => panic!("state {other}"),
        }
    }

    fn regions() -> Option<Vec<RegionInfo>> {
        Some(vec![region("r1", "https://r1.example")])
    }

    fn region(name: &str, url: &str) -> RegionInfo {
        RegionInfo {
            region: name.to_string(),
            url: url.to_string(),
            distance: 0,
        }
    }

    fn go_plan(plan: Result<Vec<Attempt>, String>) -> String {
        match plan {
            Err(e) => format!("err:{e}"),
            Ok(p) => p
                .iter()
                .map(|a| {
                    let wait = match a.backoff_wait.as_millis() {
                        0 => "0s".to_string(),
                        ms => format!("{ms}ms"),
                    };
                    // The generator's caller context is Background itself.
                    format!(
                        "{}|{}|background|false|{wait}",
                        a.region.region, a.region.url
                    )
                })
                .collect::<Vec<_>>()
                .join(","),
        }
    }

    /// Written by server-sdk-go v2.19.0 for a join with the bot's options.
    #[test]
    fn conn_params_look_like_gos() {
        assert_eq!(
            conn_params(Duration::from_secs(5)),
            r#"{"AutoSubscribe"=true "Reconnect"=false "DisableRegionDiscovery"=false "ConnectTimeout"="5s" "RetransmitBufferSize"=0 "Metadata"="" "Attributes"={} "Pacer"=null "Interceptors"=[] "IncludeDefaultInterceptors"=false "ICETransportPolicy"="all" "DisableTURN"=false "IPv6Only"=false "DTLSEllipticCurves"=[] "DataEncryptionKeyProvider"=null "UseSinglePeerConnection"=false "Codecs"=[] "Logger"=null}"#
        );
    }

    #[test]
    fn connection_manager_matches_go() {
        let mut n = 0;
        for line in VECTORS.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f[0] != "cm" {
                continue;
            }
            n += 1;
            let m = ConnectionManager::new(URL, "tok", Arc::default());
            {
                let mut i = lock(&m.0);
                i.state = state(f[1]);
                i.recovering = f[2] == "1";
                i.region_settings = if f[3] == "1" { regions() } else { None };
            }
            let original = region(ORIGINAL_REGION, URL);
            let none = "-".to_string();
            let got = match f[4] {
                "reconnect" => m.request_recovery(true, None).to_string(),
                "reconnect+regions" => m.request_recovery(true, regions()).to_string(),
                "resume" => m.request_recovery(false, None).to_string(),
                "resume+regions" => m.request_recovery(false, regions()).to_string(),
                "setReconnecting" => {
                    m.set_reconnecting(None);
                    none
                }
                "setConnected" => {
                    m.set_connected(&original);
                    none
                }
                "setResumed" => {
                    m.set_resumed(&original);
                    none
                }
                "setClosed" => {
                    m.set_closed();
                    none
                }
                "shouldContinue" => m.recovery_worker_should_continue().to_string(),
                "stopRecovery" => {
                    m.stop_recovery_worker();
                    none
                }
                "isReconnecting" => m.is_reconnecting().to_string(),
                "isRecovering" => m.is_recovering().to_string(),
                "roomState" => format!("{:?}", m.room_state()).to_lowercase(),
                "plan" => {
                    let p = m.plan();
                    if let Ok(p) = &p {
                        // Only the first join runs under the caller.
                        assert!(p.iter().all(|a| a.under_caller == (f[1] == "0")), "{line}");
                        assert!(p.iter().all(|a| a.token == "tok"));
                    }
                    go_plan(p)
                }
                other => panic!("op {other}"),
            };
            assert_eq!(got, f[5], "{line}");
            let connected = m.1.room_connected.load(Ordering::SeqCst);
            let i = lock(&m.0);
            // The gate follows every operation that can change the state.
            let changes = ["re", "setC", "setR"].iter().any(|p| f[4].starts_with(p))
                && !(f[1] == "4" || f[4] == "setResumed" && f[1] != "2");
            if changes && f[4] != "roomState" {
                assert_eq!(connected, f[6] == "1", "{line}");
            }
            assert_eq!(i.state, state(f[6]), "{line}");
            assert_eq!(i.recovering, f[7] == "1", "{line}");
            assert_eq!(i.region_settings.is_some(), f[8] == "1", "{line}");
        }
        assert_eq!(n, 280);
    }

    /// An engine for the recovery worker that does what a script says, on
    /// the real connection manager: tools/lk-engine-vectors_lksdk.go's
    /// zzWorker.
    struct Script {
        manager: ConnectionManager,
        closed: AtomicBool,
        words: StdMutex<std::vec::IntoIter<&'static str>>,
        events: StdMutex<(Instant, Vec<String>)>,
    }

    impl Script {
        fn note(&self, what: &str) {
            let mut e = lock(&self.events);
            let ms = e.0.elapsed().as_millis();
            e.0 = Instant::now();
            e.1.push(format!("{what}+{ms}"));
            assert!(e.1.len() < 30, "the worker does not end: {:?}", e.1);
        }
        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            self.manager.set_closed();
        }
        fn disconnected(&self) {
            self.note("disconnected");
            self.close();
        }
        /// A dial: whether it succeeds, and what a disconnect that comes
        /// right after its success asks for.
        fn dial(&self, kind: &str) -> Result<Option<bool>, String> {
            self.note(kind);
            let word = lock(&self.words).next().unwrap_or("fail");
            match word {
                "ok" => return Ok(None),
                "ok/full" => return Ok(Some(true)),
                "ok/resume" => return Ok(Some(false)),
                "full" => assert!(!self.manager.request_recovery(true, None)),
                "close" => self.close(),
                "leave" => {
                    self.close();
                    self.disconnected();
                }
                _ => {}
            }
            Err(word.to_string())
        }
    }

    impl Recovery for Script {
        fn closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
        fn reconnecting(&self) -> bool {
            self.manager.is_reconnecting()
        }
        fn restarting(&self) {
            self.note("restarting");
        }
        async fn resume(&self) -> Result<(), String> {
            let after = self.dial("resume")?;
            self.manager.set_resumed(&region(ORIGINAL_REGION, URL));
            self.note("resumed");
            if let Some(full) = after {
                // The worker that runs takes it.
                assert!(!self.manager.request_recovery(full, None));
            }
            Ok(())
        }
        async fn restart(&self) -> Result<(), String> {
            let after = self.dial("join")?;
            self.manager.set_connected(&region(ORIGINAL_REGION, URL));
            if let Some(full) = after {
                assert!(!self.manager.request_recovery(full, None));
            }
            Ok(())
        }
        fn should_continue(&self) -> bool {
            self.manager.recovery_worker_should_continue()
        }
        fn escalate(&self) {
            self.manager.set_reconnecting(None);
        }
    }

    /// The worker's loop against the SDK's (engine.go:867-924): the dials,
    /// the waits between them and the callbacks. OnResuming is not one of
    /// ours.
    #[tokio::test(start_paused = true)]
    async fn the_recovery_worker_matches_go() {
        // From the source alone (engine.go:878-884): the SDK calls nobody
        // between the end of a join and the question whether to go on.
        const OVERTAKEN: &str = "rec\tfull ok/full fail ok\trestarting+0 join+0 join+0 join+300";
        let mut n = 0;
        let vectors = include_str!("../../../tests/lk_recovery_go_vectors.txt").lines();
        for line in vectors.chain([OVERTAKEN]) {
            let f: Vec<&'static str> = line.split('\t').collect();
            let mut words = f[1].split(' ').collect::<Vec<_>>().into_iter();
            let full = words.next() == Some("full");
            let s = Script {
                manager: ConnectionManager::new(URL, "tok", Arc::default()),
                closed: AtomicBool::new(false),
                words: StdMutex::new(words),
                events: StdMutex::new((Instant::now(), Vec::new())),
            };
            s.manager.set_connected(&region(ORIGINAL_REGION, URL));
            assert!(s.manager.request_recovery(full, None));
            if !recover(&s).await {
                s.manager.stop_recovery_worker();
                s.disconnected();
            }
            assert!(!s.manager.is_recovering(), "{line}");
            let want = f[2].strip_prefix("resuming+0 ").unwrap_or(f[2]);
            assert_eq!(lock(&s.events).1.join(" "), want, "{line}");
            n += 1;
        }
        assert_eq!(n, 17);
    }

    /// buildConnectionPlan (connection_manager.go:531-572): the backoffs,
    /// the 6.4 s cap and the first of two regions with one name.
    #[test]
    fn plan_backs_off_and_drops_repeated_regions() {
        let names = ["a", "b", "a", "c", "d", "e", "f", "g", "h", "i"];
        let r = names.iter().map(|n| region(n, "u")).collect();
        let waits: Vec<u128> = build_plan(false, r, "t")
            .iter()
            .map(|a| a.backoff_wait.as_millis())
            .collect();
        assert_eq!(waits, [0, 100, 200, 400, 800, 1600, 3200, 6400, 6400]);
        assert_eq!(
            ConnectionManager::new("", "t", Arc::default()).plan(),
            Err("original url not set".to_string())
        );
    }

    /// Which answers bind the track: its own section, with a port, received.
    #[test]
    fn the_tracks_section_of_an_answer_decides() {
        let data = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n";
        let audio = |port: &str, dir: &str| {
            format!("{data}m=audio {port} UDP/TLS/RTP/SAVPF 111\r\na={dir}\r\na=mid:1\r\n")
        };
        assert!(!accepts(data, "1"));
        assert!(accepts(&audio("9", "recvonly"), "1"));
        assert!(!accepts(&audio("0", "recvonly"), "1"));
        assert!(!accepts(&audio("9", "inactive"), "1"));
        assert!(!accepts(&audio("9", "recvonly"), "2"));
        let more = format!("{}m=audio 0 X 0\r\na=mid:2\r\n", audio("9", "recvonly"));
        assert!(accepts(&more, "1"));
        assert!(!accepts(&more, "2"));
    }

    // ------------------------------------------- a LiveKit of our own

    /// What the fake server was asked for, in order, and what it holds.
    #[derive(Default)]
    struct Fake {
        /// Answers to audio offers wait here while it is set.
        hold: AtomicBool,
        /// Audio sections are answered `inactive`.
        refuse: AtomicBool,
        /// Our Leave is answered.
        answer_leave: AtomicBool,
        requests: StdMutex<Vec<&'static str>>,
        /// The track is published muted.
        muted: AtomicBool,
        /// The offers and the mutes, as lk_room_go_vectors.txt has them.
        told: StdMutex<Vec<String>>,
        remote_tracks: Arc<AtomicUsize>,
        gone: Notify,
    }

    /// One field of a protobuf message: varint or bytes.
    fn field(mut b: &[u8], want: u64) -> Option<(u64, Vec<u8>)> {
        fn varint(b: &mut &[u8]) -> u64 {
            let (mut v, mut shift) = (0, 0);
            loop {
                let c = b[0];
                *b = &b[1..];
                v |= u64::from(c & 0x7f) << shift;
                shift += 7;
                if c < 0x80 {
                    return v;
                }
            }
        }
        while !b.is_empty() {
            let key = varint(&mut b);
            let v = varint(&mut b);
            let mut bytes = Vec::new();
            if key & 7 == 2 {
                bytes = b[..v as usize].to_vec();
                b = &b[v as usize..];
            }
            if key >> 3 == want {
                return Some((v, bytes));
            }
        }
        None
    }

    fn string(b: &[u8], n: u64) -> String {
        String::from_utf8(field(b, n).unwrap_or_default().1).unwrap()
    }

    /// "offer" without an audio section, else its direction and how many
    /// msid and ssrc lines it has (tools/lk-room-vectors.go).
    fn audio_section(sdp: &str) -> String {
        let Some((_, audio)) = sdp.split_once("m=audio") else {
            return "offer".to_string();
        };
        let audio = audio.split("\r\nm=").next().unwrap();
        let dirs = ["a=sendrecv", "a=recvonly", "a=sendonly", "a=inactive"];
        let dir = audio.lines().find(|l| dirs.contains(l)).unwrap_or("a=");
        let count = |p: &str| audio.lines().filter(|l| l.starts_with(p)).count();
        format!(
            "offer:{}:{}:{}",
            &dir[2..],
            count("a=msid:"),
            count("a=ssrc:")
        )
    }

    /// The server's end of one connection: candidates go to the client.
    struct ServerPc {
        target: &'static str,
        out: mpsc::UnboundedSender<String>,
        tracks: Arc<AtomicUsize>,
    }

    impl PcEvents for ServerPc {
        fn on_candidate(&self, init: CandidateInit) {
            let init = crate::goresp::json_string(&init.to_json());
            let _ = self.out.send(format!(
                r#"{{"trickle":{{"candidateInit":{init},"target":"{}"}}}}"#,
                self.target
            ));
        }
        fn on_ice_state(&self, _: RTCIceConnectionState) {}
        fn on_track(&self, _: Arc<dyn TrackRemote>) {
            self.tracks.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn sdp_frame(kind: &str, sdp: &str) -> String {
        let sdp = crate::goresp::json_string(sdp);
        format!(r#"{{"{kind}":{{"type":"{kind}","sdp":{sdp}}}}}"#)
    }

    const JOIN: &str = r#"{"join":{"room":{"name":"r"},"participant":{"sid":"PA_x","identity":"bot"},"subscriberPrimary":true,"fastPublish":true}}"#;

    /// Serves signal connections as LiveKit does, one after the other:
    /// Join, the subscriber's offer with a data channel (unless `silent`),
    /// answers, trickle.
    async fn fake(silent: bool) -> (Arc<Fake>, String, mpsc::UnboundedSender<String>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", l.local_addr().unwrap());
        let f = Arc::new(Fake::default());
        let (out, frames) = mpsc::unbounded_channel::<String>();
        let (fake, tx, frames) = (f.clone(), out.clone(), Arc::new(Mutex::new(frames)));
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                let ws = tokio_tungstenite::accept_async(s).await.unwrap();
                let (mut sink, mut source) = ws.split();
                sink.send(Message::text(JOIN)).await.unwrap();
                let frames = frames.clone();
                let writer = tokio::spawn(async move {
                    let mut frames = frames.lock().await;
                    while let Some(m) = frames.recv().await {
                        if sink.send(Message::text(m)).await.is_err() {
                            return;
                        }
                    }
                });
                let pc = async |target| {
                    PcTransport::new(PcParams {
                        configuration: RTCConfigurationBuilder::new().build(),
                        on_rtt: Arc::new(|_| {}),
                        extra_interceptors: None,
                        transport: "SERVER",
                        events: Arc::new(ServerPc {
                            target,
                            out: tx.clone(),
                            tracks: fake.remote_tracks.clone(),
                        }),
                    })
                    .await
                    .unwrap()
                };
                let (publisher, subscriber) = (pc("PUBLISHER").await, pc("SUBSCRIBER").await);
                if !silent {
                    let offers = tx.clone();
                    subscriber.on_offer(Box::new(move |sd| {
                        let _ = offers.send(sdp_frame("offer", &sd.sdp));
                        Box::pin(async {})
                    }));
                    let pc = subscriber.pc();
                    pc.create_data_channel("_reliable", None).await.unwrap();
                    subscriber.create_and_send_offer(false).await.unwrap();
                }
                let say = |name| lock(&fake.requests).push(name);
                while let Some(Ok(m)) = source.next().await {
                    let Message::Binary(m) = m else { continue };
                    if let Some((_, sd)) = field(&m, 1) {
                        let audio = string(&sd, 2).contains("m=audio");
                        // Before `say`, which the tests wait for.
                        lock(&fake.told).push(audio_section(&string(&sd, 2)));
                        say(if audio { "audio-offer" } else { "offer" });
                        let sd = RTCSessionDescription::offer(string(&sd, 2)).unwrap();
                        if silent {
                            continue;
                        }
                        publisher.set_remote_description(sd).await.unwrap();
                        let mut sdp = publisher.create_answer().await.unwrap().sdp;
                        if audio && fake.refuse.load(Ordering::SeqCst) {
                            sdp = sdp.replace("a=recvonly", "a=inactive");
                        }
                        while audio && fake.hold.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        let _ = tx.send(sdp_frame("answer", &sdp));
                    } else if let Some((_, sd)) = field(&m, 2) {
                        say("answer");
                        let sd = RTCSessionDescription::answer(string(&sd, 2)).unwrap();
                        subscriber.set_remote_description(sd).await.unwrap();
                    } else if let Some((_, t)) = field(&m, 3) {
                        let init = CandidateInit::parse(&string(&t, 1)).unwrap();
                        let to = match field(&t, 2).map_or(0, |f| f.0) {
                            proto::PUBLISHER => &publisher,
                            _ => &subscriber,
                        };
                        let _ = to.add_ice_candidate(init).await;
                    } else if let Some((_, a)) = field(&m, 4) {
                        say("add-track");
                        let cid = string(&a, 1);
                        let muted = fake.muted.load(Ordering::SeqCst);
                        let _ = tx.send(format!(
                        r#"{{"trackPublished":{{"cid":"{cid}","track":{{"sid":"TR_srv","muted":{muted}}}}}}}"#
                    ));
                    } else if let Some((_, m)) = field(&m, 5) {
                        let muted = field(&m, 2).is_some_and(|f| f.0 == 1);
                        lock(&fake.told).push(format!("mute:{}:{muted}", string(&m, 1)));
                    } else if field(&m, 8).is_some() {
                        say("leave");
                        if fake.answer_leave.load(Ordering::SeqCst) {
                            // As near as LiveKit on this machine: 2 ms, which
                            // the runtime's timer is too coarse for.
                            let t = Instant::now();
                            while t.elapsed() < Duration::from_millis(2) {
                                std::hint::spin_loop();
                            }
                            let _ = tx.send(r#"{"leave":{"action":"DISCONNECT"}}"#.into());
                        }
                    }
                }
                fake.gone.notify_one();
                writer.abort();
                publisher.close().await;
                subscriber.close().await;
            }
        });
        (f, url, out)
    }

    #[derive(Default)]
    struct Room(AtomicUsize);

    impl EngineEvents for Room {
        fn on_disconnected(&self, _: i32) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn engine(url: &str, timeout: Duration) -> (Arc<Engine>, Arc<Room>) {
        let room = Arc::new(Room::default());
        let params = ConnectParams {
            connect_timeout: timeout,
            dialer: ws::Dialer {
                proxies: ws::Proxies::None,
                ..Default::default()
            },
            ..Default::default()
        };
        (Engine::new(url, "tok", params, room.clone()), room)
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn gate(e: &Engine) -> (bool, bool, bool) {
        let g = e.gate();
        (
            g.room_connected.load(Ordering::SeqCst),
            g.publisher_connected.load(Ordering::SeqCst),
            g.bound.load(Ordering::SeqCst),
        )
    }

    struct Plain;
    impl super::super::pump::FrameEncryptor for Plain {
        fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
            Ok(payload.to_vec())
        }
    }

    const TEN: Duration = Duration::from_secs(10);

    /// The gate's three conditions, each opened by what opens it in Go
    /// (music_bot_pipeline.go:689-700): the join, the publisher's
    /// connection, and the answer that takes the track; then the frames
    /// arrive. PublishTrack sends the offer itself (localparticipant.go:
    /// 59-222), and leaving shuts the gate again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publication_opens_the_gate_step_by_step() {
        use super::super::pump::{FRAME, TrackSink};
        let (f, url, _) = fake(false).await;
        f.hold.store(true, Ordering::SeqCst);
        let (e, room) = engine(&url, TEN);
        assert_eq!(gate(&e), (false, false, false));
        e.join(&CallerCtx::default()).await.unwrap();
        assert!(gate(&e).0, "the room is joined");
        until("the publisher connects", || gate(&e).1).await;
        let track = MusicTrack::new(Box::new(Plain));
        let info = e.publish_track(&track).await.unwrap();
        assert_eq!(info.sid, "TR_srv");
        until("the offer", || lock(&f.requests).contains(&"audio-offer")).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(gate(&e), (true, true, false), "no answer yet");
        assert!(!e.gate().ready());
        f.hold.store(false, Ordering::SeqCst);
        until("the binding", || gate(&e).2).await;
        assert!(e.gate().ready());
        let mut song = track.output();
        let pump = tokio::task::spawn_blocking(move || {
            for _ in 0..50 {
                song.write_sample(&[0xf8, 0xff, 0xfe], FRAME).unwrap();
                song.flush();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        until("OnTrack at the server", || {
            f.remote_tracks.load(Ordering::SeqCst) == 1
        })
        .await;
        pump.await.unwrap();
        let mut asked = lock(&f.requests).clone();
        asked.retain(|r| *r != "answer");
        assert_eq!(asked, ["offer", "add-track", "audio-offer"]);
        e.disconnect().await;
        until("the gate shuts", || gate(&e) == (false, false, false)).await;
        assert_eq!(room.0.load(Ordering::SeqCst), 0);
        track.close();
    }

    /// An ICE restart shuts the gate before it takes the path away, not when
    /// the driver reports it: a page written in between would be lost.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ice_restart_shuts_the_gate_at_once() {
        let (f, url, _) = fake(false).await;
        let (e, _room) = engine(&url, TEN);
        e.join(&CallerCtx::default()).await.unwrap();
        let track = MusicTrack::new(Box::new(Plain));
        e.publish_track(&track).await.unwrap();
        until("the gate opens", || gate(&e) == (true, true, true)).await;
        let p = e.publisher().await.unwrap();
        // No answer, so no new path, until it is allowed.
        f.hold.store(true, Ordering::SeqCst);
        // A restart during a gathering waits for its end.
        tokio::time::sleep(Duration::from_millis(500)).await;
        p.create_and_send_offer(true).await.unwrap();
        assert_eq!(gate(&e), (true, false, true));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(gate(&e), (true, false, true));
        f.hold.store(false, Ordering::SeqCst);
        until("the gate opens again", || gate(&e) == (true, true, true)).await;
        e.disconnect().await;
        track.close();
    }

    /// A connection that stops while its join still runs is replaced when the
    /// join ends; one of an earlier pair is not.
    #[tokio::test]
    async fn a_connection_that_stopped_during_the_join_is_replaced() {
        let region = RegionInfo {
            region: ORIGINAL_REGION.to_string(),
            url: "ws://127.0.0.1:1".to_string(),
            distance: -1,
        };
        for (stopped, state) in [(3, State::Reconnecting), (2, State::Connected)] {
            let (e, _room) = engine("ws://127.0.0.1:1", TEN);
            *lock(&e.publisher_generation) = stopped;
            e.connection_stopped(proto::PUBLISHER, stopped);
            assert_eq!(e.manager.state(), State::Initial);
            *lock(&e.publisher_generation) = 3;
            e.connected(&region);
            assert_eq!(e.manager.state(), state);
            e.close();
        }
    }

    /// The publisher's driver ends by itself while a song plays: webrtc-rs
    /// reports nothing, so the end of its data channels asks for a full
    /// reconnect, and the track is published again. It keeps its id and
    /// its encryptor; its SSRC is new (localparticipant.go:562-593), and
    /// its frames arrive on the new connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dead_connection_is_replaced_and_the_track_published_again() {
        use super::super::pump::{FRAME, TrackSink};
        let (f, url, _) = fake(false).await;
        let (e, room) = engine(&url, TEN);
        e.join(&CallerCtx::default()).await.unwrap();
        let track = MusicTrack::new(Box::new(Plain));
        e.publish_track(&track).await.unwrap();
        until("the gate opens", || gate(&e) == (true, true, true)).await;
        let stop = Arc::new(AtomicBool::new(false));
        let (mut song, ends) = (track.output(), stop.clone());
        let pump = std::thread::spawn(move || {
            while !ends.load(Ordering::SeqCst) {
                song.write_sample(&[0xf8, 0xff, 0xfe], FRAME).unwrap();
                song.flush();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let tracks = |n| {
            let f = f.clone();
            move || f.remote_tracks.load(Ordering::SeqCst) == n
        };
        until("the first track", tracks(1)).await;
        let (cid, ssrc) = (track.cid().to_string(), track.ssrc());

        e.publisher().await.unwrap().pc().close().await.unwrap();
        until("the second publication", || {
            lock(&f.requests)
                .iter()
                .filter(|r| **r == "add-track")
                .count()
                == 2
        })
        .await;
        until("the gate opens again", || gate(&e) == (true, true, true)).await;
        until("the second track", tracks(2)).await;
        assert_eq!(track.cid(), cid);
        assert_ne!(track.ssrc(), ssrc);
        assert_eq!(room.0.load(Ordering::SeqCst), 0, "nobody is told");
        until("the worker ends", || !e.manager.is_recovering()).await;
        stop.store(true, Ordering::SeqCst);
        pump.join().unwrap();
        // Closing them ourselves asks for nothing.
        e.close_peer_connections().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(e.publisher().await.is_none(), "nobody made another");
        e.disconnect().await;
        track.close();
    }

    /// The server's messages about our own track, frame by frame against
    /// the SDK (tools/lk-room-vectors.go): what each makes us send, and
    /// whether the track is bound, published and muted after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_servers_word_on_our_track_matches_go() {
        let vectors = include_str!("../../../tests/lk_room_go_vectors.txt");
        let mut steps = 0;
        for scenario in vectors.split("scenario\t").skip(1) {
            let mut lines = scenario.lines();
            let head: Vec<&str> = lines.next().unwrap().split('\t').collect();
            let (f, url, out) = fake(false).await;
            f.muted.store(head[1] == "true", Ordering::SeqCst);
            f.hold.store(head[2] == "true", Ordering::SeqCst);
            let (e, _) = engine(&url, TEN);
            e.join(&CallerCtx::default()).await.unwrap();
            // The join's own offer, 20 ms later: were it late and made with
            // the track, the publication would send a second one like it.
            until("the join's offer", || lock(&f.requests).contains(&"offer")).await;
            let track = MusicTrack::new(Box::new(Plain));
            e.publish_track(&track).await.unwrap();
            until("the audio offer", || {
                lock(&f.requests).contains(&"audio-offer")
            })
            .await;
            if head[2] == "false" {
                until("the binding", || gate(&e).2).await;
            }
            // As tools/lk-room-vectors.go does.
            tokio::time::sleep(Duration::from_millis(200)).await;
            lock(&f.told).clear();
            for line in lines {
                let want: Vec<&str> = line.split('\t').collect();
                match want[1] {
                    "release" => f.hold.store(false, Ordering::SeqCst),
                    frame => out.send(frame.to_string()).unwrap(),
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                let told = std::mem::take(&mut *lock(&f.told)).join(",");
                let state = lock(&e.publication)
                    .as_ref()
                    .map_or("-".to_string(), |p| p.muted.to_string());
                let got = [&told, &gate(&e).2.to_string(), &state].map(|s| s.to_string());
                assert_eq!(got, want[2..], "{}: {line}", head[0]);
                steps += 1;
            }
            // Its writer has ended with it.
            assert_eq!(track.is_closed(), scenario.contains("trackUnpublished"));
            if scenario.contains("tok2") {
                assert_eq!(lock(&e.manager.0).token, "tok2");
            }
            e.disconnect().await;
            track.close();
        }
        assert_eq!(steps, 21);
    }

    /// An answer that refuses the track binds nothing (rtpsender.go:301-375
    /// runs only for an accepted section).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_track_is_not_bound() {
        let (f, url, _) = fake(false).await;
        f.refuse.store(true, Ordering::SeqCst);
        let (e, _) = engine(&url, TEN);
        e.join(&CallerCtx::default()).await.unwrap();
        let track = MusicTrack::new(Box::new(Plain));
        e.publish_track(&track).await.unwrap();
        let p = e.publisher().await.unwrap();
        let end = Instant::now() + TEN;
        while !p
            .pc()
            .current_remote_description()
            .await
            .is_some_and(|d| d.sdp.contains("m=audio"))
        {
            assert!(Instant::now() < end, "the answer is applied");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!gate(&e).2);
        e.disconnect().await;
        track.close();
    }

    /// OnRefreshToken (engine.go: the next connection uses the new token).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refreshed_token_is_kept() {
        let (_f, url, out) = fake(false).await;
        let (e, _) = engine(&url, TEN);
        e.join(&CallerCtx::default()).await.unwrap();
        out.send(r#"{"refreshToken":"tok2"}"#.into()).unwrap();
        until("the token", || lock(&e.manager.0).token == "tok2").await;
        e.disconnect().await;
    }

    /// The server's answer to our Leave is still read ([`LEAVE_ANSWER`]) and
    /// reported; without one the socket closes all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_answer_to_our_leave_is_read() {
        let mut reported = 0;
        for i in 0..6 {
            let answers = i < 5;
            let (f, url, _) = fake(false).await;
            f.answer_leave.store(answers, Ordering::SeqCst);
            let (e, room) = engine(&url, TEN);
            e.join(&CallerCtx::default()).await.unwrap();
            e.disconnect().await;
            tokio::time::timeout(Duration::from_secs(2), f.gone.notified())
                .await
                .expect("the socket closes");
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(lock(&f.requests).contains(&"leave"));
            let n = room.0.load(Ordering::SeqCst);
            if answers {
                reported += n;
            } else {
                assert_eq!(n, 0, "nothing answered");
            }
        }
        // A race in Go as well: 22 of 24 there.
        assert!(reported >= 3, "{reported} of 5");
    }

    /// The caller's context in a join: over before it (engine.go:263-268),
    /// ended in the wait for the connection by its deadline and, which that
    /// wait does not see, by a cancel (engine.go:1674-1696).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_join_reports_the_context_like_go() {
        let (_f, url, _) = fake(true).await;
        let (e, _) = engine(&url, TEN);
        let over = CallerCtx::with_timeout(Duration::ZERO);
        let err = e.join(&over).await.unwrap_err();
        assert_eq!(
            (err.text.as_str(), err.deadline),
            ("context deadline exceeded", true)
        );
        let over = CallerCtx::default();
        over.cancel.cancel();
        let err = e.join(&over).await.unwrap_err();
        assert_eq!(
            (err.text.as_str(), err.canceled),
            ("context canceled", true)
        );

        let t = Instant::now();
        let ctx = CallerCtx::with_timeout(Duration::from_millis(600));
        let err = e.join(&ctx).await.unwrap_err();
        assert_eq!(
            (err.text.as_str(), err.deadline),
            (ERR_CONNECTION_TIMEOUT, false)
        );
        let ms = t.elapsed().as_millis();
        assert!((550..1500).contains(&ms), "{ms}");

        let (_f, url, _) = fake(true).await;
        let (e, _) = engine(&url, Duration::from_millis(900));
        let ctx = CallerCtx::default();
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.cancel();
        });
        let t = Instant::now();
        let err = e.join(&ctx).await.unwrap_err();
        assert_eq!(
            (err.text.as_str(), err.canceled),
            (ERR_CONNECTION_TIMEOUT, false)
        );
        let ms = t.elapsed().as_millis();
        assert!((850..1800).contains(&ms), "{ms}");
    }

    /// A context that ends in the dial: the error is what validate makes of
    /// the server afterwards, not the context's (engine.go:283-309).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dial_that_the_context_ends_is_validates_error() {
        // Accepts and never answers, neither the join nor validate.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept().await {
                held.push(s);
            }
        });
        let (e, _) = engine(&url, TEN);
        let t = Instant::now();
        let ctx = CallerCtx::with_timeout(Duration::from_millis(300));
        let err = e.join(&ctx).await.unwrap_err();
        println!("{err:?} after {:?}", t.elapsed());
        let os = if cfg!(windows) { "windows" } else { "linux" };
        let want = SILENT_DIAL
            .replace("os=windows", &format!("os={os}"))
            .replace("HOST", &url[5..]);
        assert_eq!(err.text, want);
    }

    /// The Go SDK's own error there (tools/lk-join-ref.go fail, with a
    /// deadline of 300 ms).
    const SILENT_DIAL: &str = r#"Get "http://HOST/rtc/validate?version=2.19.0&protocol=17&&auto_subscribe=1&sdk=go&os=windows": context deadline exceeded"#;

    #[test]
    fn force_relay_sets_the_policy() {
        let c = |force_relay| ClientConfiguration {
            force_relay,
            ..Default::default()
        };
        let relay = |cfg: Option<&ClientConfiguration>| {
            rtc_configuration(&[], cfg).ice_transport_policy() == RTCIceTransportPolicy::Relay
        };
        assert!(!relay(None));
        assert!(!relay(Some(&c(0))));
        assert!(!relay(Some(&c(1))));
        assert!(relay(Some(&c(2))));
    }
}
