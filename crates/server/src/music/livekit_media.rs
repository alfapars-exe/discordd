//! services/music_bot_pipeline.go connectBotToRoom, music_bot_connection_setup.go
//! and music_bot_e2ee.go: the bot's LiveKit participant.
//!
//! Go joins with the LiveKit Go SDK (pion) and sends ffmpeg's Opus packets
//! through its own frame encryptor. This is the LiveKit Rust SDK on
//! libwebrtc: the track takes 48 kHz stereo PCM, libwebrtc encodes Opus
//! (once; see pipeline.rs) and its frame cryptor encrypts each frame with
//! the voice room key. What a client or the room sees is Go's: the
//! identity `__music_bot__:<channel>`, the name "MusicBot", the grants,
//! a microphone-source track named "music", stereo, no DTX, GCM.
//!
//! The room key follows voice rotations the way Go's key provider does:
//! it is read again for every frame, a new passphrase or epoch is set in
//! the provider at slot `epoch % 256`, and the sender is pointed at that
//! slot, which is the key id the frame trailer carries.

use super::pipeline::{self, CHANNELS, FRAME_SAMPLES, SAMPLE_RATE};
use super::service::PlaybackCtl;
use super::{BoxFut, ConnectErr, ConnectRequest, MediaRoom, MusicMedia, Track, metadata};
use livekit::DisconnectReason;
use livekit::e2ee::key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions};
use livekit::e2ee::{E2eeOptions, EncryptionType};
use livekit::options::{AudioEncoding, TrackPublishOptions};
use livekit::prelude::{
    ConnectionState, LocalAudioTrack, LocalTrack, Room, RoomEvent, RoomOptions, TrackSource,
};
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::stats::{DtlsTransportState, IceTransportState, RtcStats};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LOG: &str = "service.musicbot";

/// The bitrate Go asks ffmpeg's libopus for (`-b:a 128k`).
const OPUS_BITRATE: u64 = 128_000;
/// lksdk.WithConnectTimeout: the whole join, signalling and transports.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// lksdk's ErrConnectionTimeout and ErrCannotConnectSignal.
const ERR_CONNECTION_TIMEOUT: &str = "could not connect after timeout";
const ERR_CANNOT_CONNECT_SIGNAL: &str = "could not establish signal connection";
/// lksdk's cValidateTimeout: the validate request after a failed signal
/// join.
const VALIDATE_TIMEOUT: Duration = Duration::from_secs(3);
/// lksdk's Version and PROTOCOL, which its validate request names.
const LKSDK_VERSION: &str = "2.19.0";
const LKSDK_PROTOCOL: u32 = 17;
/// How long the Leave of a join that ran out of time may take to write.
const ABANDON_TIMEOUT: Duration = Duration::from_secs(1);
/// The bound on the SDK's own close of a room (it has none).
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// The token's validity (SetValidFor).
const TOKEN_VALID_SECS: i64 = 24 * 60 * 60;
/// e2eetypes.SDKSalt.
const KEY_SALT: &[u8] = b"LKFrameEncryptionKey";
/// The frame trailer's key id is one byte.
const KEY_SLOTS: u32 = 256;

/// The production media: LiveKit through the Rust SDK.
pub struct LiveKitMedia;

/// musicRoomKeyProvider: the voice room key, applied to the SDK's shared
/// key provider whenever it changes.
struct RoomKey {
    room_name: String,
    provider: KeyProvider,
    /// The passphrase and epoch the provider currently holds.
    applied: Mutex<(String, u32)>,
}

