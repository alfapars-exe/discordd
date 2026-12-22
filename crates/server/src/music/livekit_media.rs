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
use livekit::e2ee::key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions};
use livekit::e2ee::{E2eeOptions, EncryptionType};
use livekit::options::{AudioEncoding, TrackPublishOptions};
use livekit::prelude::{
    ConnectionState, LocalAudioTrack, LocalTrack, Room, RoomEvent, RoomOptions, TrackSource,
};
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::stats::{DtlsTransportState, RtcStats};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LOG: &str = "service.musicbot";

/// The bitrate Go asks ffmpeg's libopus for (`-b:a 128k`).
const OPUS_BITRATE: u64 = 128_000;
/// lksdk.WithConnectTimeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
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
    room: Room,
    source: NativeAudioSource,
    key: RoomKey,
    pub_sid: String,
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
            // Room.Disconnect: the leave is sent and the transports closed
            // before this returns.
            let _ = self.room.close().await;
        })
    }

    fn pub_sid(&self) -> String {
        self.pub_sid.clone()
    }
}

impl MusicMedia for LiveKitMedia {
    fn connect(&self, req: ConnectRequest) -> BoxFut<'_, Result<Arc<dyn MediaRoom>, ConnectErr>> {
        Box::pin(async move {
            // The join runs in its own task: a request that goes away while
            // the bot is dialing must not leave a half-built room behind.
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let result = connect(req).await;
                if let Err(Ok(room)) = tx.send(result) {
                    room.disconnect().await;
                }
            });
            match rx.await {
                Ok(Ok(room)) => Ok(room as Arc<dyn MediaRoom>),
                Ok(Err(e)) => Err(e),
                Err(_) => Err(ConnectErr::Failed("livekit connect: panic".to_string())),
            }
        })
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
    // The bot only publishes. Go's SDK subscribes to every track in the
    // room and drops the packets; libwebrtc would decode them.
    options.auto_subscribe = false;
    options.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: key.provider.clone(),
    });
    let (room, events) = match Room::connect(&instance.url, &token, options).await {
        Ok(r) => r,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit dial failed")
                .str("url", &instance.url)
                .err("err", &e.to_string())
                .log();
            return Err(failed(format!("livekit connect: {e}")));
        }
    };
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
                LocalTrack::Audio(track),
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
        Ok::<_, ConnectErr>(publication.sid().to_string())
    }
    .await;
    let pub_sid = match published {
        Ok(sid) => sid,
        Err(e) => {
            let _ = room.close().await;
            return Err(e);
        }
    };

    let live = Arc::new(LiveRoom {
        room,
        source,
        key,
        pub_sid,
        publishing: AtomicBool::new(false),
        closing: AtomicBool::new(false),
    });
    live.apply_key();
    tokio::spawn(gate(Arc::downgrade(&live)));
    tokio::spawn(watch(Arc::downgrade(&live), events, req.on_disconnected));
    Ok(live)
}

/// How often the publishing transport is looked at before it is up, and
/// after.
const GATE_POLL: Duration = Duration::from_millis(50);
const GATE_RECHECK: Duration = Duration::from_secs(1);

/// playTrack's `ready`, the part Go reads from the publisher peer
/// connection and the track binding. The SDK shows neither directly, so
/// this reads them from the publisher's statistics: its DTLS transport is
/// connected and it has an outbound RTP stream (the track is negotiated).
async fn gate(live: std::sync::Weak<LiveRoom>) {
    loop {
        let Some(l) = live.upgrade() else { return };
        if l.closing.load(Ordering::SeqCst) {
            return;
        }
        let up = match l.room.get_stats().await {
            Ok(stats) => {
                let connected = stats.publisher_stats.iter().any(|s| {
                    matches!(s, RtcStats::Transport(t)
                        if t.transport.dtls_state == Some(DtlsTransportState::Connected))
                });
                let bound = stats
                    .publisher_stats
                    .iter()
                    .any(|s| matches!(s, RtcStats::OutboundRtp(_)));
                connected && bound
            }
            Err(_) => false,
        };
        l.publishing.store(up, Ordering::SeqCst);
        drop(l);
        tokio::time::sleep(if up { GATE_RECHECK } else { GATE_POLL }).await;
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
            // Also after the bot's own leave, as lksdk calls OnDisconnected
            // for it: the hook logs, and recovers only a bot that was not
            // being stopped.
            RoomEvent::Disconnected { .. } => {
                on_disconnected();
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

    #[test]
    fn key_slot_is_the_low_byte_of_the_epoch() {
        assert_eq!(slot(0), 0);
        assert_eq!(slot(255), 255);
        assert_eq!(slot(256), 0);
        assert_eq!(slot(513), 1);
    }
}
