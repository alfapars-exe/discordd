//! A listener for the music audio tests (contract/parity/music-audio.mjs):
//! it joins a LiveKit room the way a client does, with the token and the
//! E2EE key the server handed that client, and writes what it observes as
//! JSON lines on stdout.
//!
//!   music-subscriber <ws-url> <token> <passphrase> <key-index>
//!
//! The key is installed only in the slot the server named (slot 0 gets a
//! key nobody uses unless it is the named slot), so audio decrypts only if
//! the sender uses the same key id and derives the same key.
//!
//! Lines, each with `t` (ms since start):
//! - `participant`, `track_published`, `track_subscribed`,
//!   `track_unsubscribed`, `track_unpublished`, `track_muted`,
//!   `track_unmuted`, `participant_left`, `e2ee`, `disconnected`;
//! - `speakers`: the room's active speakers, each time they change (the
//!   identities the server reports as speaking, loudest first);
//! - `audio`: one per 100 ms of decoded audio of a subscribed track: the
//!   level of each channel (dBFS), the strongest base tone in each channel
//!   and how far it is above the same tone in the other channel (dB), and
//!   the position slot of the test signal (tools/music-audio/signal.rs);
//! - `stats`: the receiver's inbound RTP statistics, on request.
//!
//! Commands on stdin, one JSON object per line: `{"cmd":"key",
//! "passphrase":"...","index":1,"clear":[0]}` (a rotated key; the cleared
//! slots stop decrypting), `{"cmd":"mark",
//! "label":"..."}`, `{"cmd":"stats"}`, `{"cmd":"speak","ms":1500}` (the
//! listener itself publishes a tone for that long, so that a test can see
//! that this room reports speakers at all; ends with a `spoke` line),
//! `{"cmd":"quit"}`.

// The listener reads the signal's constants; the generator is the
// stand-in yt-dlp's.
#[allow(dead_code)]
#[path = "signal.rs"]
mod signal;

use futures_util::StreamExt;
use livekit::e2ee::key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions};
use livekit::e2ee::{E2eeOptions, EncryptionType};
use livekit::options::TrackPublishOptions;
use livekit::prelude::*;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::stats::RtcStats;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Instant;

/// The base tones a test track can carry (Hz).
const BASE_TONES: [f64; 4] = [440.0, 660.0, 880.0, 1320.0];
/// Position slots a track can have (signal::MAX_SECONDS at 10 per second).
const POSITION_SLOTS: usize = 600;
/// What a slot holds when it must not decrypt the room's audio.
const NOT_THE_KEY: &[u8] = b"not the room key";
/// Below this a channel is silent (dBFS).
const SILENCE_DB: f64 = -60.0;

struct Out(Instant);

impl Out {
    fn line(&self, mut v: Value) {
        v["t"] = json!(self.0.elapsed().as_millis() as u64);
        println!("{v}");
    }
}

/// The power of one frequency in a block (Goertzel), as the amplitude of
/// a sine that would produce it, in dBFS.
fn tone_db(samples: &[f64], hz: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * hz / f64::from(signal::RATE);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    let amplitude = 2.0 * power.max(0.0).sqrt() / samples.len() as f64;
    20.0 * amplitude.max(1e-9).log10()
}