impl RoomKey {
    /// The key provider with the room's current key in its slot. Slot 0
    /// (which the SDK fills from the constructor) gets the same key, so a
    /// frame sent before the sender is pointed at the right slot still
    /// decrypts for epoch 0 and is refused, not garbled, for any other.
    fn new(room_name: &str, passphrase: &str, epoch: u32) -> RoomKey {
        let options = KeyProviderOptions {
            // Go's bot never ratchets: a rotation is a new passphrase.
            ratchet_window_size: 0,
            ratchet_salt: KEY_SALT.to_vec(),
            failure_tolerance: -1,
            key_ring_size: KEY_SLOTS as i32,
            key_derivation_algorithm: KeyDerivationAlgorithm::PBKDF2,
        };
        // The raw passphrase: libwebrtc derives the AES-128 key from it
        // with PBKDF2-HMAC-SHA256, 100000 rounds and the salt above, which
        // is exactly Go's musicRoomKeyProvider.GetKey.
        let provider = KeyProvider::with_shared_key(options, passphrase.as_bytes().to_vec());
        provider.set_shared_key(passphrase.as_bytes().to_vec(), slot(epoch));
        RoomKey {
            room_name: room_name.to_string(),
            provider,
            applied: Mutex::new((passphrase.to_string(), epoch)),
        }
    }

    /// CurrentKeyIndex + GetKey: the slot to encrypt with, after loading a
    /// rotated key into it.
    fn current_slot(&self) -> i32 {
        let Some(voice) = crate::voice::get() else {
            return slot(self.applied.lock().unwrap_or_else(|e| e.into_inner()).1);
        };
        let (passphrase, epoch) = voice.music_room_key(&self.room_name);
        let mut applied = self.applied.lock().unwrap_or_else(|e| e.into_inner());
        if applied.0 != passphrase || applied.1 != epoch {
            self.provider
                .set_shared_key(passphrase.as_bytes().to_vec(), slot(epoch));
            *applied = (passphrase, epoch);
        }
        slot(epoch)
    }
}

/// The 8-bit key id of an epoch.
fn slot(epoch: u32) -> i32 {
    (epoch % KEY_SLOTS) as i32
}

struct LiveRoom {
    room: Arc<Room>,
    track: LocalAudioTrack,
    source: NativeAudioSource,
    key: RoomKey,
    pub_sid: String,
    /// The bot's signalling connection (the Leave is seen there).
    link: Arc<super::signal::Link>,
    /// The publishing transport is up and carries the track (see `gate`).
    publishing: AtomicBool,
    /// The room is being left, or was: it is closed once.
    closing: AtomicBool,
}

impl LiveRoom {
    /// Points the track's sender at the current key slot. The SDK creates
    /// the sender's frame cryptor on slot 0 and again after a full
    /// reconnect republishes the track, so this runs for every frame.
    fn apply_key(&self) {
        let index = self.key.current_slot();
        for cryptor in self.room.e2ee_manager().frame_cryptors().into_values() {
            if cryptor.key_index() != index {
                cryptor.set_key_index(index);
            }
        }
    }
}

impl pipeline::Sink for LiveRoom {
    fn ready(&self) -> bool {
        // Room signaling can connect before the publishing transport does;
        // frames captured in that interval would be dropped.
        self.room.connection_state() == ConnectionState::Connected
            && self.publishing.load(Ordering::SeqCst)
    }

    fn write(&self, pcm: &[i16]) -> Result<(), String> {
        debug_assert_eq!(pcm.len(), FRAME_SAMPLES);
        self.apply_key();
        // The source takes 10 ms at a time and hands it to the encoder in
        // the caller's thread (it is created without a queue), so nothing
        // is buffered behind a pause or a stop.
        for half in pcm.as_chunks::<{ FRAME_SAMPLES / 2 }>().0 {
            let frame = AudioFrame {
                data: Cow::Borrowed(half.as_slice()),
                sample_rate: SAMPLE_RATE,
                num_channels: CHANNELS,
                samples_per_channel: SAMPLE_RATE / 100,
            };
            let capture = std::pin::pin!(self.source.capture_frame(&frame));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            match capture.poll(&mut cx) {
                std::task::Poll::Ready(Ok(())) => {}
                std::task::Poll::Ready(Err(e)) => return Err(e.to_string()),
                // Never: without a queue the capture has nothing to wait for.
                std::task::Poll::Pending => return Err("audio source is busy".to_string()),
            }
        }
        Ok(())
    }
}

