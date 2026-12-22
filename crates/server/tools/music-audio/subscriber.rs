//! A listener for the music audio tests (contract/parity/music-audio.mjs):
//! it joins a LiveKit room the way a client does, with the token and the
//! E2EE key the server handed that client, and writes what it observes as
//! JSON lines on stdout. It runs on webrtc-rs with the server's own
//! signalling (lib.rs) and decodes with libopus.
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
//! - `packet`: one per received RTP packet: `n` (its number in the track),
//!   `seq`/`dseq`, `ts`/`dts`, `marker`, `pt`, `x` and `ext` (header
//!   extension ids), `at_us` (when it was read from the socket, Unix
//!   microseconds), `len`, the trailer (`kid`, `iv_len`, `iv_new`: the IV
//!   was not seen before), `toc`, and of the decrypted Opus packet
//!   `plain_len`, `plain_toc` and `sha` (SHA-256; null: no key opened it).
//!   A packet that came before its key is written when the key comes
//!   (`late`), so sort by `n`; a frame the server injected has `sif` and no
//!   number;
//! - `stats`: the tracks received now (packets, losses, bytes, counted
//!   here) and the Opus codec of each as the server's offer and our answer
//!   have it, on request.
//!
//! `MUSIC_AUDIO_LISTENER_LOG` names a file that gets a copy of every line;
//! with `MUSIC_AUDIO_LISTENER_RAW` set, `packet` lines carry the frame as
//! received (`raw`) and `raw_key` / `raw_trailer` lines what opens it, so
//! that Go's SDK can do the same (tools/lk-packets-ref.go).
//!
//! Commands on stdin, one JSON object per line: `{"cmd":"key",
//! "passphrase":"...","index":1,"clear":[0]}` (a rotated key; the cleared
//! slots stop decrypting), `{"cmd":"mark",
//! "label":"..."}` (a line with `at_us`, on the packets' clock), `{"cmd":"stats"}`, `{"cmd":"speak","ms":1500}` (the
//! listener itself publishes a tone for that long, so that a test can see
//! that this room reports speakers at all; ends with a `spoke` line),
//! `{"cmd":"quit"}`.

use hichat_music_audio_tools::listener::keys::{KeyRing, NOT_THE_KEY, derive_key};
use hichat_music_audio_tools::listener::probe;
use hichat_music_audio_tools::listener::room::{Events, Room, opus_of, read_all};
use hichat_music_audio_tools::lk::engine::{ConnectParams, Engine};
use hichat_music_audio_tools::lk::ws;
use hichat_music_audio_tools::service::CallerCtx;
use serde_json::{Value, json};
use std::sync::Arc;

/// The Opus codec of every received track, as offered and as answered.
async fn codecs(engine: &Arc<Engine>, room: &Room) -> Vec<Value> {
    let Some(subscriber) = engine.subscriber().await else {
        return Vec::new();
    };
    let offer = subscriber.pc().remote_description().await;
    let answer = subscriber.pc().local_description().await;
    let mut out = Vec::new();
    for sid in room.subscribed_tracks() {
        let Some((mid, offered)) = offer
            .as_ref()
            .and_then(|d| opus_of(&d.sdp, Some(&sid), None))
        else {
            continue;
        };
        out.push(offered);
        if let Some((_, answered)) = answer
            .as_ref()
            .and_then(|d| opus_of(&d.sdp, None, Some(&mid)))
        {
            out.push(answered);
        }
    }
    out
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [url, token, passphrase, index] = args.as_slice() else {
        eprintln!("usage: music-subscriber <ws-url> <token> <passphrase> <key-index>");
        std::process::exit(2);
    };
    let index: u32 = index.parse().expect("key index");
    let other = derive_key(NOT_THE_KEY);
    let keys = Arc::new(KeyRing::new(other, derive_key(passphrase), index));
    let room = Room::new(keys.clone());
    room.raw_key(passphrase, index);
    let params = ConnectParams {
        dialer: ws::Dialer {
            proxies: ws::Proxies::None,
            ..ws::Dialer::default()
        },
        extra_interceptors: Some(read_all(room.arrivals.clone())),
        ..ConnectParams::default()
    };
    let engine = Engine::new(url, token, params, Arc::new(Events(room.clone())));
    if let Err(e) = engine.join(&CallerCtx::default()).await {
        room.out
            .first(json!({"ev": "connect_failed", "error": e.text}));
        std::process::exit(1);
    }
    room.connected();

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

    loop {
        let cmd = tokio::select! {
            cmd = cmd_rx.recv() => cmd,
            _ = room.gone.notified() => None,
        };
        let Some(cmd) = cmd else { break };
        match cmd["cmd"].as_str().unwrap_or("") {
            "quit" => break,
            "mark" => room.out.line(json!({"ev": "mark", "label": cmd["label"], "at_us": room.unix_us(std::time::Instant::now())})),
            "speak" => {
                let ms = cmd["ms"].as_u64().unwrap_or(1500);
                let (engine, room) = (engine.clone(), room.clone());
                tokio::spawn(async move {
                    room.out
                        .line(match probe::speak(&engine, room.keys.clone(), ms).await {
                            Ok(()) => json!({"ev": "spoke", "ms": ms}),
                            Err(e) => json!({"ev": "speak_failed", "error": e}),
                        });
                });
            }
            "key" => {
                let passphrase = cmd["passphrase"].as_str().unwrap_or("");
                let key = derive_key(passphrase);
                let i = cmd["index"].as_u64().unwrap_or(0) as u32;
                room.raw_key(passphrase, i);
                // Slots that must no longer decrypt anything.
                let clear: Vec<u32> = cmd["clear"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| v.as_u64().unwrap_or(0) as u32)
                    .collect();
                keys.set(key, i, &clear, other);
                room.out.line(json!({"ev": "key_set", "index": i}));
                room.open_late(false);
            }
            "stats" => {
                let codecs = codecs(&engine, &room).await;
                room.out.line(json!({
                    "ev": "stats", "label": cmd["label"],
                    "inbound": room.inbound(), "codecs": codecs,
                }));
            }
            _ => {}
        }
    }
    room.open_late(true);
    engine.disconnect().await;
    // The Leave is written; what closes behind it is not waited for.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    room.out.line(json!({"ev": "closed"}));
    std::process::exit(0);
}