fn rms_db(samples: &[f64]) -> f64 {
    let mean = samples.iter().map(|x| x * x).sum::<f64>() / samples.len().max(1) as f64;
    20.0 * mean.sqrt().max(1e-9).log10()
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// One 100 ms window of interleaved stereo.
fn analyse(window: &[i16]) -> Value {
    let left: Vec<f64> = window
        .iter()
        .step_by(2)
        .map(|&s| f64::from(s) / 32768.0)
        .collect();
    let right: Vec<f64> = window
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&s| f64::from(s) / 32768.0)
        .collect();
    let (l_db, r_db) = (rms_db(&left), rms_db(&right));
    let strongest = |own: &[f64], other: &[f64]| -> (Value, Value) {
        let (hz, db) = BASE_TONES
            .iter()
            .map(|&hz| (hz, tone_db(own, hz)))
            .fold((0.0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
        if db < SILENCE_DB {
            return (Value::Null, Value::Null);
        }
        (json!(hz), json!(round1(db - tone_db(other, hz))))
    };
    let (l_hz, l_sep) = strongest(&left, &right);
    let (r_hz, r_sep) = strongest(&right, &left);
    let mid: Vec<f64> = left
        .iter()
        .zip(&right)
        .map(|(a, b)| (a + b) / 2.0)
        .collect();
    let (slot, slot_db) = (0..POSITION_SLOTS)
        .map(|n| {
            let hz = signal::POSITION_BASE_HZ + n as f64 * signal::POSITION_STEP_HZ;
            (n, tone_db(&mid, hz))
        })
        .fold((0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
    json!({
        "ev": "audio",
        "l_db": round1(l_db), "r_db": round1(r_db),
        "l_hz": l_hz, "r_hz": r_hz, "l_sep": l_sep, "r_sep": r_sep,
        "pos": if slot_db < SILENCE_DB { Value::Null } else { json!(slot) },
    })
}

fn publication(p: &RemoteTrackPublication, who: &RemoteParticipant) -> Value {
    json!({
        "identity": who.identity().as_str(),
        "sid_prefix": p.sid().as_str().chars().take(3).collect::<String>(),
        "name": p.name(),
        "kind": format!("{:?}", p.kind()),
        "source": format!("{:?}", p.source()),
        "mime_type": p.mime_type(),
        "muted": p.is_muted(),
        "simulcasted": p.simulcasted(),
        "encryption": format!("{:?}", p.encryption_type()),
        "audio_features": p.audio_features().iter().map(|f| format!("{f:?}")).collect::<Vec<_>>(),
    })
}

fn participant(p: &RemoteParticipant) -> Value {
    let mut attributes: Vec<(String, String)> = p.attributes().into_iter().collect();
    attributes.sort();
    json!({
        "ev": "participant",
        "identity": p.identity().as_str(),
        "name": p.name(),
        "metadata": p.metadata(),
        "attributes": attributes,
        "kind": format!("{:?}", p.kind()),
        "permission": p.permission().map(|x| json!({
            "can_subscribe": x.can_subscribe, "can_publish": x.can_publish,
            "can_publish_data": x.can_publish_data, "hidden": x.hidden,
            "can_update_metadata": x.can_update_metadata,
            "can_publish_sources": x.can_publish_sources,
        })),
        "is_encrypted": p.is_encrypted(),
    })
}

async fn listen(track: RemoteAudioTrack, identity: String, out: Arc<Out>) {
    let mut stream = NativeAudioStream::new(track.rtc_track(), signal::RATE as i32, 2);
    let mut window: Vec<i16> = Vec::with_capacity(signal::SLOT * 2);
    while let Some(frame) = stream.next().await {
        window.extend_from_slice(&frame.data);
        while window.len() >= signal::SLOT * 2 {
            let mut v = analyse(&window[..signal::SLOT * 2]);
            v["identity"] = json!(identity);
            out.line(v);
            window.drain(..signal::SLOT * 2);
        }
    }
}

/// Publishes a 440 Hz tone (about -9 dBFS, mono) for `ms` milliseconds
/// and takes the track away again.
async fn speak(room: Arc<Room>, ms: u64, out: Arc<Out>) {
    let source = NativeAudioSource::new(AudioSourceOptions::default(), signal::RATE, 1, 0);
    let track =
        LocalAudioTrack::create_audio_track("probe", RtcAudioSource::Native(source.clone()));
    let options = TrackPublishOptions {
        source: TrackSource::Microphone,
        ..Default::default()
    };
    let publication = match room
        .local_participant()
        .publish_track(LocalTrack::Audio(track), options)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            out.line(json!({"ev": "speak_failed", "error": e.to_string()}));
            return;
        }
    };
    let per_frame = (signal::RATE / 100) as usize;
    let w = 2.0 * std::f64::consts::PI * 440.0 / f64::from(signal::RATE);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(10));
    for n in 0..ms / 10 {
        tick.tick().await;
        let data: Vec<i16> = (0..per_frame)
            .map(|i| {
                let t = (n as usize * per_frame + i) as f64;
                (0.35 * (w * t).sin() * 32767.0) as i16
            })
            .collect();
        let frame = AudioFrame {
            data: data.into(),
            sample_rate: signal::RATE,
            num_channels: 1,
            samples_per_channel: per_frame as u32,
        };
        let _ = source.capture_frame(&frame).await;
    }
    let _ = room
        .local_participant()
        .unpublish_track(&publication.sid())
        .await;
    out.line(json!({"ev": "spoke", "ms": ms}));
}

fn key_options() -> KeyProviderOptions {
    KeyProviderOptions {
        ratchet_window_size: 0,
        ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
        failure_tolerance: -1,
        key_ring_size: 256,
        key_derivation_algorithm: KeyDerivationAlgorithm::PBKDF2,
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [url, token, passphrase, index] = args.as_slice() else {
        eprintln!("usage: music-subscriber <ws-url> <token> <passphrase> <key-index>");
        std::process::exit(2);
    };
    let index: i32 = index.parse().expect("key index");
    let out = Arc::new(Out(Instant::now()));

    // Slot 0 holds a key nobody uses; the real key goes where the server
    // said it is.
    let keys = KeyProvider::with_shared_key(key_options(), NOT_THE_KEY.to_vec());
    keys.set_shared_key(passphrase.as_bytes().to_vec(), index);

    let mut options = RoomOptions::default();
    options.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: keys.clone(),
    });
    let (room, mut events) = match Room::connect(url, token, options).await {
        Ok(r) => r,
        Err(e) => {
            out.line(json!({"ev": "connect_failed", "error": e.to_string()}));
            std::process::exit(1);
        }
    };
    let room = Arc::new(room);
    out.line(json!({
        "ev": "connected", "room": room.name(),
        "identity": room.local_participant().identity().as_str(),
        "single_pc": room.is_single_peer_connection_active(),
    }));
    for (_, p) in room.remote_participants() {
        out.line(participant(&p));
        for (_, publication_) in p.track_publications() {
            let mut v = publication(&publication_, &p);
            v["ev"] = json!("track_published");
            out.line(v);
        }
    }

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = cmd_tx.send(v);
            }
        }
        let _ = cmd_tx.send(json!({"cmd": "quit"}));
    });

    let mut readers = std::collections::HashMap::<String, tokio::task::JoinHandle<()>>::new();
    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd["cmd"].as_str().unwrap_or("") {
                    "quit" => break,
                    "mark" => out.line(json!({"ev": "mark", "label": cmd["label"]})),
                    "speak" => {
                        let ms = cmd["ms"].as_u64().unwrap_or(1500);
                        tokio::spawn(speak(room.clone(), ms, out.clone()));
                    }
                    "key" => {
                        let p = cmd["passphrase"].as_str().unwrap_or("");
                        let i = cmd["index"].as_i64().unwrap_or(0) as i32;
                        keys.set_shared_key(p.as_bytes().to_vec(), i);
                        // Slots that must no longer decrypt anything.
                        for old in cmd["clear"].as_array().into_iter().flatten() {
                            let old = old.as_i64().unwrap_or(0) as i32;
                            if old != i {
                                keys.set_shared_key(NOT_THE_KEY.to_vec(), old);
                            }
                        }
                        out.line(json!({"ev": "key_set", "index": i}));
                    }
                    "stats" => {
                        let mut inbound = Vec::new();
                        let mut codecs = Vec::new();
                        if let Ok(stats) = room.get_stats().await {
                            for s in stats.subscriber_stats.iter().chain(&stats.publisher_stats) {
                                match s {
                                    RtcStats::InboundRtp(i) if i.stream.kind == "audio" => inbound.push(json!({
                                        "packets_received": i.received.packets_received,
                                        "packets_lost": i.received.packets_lost,
                                        "jitter": i.received.jitter,
                                        "bytes_received": i.inbound.bytes_received,
                                        "total_samples_received": i.inbound.total_samples_received,
                                        "concealed_samples": i.inbound.concealed_samples,
                                        "silent_concealed_samples": i.inbound.silent_concealed_samples,
                                        "concealment_events": i.inbound.concealment_events,
                                        "inserted_samples_for_deceleration": i.inbound.inserted_samples_for_deceleration,
                                        "removed_samples_for_acceleration": i.inbound.removed_samples_for_acceleration,
                                        "total_samples_duration": i.inbound.total_samples_duration,
                                    })),
                                    RtcStats::Codec(c) if c.codec.mime_type.starts_with("audio/") => codecs.push(json!({
                                        "mime_type": c.codec.mime_type, "channels": c.codec.channels,
                                        "clock_rate": c.codec.clock_rate, "fmtp": c.codec.sdp_fmtp_line,
                                        "payload_type": c.codec.payload_type,
                                    })),
                                    _ => {}
                                }
                            }
                        }
                        out.line(json!({"ev": "stats", "label": cmd["label"], "inbound": inbound, "codecs": codecs}));
                    }
                    _ => {}
                }
            }
            event = events.recv() => {
                let Some(event) = event else { break };
                match event {
                    RoomEvent::ParticipantConnected(p) => out.line(participant(&p)),
                    RoomEvent::ParticipantDisconnected(p) => out.line(json!({
                        "ev": "participant_left", "identity": p.identity().as_str(),
                        "reason": format!("{:?}", p.disconnect_reason()),
                    })),
                    RoomEvent::TrackPublished { publication: publication_, participant: p } => {
                        let mut v = publication(&publication_, &p);
                        v["ev"] = json!("track_published");
                        out.line(v);
                    }
                    RoomEvent::TrackUnpublished { publication: publication_, participant: p } => {
                        let mut v = publication(&publication_, &p);
                        v["ev"] = json!("track_unpublished");
                        out.line(v);
                    }
                    RoomEvent::TrackSubscribed { track, publication: publication_, participant: p } => {
                        let mut v = publication(&publication_, &p);
                        v["ev"] = json!("track_subscribed");
                        // With a track: a participant without one is not
                        // "encrypted" yet, whatever it will publish.
                        v["participant_is_encrypted"] = json!(p.is_encrypted());
                        out.line(v);
                        if let RemoteTrack::Audio(audio) = track {
                            let reader = tokio::spawn(listen(audio, p.identity().as_str().to_string(), out.clone()));
                            // One reader per track: the one of a track that is
                            // gone would go on reporting silence.
                            if let Some(old) = readers.insert(publication_.sid().to_string(), reader) {
                                old.abort();
                            }
                        }
                    }
                    RoomEvent::TrackUnsubscribed { publication: publication_, participant: p, .. } => {
                        let mut v = publication(&publication_, &p);
                        v["ev"] = json!("track_unsubscribed");
                        out.line(v);
                        if let Some(reader) = readers.remove(&publication_.sid().to_string()) {
                            reader.abort();
                        }
                    }
                    RoomEvent::TrackSubscriptionFailed { participant: p, error, .. } => out.line(json!({
                        "ev": "track_subscription_failed", "identity": p.identity().as_str(), "error": format!("{error:?}"),
                    })),
                    RoomEvent::TrackMuted { participant: p, .. } => out.line(json!({"ev": "track_muted", "identity": p.identity().as_str()})),
                    RoomEvent::TrackUnmuted { participant: p, .. } => out.line(json!({"ev": "track_unmuted", "identity": p.identity().as_str()})),
                    RoomEvent::ParticipantMetadataChanged { participant: p, metadata, .. } => out.line(json!({
                        "ev": "metadata_changed", "identity": p.identity().as_str(), "metadata": metadata,
                    })),
                    RoomEvent::ParticipantNameChanged { participant: p, name, .. } => out.line(json!({
                        "ev": "name_changed", "identity": p.identity().as_str(), "name": name,
                    })),
                    RoomEvent::ActiveSpeakersChanged { speakers } => out.line(json!({
                        "ev": "speakers",
                        "identities": speakers.iter().map(|p| p.identity().as_str().to_string()).collect::<Vec<_>>(),
                    })),
                    RoomEvent::E2eeStateChanged { participant: p, state } => out.line(json!({
                        "ev": "e2ee", "identity": p.identity().as_str(), "state": format!("{state:?}"),
                    })),
                    RoomEvent::Disconnected { reason } => {
                        out.line(json!({"ev": "disconnected", "reason": format!("{reason:?}")}));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    let _ = room.close().await;
    out.line(json!({"ev": "closed"}));
    std::process::exit(0);
}
