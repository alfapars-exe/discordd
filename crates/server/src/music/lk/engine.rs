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
//!
//! Not here yet (plan-v2 §8.6-8.8, step 12): the recovery worker, once
//! claimed, ends at once the way Go's ends when it gives up
//! ([`Engine::recovery_worker`]).
//!
//! Vectors: the `cm` lines of tests/lk_engine_go_vectors.txt, made by the
//! SDK's own connectionManager.

use super::super::service::CallerCtx;
use super::pc::{PcEvents, PcParams, PcTransport, RegistryHook};
use super::proto::{
    self, CandidateInit, ClientConfiguration, IceServer, JoinResponse, LeaveRequest,
    ReconnectResponse, RegionInfo, Response, SessionDescription, TrackInfo, TrickleRequest,
};
use super::pump::ReadyGate;
use super::track::MusicTrack;
use super::{url, validate, ws};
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

const LOG: &str = "service.musicbot";

/// ErrConnectionTimeout (errors.go).
pub const ERR_CONNECTION_TIMEOUT: &str = "could not connect after timeout";
/// ErrNoPeerConnection, ErrTrackPublishTimeout (errors.go).
pub const ERR_NO_PEER_CONNECTION: &str = "peer connection not established";
pub const ERR_TRACK_PUBLISH_TIMEOUT: &str = "timed out publishing track";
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
                self.state = State::Resuming;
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
                self.state = State::Reconnecting;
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
        m.state = State::Connected;
        self.publish_state(&m);
    }

    /// setResumed (:198-219): nothing unless still Resuming.
    #[allow(dead_code)] // recovery (plan-v2 step 12)
    pub fn set_resumed(&self, region: &RegionInfo) {
        let mut m = lock(&self.0);
        if m.state != State::Resuming {
            return;
        }
        m.region_settings = None;
        m.connected_region = Some(region.clone());
        m.state = State::Connected;
        self.publish_state(&m);
    }

    #[allow(dead_code)] // recovery (plan-v2 step 12)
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
    #[allow(dead_code)] // recovery (plan-v2 step 12)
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
        m.state = State::Closed;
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
                Some(r) => r.clone(),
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
        let conn = tokio::select! {
            c = self.dialer.dial(url, token, ctx.deadline) => c.map_err(|e| e.text)?,
            e = ctx.done() => return Err(e.to_string()),
        };
        self.close().await;
        let mut reader = conn.reader;
        lock(&self.state).writer = Some(conn.writer);
        let first = read_response(&mut reader).await?;
        lock(&self.state).reader = Some(reader);
        Ok(first)
    }
}

/// readResponse: None for a message that is neither text nor binary.
async fn read_response(reader: &mut ws::Reader) -> Result<Option<Response>, String> {
    let (op, payload) = reader.read_message().await.map_err(|e| e.text())?;
    ws::decode(op, &payload).map(Some)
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
    /// mutes, unpublished tracks, room updates).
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
    track_published: StdMutex<HashMap<String, oneshot::Sender<Published>>>,
    /// Set when the publisher sends its first offer (engine.go:510-519),
    /// not when a track is published.
    has_publish: AtomicBool,
    /// Our Leave went out; the server's was read.
    leave_sent: AtomicBool,
    leave_read: Notify,
    closed: AtomicBool,
    gate: Arc<ReadyGate>,
    /// Which publisher connection the gate follows: a closed one's late
    /// states do not count.
    publisher_generation: StdMutex<u64>,
    /// The published track and its sender on the current publisher.
    local: StdMutex<Option<LocalTrack>>,
}