impl MediaRoom for LiveRoom {
    fn play<'a>(
        &'a self,
        track: &'a Track,
        offset_seconds: u64,
        ctl: PlaybackCtl,
    ) -> BoxFut<'a, Result<(), metadata::Failure>> {
        Box::pin(pipeline::play(self, track, offset_seconds, ctl))
    }

    fn disconnect(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            if self.closing.swap(true, Ordering::SeqCst) {
                return;
            }
            leave(self.room.clone(), &self.link).await;
        })
    }

    fn pub_sid(&self) -> String {
        self.pub_sid.clone()
    }
}

impl MusicMedia for LiveKitMedia {
    fn connect(&self, req: ConnectRequest) -> BoxFut<'_, Result<Arc<dyn MediaRoom>, ConnectErr>> {
        // A request handler runs to its end whether or not its client is
        // still there (web::gate), so the join is never dropped half-way.
        Box::pin(async move { connect(req).await.map(|room| room as Arc<dyn MediaRoom>) })
    }
}

/// What lksdk's join reports when its signal join failed (engine.go): it
/// asks `<url>/rtc/validate` with its own query and the token, and reports
/// that request's error, the status the server answered with its body, or
/// ErrCannotConnectSignal when the server says the token is fine. `sdk`
/// is kept only for a URL that lksdk could not have dialed at all.
async fn signal_join_failed(url: &str, token: &str, sdk: String) -> String {
    let Some(target) = validate_url(url) else {
        return sdk;
    };
    let bearer = format!("Bearer {token}");
    tokio::task::spawn_blocking(move || validate(target, &bearer))
        .await
        .unwrap_or_else(|_| ERR_CANNOT_CONNECT_SIGNAL.to_string())
}

/// buildURL(ToHttpURL(url), "/rtc/validate", ConnectQueryParams(...)) for
/// a first join: auto-subscribe on (lksdk's default), no reconnect, no
/// attributes. `None` for a URL lksdk refuses before any request.
fn validate_url(url: &str) -> Option<crate::msgextras::gourl::Url> {
    // ToHttpURL: the first "ws" of a URL that starts with it.
    let http = match url.strip_prefix("ws") {
        Some(rest) => format!("http{rest}"),
        None => url.to_string(),
    };
    let mut u = crate::msgextras::gourl::parse(http.as_bytes())?;
    if u.host.is_empty() {
        return None;
    }
    // URL.JoinPath(u.EscapedPath(), "/rtc/validate").
    let base = String::from_utf8_lossy(&u.escaped_path()).into_owned();
    let joined = if base.starts_with('/') {
        crate::mux::path_clean(&format!("{base}//rtc/validate"))
    } else {
        crate::mux::path_clean(&format!("/{base}//rtc/validate"))[1..].to_string()
    };
    u.set_path(joined.as_bytes()).ok()?;
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    u.raw_query = format!(
        "version={LKSDK_VERSION}&protocol={LKSDK_PROTOCOL}&&auto_subscribe=1&sdk=go&os={os}"
    )
    .into_bytes();
    // buildURL returns u.String(), which http.NewRequest parses again: a
    // path that JoinPath left relative ("rtc/validate" under a bare host)
    // gets its slash there.
    crate::msgextras::gourl::parse(&u.string())
}

/// RTCEngine.validate over http.DefaultClient, under its own 3 s.
fn validate(url: crate::msgextras::gourl::Url, bearer: &str) -> String {
    use crate::gohttp;
    use std::io::Read;
    static TRANSPORT: std::sync::OnceLock<Arc<gohttp::Transport>> = std::sync::OnceLock::new();
    let transport = TRANSPORT
        .get_or_init(|| {
            // http.DefaultTransport.
            let mut t = gohttp::Transport::new(
                gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
                gohttp::ProxySource::Environment,
                gohttp::roots::system(),
                true,
            );
            t.tls_handshake_timeout = Some(Duration::from_secs(10));
            Arc::new(t)
        })
        .clone();
    let client = gohttp::Client {
        transport,
        timeout: None,
        check_redirect: None,
        wrapped_transport: false,
    };
    let ctx = gohttp::Ctx {
        deadline: Some(std::time::Instant::now() + VALIDATE_TIMEOUT),
        cancel: gohttp::Cancel::new(),
    };
    let request = gohttp::Request::get(url, &[("Authorization", bearer.as_bytes())]);
    let mut response = match client.do_(request, &ctx) {
        Ok(r) => r,
        Err(e) => return e.text(),
    };
    validate_text(response.status, || {
        let mut body = Vec::new();
        response.body.read_to_end(&mut body).ok().map(|_| body)
    })
}