struct LocalTrack {
    track: Arc<MusicTrack>,
    sender: Arc<dyn RtpSender>,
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
            track_published: StdMutex::new(HashMap::new()),
            leave_sent: AtomicBool::new(false),
            leave_read: Notify::new(),
            has_publish: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            gate,
            publisher_generation: StdMutex::new(0),
            local: StdMutex::new(None),
        })
    }

    /// The three conditions of Go's `ready` (music_bot_pipeline.go:689-700).
    pub fn gate(&self) -> &Arc<ReadyGate> {
        &self.gate
    }

    #[allow(dead_code)] // recovery (plan-v2 step 12)
    pub fn manager(&self) -> &ConnectionManager {
        &self.manager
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

    #[allow(dead_code)] // tests and examples/lk-join.rs, and recovery (plan-v2 step 12)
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
            Ok(Ok(info)) => Ok(info.unwrap_or_default()),
            // The sender of the listener is dropped with the engine only.
            Ok(Err(_)) | Err(_) => Err(ERR_TRACK_PUBLISH_TIMEOUT.to_string()),
        }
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
            // ErrUnsupportedCodec of pion's Bind: the track stays unbound.
            None => eprintln!("DEBUG {LOG} the answer has no codec for the track"),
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

    /// join (engine.go:207-345).
    pub async fn join(self: &Arc<Self>, ctx: &CallerCtx) -> Result<(), JoinError> {
        let plan = self.manager.plan().map_err(plain)?;
        let mut report: Option<JoinError> = None;
        for attempt in plan {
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
                eprintln!("DEBUG {LOG} signal transport join failed err={e:?}");
                let v = validate::validate(attempt.region.url.clone(), attempt.token.clone()).await;
                report = Some(validate::attempt_error(v));
                self.cleanup_connection().await;
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(e) = self.wait_until_connected(left).await {
                self.cleanup_connection().await;
                report = Some(plain(e));
                continue;
            }
            self.manager.set_connected(&attempt.region);
            return Ok(());
        }
        Err(report.unwrap_or_else(|| plain(validate::ERR_CANNOT_CONNECT_SIGNAL)))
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
        let e = self.clone();
        tokio::spawn(async move { e.read_worker(reader, closed_tx).await });
    }

    /// readWorker (signaltransport_websocket.go:247-277).
    async fn read_worker(self: Arc<Self>, reader: Option<ws::Reader>, closed: watch::Sender<bool>) {
        if let Some(mut reader) = reader {
            loop {
                match read_response(&mut reader).await {
                    Ok(Some(m)) => {
                        let _ = self.handle_message(m).await;
                    }
                    Ok(None) => {}
                    Err(_) => break,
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
                let init = CandidateInit::parse(&t.candidate_init)?;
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
            Response::RoomMoved(m) => {
                self.manager.set_token(&m.token);
                self.events.on_message(&Response::RoomMoved(m));
            }
            other => self.events.on_message(&other),
        }
        Ok(())
    }

    /// OnJoinResponse (engine.go:1466-1511).
    async fn on_join_response(self: &Arc<Self>, join: JoinResponse) {
        let restarting = self.manager.is_reconnecting();
        if let Err(e) = self.configure(&join).await {
            eprintln!("DEBUG {LOG} could not configure err={e:?}");
            return;
        }
        self.events.on_room_joined(&join);
        self.start_signal();
        if (!join.subscriber_primary || join.fast_publish)
            && let Some(p) = self.publisher().await
        {
            p.negotiate();
        }
        if restarting {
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
                let _ = e.signal.send(&msg).await;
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
                        eprintln!("DEBUG {LOG} could not send offer for publisher pc err={err:?}");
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
                        eprintln!(
                            "DEBUG {LOG} could not send answer for subscriber pc err={err:?}"
                        );
                    }
                    Ok(())
                })
            }));
        }
        Ok(t)
    }

    /// `_lossy`, then `_reliable` (engine.go:543-562).
    async fn create_data_channels(&self, publisher: &PcTransport) -> Result<(), String> {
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
            self.keep_channel(proto::PUBLISHER, label.to_string(), dc);
        }
        Ok(())
    }

    /// Keeps a data channel (SyncState lists them) and reads it empty: the
    /// bot acts on no data packet.
    fn keep_channel(&self, target: u64, label: String, dc: Arc<dyn DataChannel>) {
        lock(&self.channels).push((target, label, dc.clone()));
        tokio::spawn(async move { while dc.poll().await.is_some() {} });
    }

    /// The data channels: (target, label, channel).
    #[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
    pub fn data_channels(&self) -> Vec<Channel> {
        lock(&self.channels).clone()
    }

    /// OnReconnectResponse (engine.go:1513-1535).
    async fn on_reconnect_response(&self, r: &ReconnectResponse) {
        let c = rtc_configuration(&r.ice_servers, r.client_configuration.as_ref());
        let pcs = self.pcs.lock().await;
        if let Some(p) = &pcs.publisher
            && p.set_configuration(c.clone()).await.is_err()
        {
            return;
        }
        if let Some(s) = &pcs.subscriber {
            let _ = s.set_configuration(c).await;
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
            eprintln!("DEBUG {LOG} could not add ICE candidate err={e:?}");
        }
    }

    /// OnLeave (engine.go:1626-1648).
    fn on_leave(self: &Arc<Self>, l: LeaveRequest) {
        self.leave_read.notify_one();
        match l.action as u64 {
            proto::DISCONNECT => {
                self.close();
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

    /// The recovery worker. Resume and full reconnect (engine.go:867-917)
    /// are plan-v2 steps of their own; until then the worker gives up at
    /// once, exactly as Go's does after its last attempt (engine.go:
    /// 919-922): the slot is released, then SIGNAL_CLOSE is reported.
    async fn recovery_worker(self: Arc<Self>) {
        self.manager.stop_recovery_worker();
        self.disconnected(SIGNAL_CLOSE);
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
            eprintln!("DEBUG {LOG} unexpected session description type {other:?}");
            return false;
        }
    };
    let r = match parsed {
        Ok(p) => t.set_remote_description(p).await,
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = &r {
        eprintln!("DEBUG {LOG} could not set remote description err={e:?}");
    }
    r.is_ok()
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
    /// The publisher's number (Engine::publisher_generation).
    generation: u64,
    candidates: mpsc::UnboundedSender<CandidateInit>,
}

impl PcEvents for Callbacks {
    fn on_candidate(&self, init: CandidateInit) {
        let _ = self.candidates.send(init);
    }

    /// handleICEConnectionStateChange (engine.go:635-668).
    fn on_ice_state(&self, state: RTCIceConnectionState) {
        if state == RTCIceConnectionState::Failed
            && let Some(e) = self.engine.upgrade()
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

    fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if let Some(e) = self.engine.upgrade() {
            e.events.on_media_track(track);
        }
    }

    fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let Some(e) = self.engine.upgrade() else {
            return;
        };
        let target = self.target;
        tokio::spawn(async move {
            let label = dc.label().await.unwrap_or_default();
            if label == "_reliable" || label == "_lossy" {
                e.keep_channel(target, label, dc);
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