/// The error RTCEngine.validate makes of a response: none for 200 (the
/// join then reports ErrCannotConnectSignal), a prefix for 401, 404 and
/// 503, and the body for every status but 404 when it could be read.
fn validate_text(status: u16, body: impl FnOnce() -> Option<Vec<u8>>) -> String {
    if status == 200 {
        return ERR_CANNOT_CONNECT_SIGNAL.to_string();
    }
    let mut text = match status {
        401 => "unauthorized: ",
        404 => "not found",
        503 => "unavailable: ",
        _ => "",
    }
    .to_string();
    if status != 404
        && let Some(body) = body()
    {
        text.push_str(&String::from_utf8_lossy(&body));
    }
    text
}

/// Room.Disconnect. lksdk writes the Leave and returns; its transports
/// close in a goroutine. The callers hold the channel's locks, so this
/// waits for the same thing and no longer: the Leave being written. The
/// SDK's close goes on in its own task, with a bound, because the SDK
/// gives it none.
async fn leave(room: Arc<Room>, link: &super::signal::Link) {
    let close = tokio::spawn(async move {
        if tokio::time::timeout(CLOSE_TIMEOUT, room.close())
            .await
            .is_err()
        {
            eprintln!(
                "WARN {LOG} bot leave: the room did not close within {}s",
                CLOSE_TIMEOUT.as_secs()
            );
        }
    });
    tokio::select! {
        _ = link.left() => {}
        _ = close => {}
    }
}

fn failed(text: String) -> ConnectErr {
    ConnectErr::Failed(text)
}

/// connectBotToRoom up to the published track.
async fn connect(req: ConnectRequest) -> Result<Arc<LiveRoom>, ConnectErr> {
    // The track request goes out as Go's (stereo, RED left alone).
    super::signal::install();
    // prepareMusicFrameEncryptor: the room key before any instance lookup.
    let Some(voice) = crate::voice::get() else {
        return Err(failed(
            "music room E2EE key source is unavailable".to_string(),
        ));
    };
    let (passphrase, epoch) = voice.music_room_key(&req.room_name);
    let key = RoomKey::new(&req.room_name, &passphrase, epoch);

    let instance = match crate::voice::repo::instance_by_server(&voice.pool, &req.server_id).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit instance lookup failed")
                .str("server_id", &req.server_id)
                .err("err", "not found")
                .log();
            return Err(failed("livekit instance lookup: not found".to_string()));
        }
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit instance lookup failed")
                .str("server_id", &req.server_id)
                .err("err", &e.to_string())
                .log();
            return Err(failed(format!("livekit instance lookup: {e}")));
        }
    };
    eprintln!(
        "INFO {LOG} connectBotToRoom: livekit instance resolved url={} self_hosted={}",
        instance.url, !instance.is_platform_managed
    );

    // musicBotRoomToken.
    let api_key = match crate::voice::token::decrypt(&voice, &instance.api_key) {
        Ok(k) => k,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: api key decrypt failed")
                .str("instance_id", &instance.id)
                .err("err", &e)
                .log();
            return Err(failed(format!("api key decrypt: {e}")));
        }
    };
    let api_secret = match crate::voice::token::decrypt(&voice, &instance.api_secret) {
        Ok(k) => k,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: api secret decrypt failed")
                .str("instance_id", &instance.id)
                .err("err", &e)
                .log();
            return Err(failed(format!("api secret decrypt: {e}")));
        }
    };
    let identity = format!("{}:{}", crate::voice::MUSIC_BOT_USER_ID, req.channel_id);
    let grant = crate::voice::livekit::VideoGrant {
        room_join: true,
        room: req.room_name.clone(),
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(false),
        ..Default::default()
    };
    let token = crate::voice::livekit::access_token(
        &api_key,
        &api_secret,
        &identity,
        "MusicBot",
        &grant,
        TOKEN_VALID_SECS,
    )
    .map_err(|e| failed(format!("jwt: {e}")))?;

    eprintln!(
        "INFO {LOG} connectBotToRoom: dialing livekit url={} room={}",
        instance.url, req.room_name
    );
    (req.recheck)().await.map_err(ConnectErr::Access)?;

    let mut options = RoomOptions::default();
    options.connect_timeout = CONNECT_TIMEOUT;
    // One attempt, as lksdk's join: the SDK would otherwise try four times.
    options.join_retries = 0;
    // lksdk's bot does not ask for WithSinglePeerConnection: it signals on
    // `/rtc` with a publisher and a subscriber connection on every server
    // version. The Rust SDK's default is one connection on `/rtc/v1`,
    // falling back when a server (v1.9.12) answers 404 there.
    options.single_peer_connection = false;
    // The bot only publishes. Go's SDK subscribes to every track in the
    // room and drops the packets; libwebrtc would decode them.
    options.auto_subscribe = false;
    options.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: key.provider.clone(),
    });
    // The join in its own task: lksdk bounds the signal join and the wait
    // for the transports by the 10 s together, where the Rust SDK bounds
    // only the WebSocket connect (then 5 s for the join response and 15 s
    // for ICE). A join that is still running at the bound is not dropped
    // half-built: it is ended the way lksdk ends it, and whatever the SDK
    // still produces is closed.
    let link = super::signal::link(&token);
    let mut dial = {
        let (url, token) = (instance.url.clone(), token.clone());
        tokio::spawn(async move { Room::connect(&url, &token, options).await })
    };
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    let dialed = match tokio::time::timeout_at(deadline, &mut dial).await {
        Ok(Ok(Ok(joined))) => Ok(joined),
        Ok(failed) => {
            let sdk_text = match failed {
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
                Ok(Ok(_)) => String::new(),
            };
            if link.answered() {
                // The SDK gave up on the transports early; lksdk waits for
                // them until its bound (waitUntilConnected).
                tokio::time::sleep_until(deadline).await;
                Err(ERR_CONNECTION_TIMEOUT.to_string())
            } else {
                Err(signal_join_failed(&instance.url, &token, sdk_text).await)
            }
        }
        Err(_) => {
            // With the join response in hand lksdk is waiting for the
            // transports (waitUntilConnected): ErrConnectionTimeout, then
            // cleanupConnection sends a Leave and closes the socket. Before
            // it, the signal join itself ran out of time, and lksdk asks
            // the validate endpoint first.
            let text = if link.answered() {
                ERR_CONNECTION_TIMEOUT.to_string()
            } else {
                signal_join_failed(&instance.url, &token, ERR_CANNOT_CONNECT_SIGNAL.to_string())
                    .await
            };
            let _ = tokio::time::timeout(ABANDON_TIMEOUT, link.abandon()).await;
            tokio::spawn(async move {
                if let Ok(Ok((room, _events))) = dial.await {
                    let _ = tokio::time::timeout(CLOSE_TIMEOUT, room.close()).await;
                }
            });
            Err(text)
        }
    };
    let (room, events) = match dialed {
        Ok(joined) => joined,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit dial failed")
                .str("url", &instance.url)
                .err("err", &e)
                .log();
            return Err(failed(format!("livekit connect: {e}")));
        }
    };
    let room = Arc::new(room);
    eprintln!(
        "INFO {LOG} connectBotToRoom: livekit connected room={}",
        req.room_name
    );

    // From here on a failure has a room to leave.
    let source = NativeAudioSource::new(
        // Music: none of the speech processing.
        AudioSourceOptions {
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain_control: false,
        },
        SAMPLE_RATE,
        CHANNELS,
        // No queue: capture is synchronous (see Sink::write).
        0,
    );
    let published = async {
        (req.recheck)().await.map_err(ConnectErr::Access)?;
        let track =
            LocalAudioTrack::create_audio_track("music", RtcAudioSource::Native(source.clone()));
        (req.recheck)().await.map_err(ConnectErr::Access)?;
        let publication = room
            .local_participant()
            .publish_track(
                LocalTrack::Audio(track.clone()),
                TrackPublishOptions {
                    source: TrackSource::Microphone,
                    dtx: false,
                    red: false,
                    audio_encoding: Some(AudioEncoding {
                        max_bitrate: OPUS_BITRATE,
                    }),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| {
                crate::logx::Rec::error(LOG, "connectBotToRoom: publish track failed")
                    .err("err", &e.to_string())
                    .log();
                failed(format!("publish track: {e}"))
            })?;
        (req.recheck)().await.map_err(ConnectErr::Access)?;
        Ok::<_, ConnectErr>((track, publication.sid().to_string()))
    }
    .await;
    let (track, pub_sid) = match published {
        Ok(p) => p,
        Err(e) => {
            // room.Disconnect() on every failure after the dial.
            leave(room, &link).await;
            return Err(e);
        }
    };

    let live = Arc::new(LiveRoom {
        room,
        track,
        source,
        key,
        pub_sid,
        link,
        publishing: AtomicBool::new(false),
        closing: AtomicBool::new(false),
    });
    live.apply_key();
    tokio::spawn(gate(Arc::downgrade(&live)));
    tokio::spawn(watch(Arc::downgrade(&live), events, req.on_disconnected));
    Ok(live)
}

/// How often the publishing transport is looked at. Go reads the
/// publisher's connection state for every 20 ms sample; the SDK shows it
/// only through the track's statistics, which libwebrtc recomputes at most
/// every 50 ms.
const GATE_POLL: Duration = Duration::from_millis(50);

/// playTrack's `ready`, the part Go reads from the publisher peer
/// connection and the track binding (`audio.IsBound()` and
/// `publisher.ConnectionState() == Connected`). The SDK shows neither
/// directly, so this reads them from the statistics of the track's sender,
/// which cover the publisher connection only: the track has an outbound
/// RTP stream (it is bound), and its transport's ICE state is connected or
/// completed and its DTLS state connected, which is what makes a peer
/// connection "connected". An ICE transport that lost its path is
/// "disconnected" at once, while DTLS stays connected.
fn publisher_up(stats: &[RtcStats]) -> bool {
    let connected = stats.iter().any(|s| {
        matches!(s, RtcStats::Transport(t)
        if t.transport.dtls_state == Some(DtlsTransportState::Connected)
            && matches!(
                t.transport.ice_state,
                Some(IceTransportState::Connected | IceTransportState::Completed)
            ))
    });
    let bound = stats.iter().any(|s| matches!(s, RtcStats::OutboundRtp(_)));
    connected && bound
}

async fn gate(live: std::sync::Weak<LiveRoom>) {
    loop {
        let Some(l) = live.upgrade() else { return };
        if l.closing.load(Ordering::SeqCst) {
            return;
        }
        let up = match l.track.get_stats().await {
            Ok(stats) => publisher_up(&stats),
            Err(_) => false,
        };
        l.publishing.store(up, Ordering::SeqCst);
        drop(l);
        tokio::time::sleep(GATE_POLL).await;
    }
}

/// The room's event stream: OnDisconnected, and the key slot of a sender
/// the SDK created anew.
async fn watch(
    live: std::sync::Weak<LiveRoom>,
    mut events: tokio::sync::mpsc::UnboundedReceiver<RoomEvent>,
    on_disconnected: Box<dyn Fn() + Send + Sync>,
) {
    while let Some(event) = events.recv().await {
        match event {
            // lksdk calls OnDisconnected when the server ends the session
            // or a reconnect gives up (engine.go), never for the bot's own
            // Room.Disconnect. The Rust SDK reports its own close as well.
            RoomEvent::Disconnected { reason } => {
                let own = reason == DisconnectReason::ClientInitiated
                    || live
                        .upgrade()
                        .is_none_or(|l| l.closing.load(Ordering::SeqCst));
                if !own {
                    on_disconnected();
                }
                return;
            }
            RoomEvent::Reconnecting => {
                if let Some(l) = live.upgrade() {
                    l.publishing.store(false, Ordering::SeqCst);
                }
            }
            RoomEvent::LocalTrackPublished { .. } | RoomEvent::Reconnected => {
                if let Some(l) = live.upgrade() {
                    l.apply_key();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go's `ready`: the track is bound and the publisher connection is
    /// connected. A transport whose ICE lost its path is not, although its
    /// DTLS state still says connected.
    #[test]
    fn the_gate_follows_the_ice_state() {
        use livekit::webrtc::stats::{OutboundRtpStats, TransportStats};
        let transport = |ice, dtls| {
            let mut t = TransportStats::default();
            t.transport.ice_state = ice;
            t.transport.dtls_state = dtls;
            RtcStats::Transport(t)
        };
        let bound = || RtcStats::OutboundRtp(OutboundRtpStats::default());
        let dtls = Some(DtlsTransportState::Connected);
        for ice in [IceTransportState::Connected, IceTransportState::Completed] {
            assert!(publisher_up(&[transport(Some(ice), dtls), bound()]));
            // Not bound yet.
            assert!(!publisher_up(&[transport(Some(ice), dtls)]));
        }
        for ice in [
            IceTransportState::New,
            IceTransportState::Checking,
            IceTransportState::Disconnected,
            IceTransportState::Failed,
            IceTransportState::Closed,
        ] {
            assert!(
                !publisher_up(&[transport(Some(ice), dtls), bound()]),
                "{ice:?}"
            );
        }
        assert!(!publisher_up(&[transport(None, dtls), bound()]));
        assert!(!publisher_up(&[
            transport(
                Some(IceTransportState::Connected),
                Some(DtlsTransportState::Connecting)
            ),
            bound()
        ]));
        assert!(!publisher_up(&[bound()]));
    }

    /// The validate request lksdk sends after a failed signal join.
    #[test]
    fn validate_url_like_lksdk() {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        let q = format!("?version=2.19.0&protocol=17&&auto_subscribe=1&sdk=go&os={os}");
        let url = |u: &str| validate_url(u).map(|v| String::from_utf8(v.string()).unwrap());
        // The request line names the path with its slash.
        assert_eq!(
            validate_url("ws://127.0.0.1:7880").map(|v| v.request_uri()),
            Some(format!("/rtc/validate{q}").into_bytes())
        );
        assert_eq!(
            url("ws://127.0.0.1:7880"),
            Some(format!("http://127.0.0.1:7880/rtc/validate{q}"))
        );
        assert_eq!(
            url("wss://lk.example.com/"),
            Some(format!("https://lk.example.com/rtc/validate{q}"))
        );
        assert_eq!(
            url("wss://lk.example.com/base/./x/../"),
            Some(format!("https://lk.example.com/base/rtc/validate{q}"))
        );
        assert_eq!(
            url("https://lk.example.com"),
            Some(format!("https://lk.example.com/rtc/validate{q}"))
        );
        assert_eq!(url("localhost:7880"), None);
        assert_eq!(url(""), None);
    }

    /// RTCEngine.validate's texts.
    #[test]
    fn validate_texts_like_lksdk() {
        let body = |b: &str| {
            let b = b.as_bytes().to_vec();
            move || Some(b)
        };
        assert_eq!(validate_text(200, body("x")), ERR_CANNOT_CONNECT_SIGNAL);
        assert_eq!(
            validate_text(401, body("invalid token: x\n")),
            "unauthorized: invalid token: x\n"
        );
        assert_eq!(validate_text(404, body("ignored")), "not found");
        assert_eq!(validate_text(503, body("busy")), "unavailable: busy");
        assert_eq!(validate_text(500, body("boom")), "boom");
        assert_eq!(validate_text(401, || None), "unauthorized: ");
    }

    #[test]
    fn key_slot_is_the_low_byte_of_the_epoch() {
        assert_eq!(slot(0), 0);
        assert_eq!(slot(255), 255);
        assert_eq!(slot(256), 0);
        assert_eq!(slot(513), 1);
    }
}
