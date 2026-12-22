//! Dev only, never shipped: the music publisher's engine (src/music/lk)
//! against a real LiveKit, to be compared with tools/lk-join-ref.go, which
//! does the same with the Go bot's SDK.
//!
//!   cargo run --release --offline --features dev-examples --example lk-join -- \
//!     join <ws-url> <key> <secret> <room> <identity> <seconds> <out-dir> [publish]
//!   ... -- fail <ws-url> <token> [give up after ms] [the caller's deadline in ms]
//!
//! `join` prints `key<TAB>value` lines and writes the descriptions it sent
//! to <out-dir>; `publish` adds the music track and sends a silent Opus
//! frame every 20 ms, so that sender reports go out. `fail` prints the
//! error of a join and how long it took.
//!
//! The server is a binary without a library, so its modules are compiled
//! in here by path; they are the same files.
#![allow(
    dead_code,
    unused_imports,
    unused_macros,
    unfulfilled_lint_expectations
)]

#[path = "../src/admin/mod.rs"]
mod admin;
#[path = "../src/audit.rs"]
mod audit;
#[path = "../src/auth/mod.rs"]
mod auth;
#[path = "../src/bcrypt.rs"]
mod bcrypt;
#[rustfmt::skip]
#[path = "../src/blowfish_tables.rs"]
mod blowfish_tables;
#[path = "../src/bots/mod.rs"]
mod bots;
#[path = "../src/campaign/mod.rs"]
mod campaign;
#[path = "../src/cookies.rs"]
mod cookies;
#[path = "../src/db.rs"]
mod db;
#[path = "../src/devices/mod.rs"]
mod devices;
#[path = "../src/diagnostics/mod.rs"]
mod diagnostics;
#[path = "../src/dms/mod.rs"]
mod dms;
#[path = "../src/duration.rs"]
mod duration;
#[path = "../src/e2ee/mod.rs"]
mod e2ee;
#[path = "../src/email/mod.rs"]
mod email;
#[path = "../src/export/mod.rs"]
mod export;
#[path = "../src/frontend.rs"]
mod frontend;
#[path = "../src/game/mod.rs"]
mod game;
#[path = "../src/gocrypto.rs"]
mod gocrypto;
#[path = "../src/gohttp/mod.rs"]
mod gohttp;
#[path = "../src/gojson.rs"]
mod gojson;
#[path = "../src/goresp.rs"]
mod goresp;
#[path = "../src/gotime.rs"]
mod gotime;
#[path = "../src/groups/mod.rs"]
mod groups;
#[path = "../src/handlers/mod.rs"]
mod handlers;
// hub.rs has its own modules in hub/: it is found the ordinary way, through
// a parent whose directory is src.
#[path = "../src"]
mod src {
    pub(crate) mod hub;
}
use src::hub;
#[path = "../src/jwt.rs"]
mod jwt;
#[path = "../src/landing.rs"]
mod landing;
#[path = "../src/linger.rs"]
mod linger;
#[path = "../src/localtime.rs"]
mod localtime;
#[path = "../src/logx.rs"]
mod logx;
#[path = "../src/maintenance.rs"]
mod maintenance;
#[path = "../src/media/mod.rs"]
mod media;
#[path = "../src/messages/mod.rs"]
mod messages;
#[path = "../src/migrate.rs"]
mod migrate;
#[path = "../src/msgextras/mod.rs"]
mod msgextras;
#[path = "../src/music/mod.rs"]
mod music;
#[path = "../src/mux.rs"]
mod mux;
#[path = "../src/nethttp.rs"]
mod nethttp;
#[path = "../src/notifications/mod.rs"]
mod notifications;
#[path = "../src/ops/mod.rs"]
mod ops;
#[path = "../src/owner.rs"]
mod owner;
#[path = "../src/ownership/mod.rs"]
mod ownership;
#[path = "../src/p2p/mod.rs"]
mod p2p;
#[path = "../src/permcache.rs"]
mod permcache;
#[path = "../src/pprof.rs"]
mod pprof;
#[path = "../src/ratelimit.rs"]
mod ratelimit;
#[path = "../src/redact.rs"]
mod redact;
#[path = "../src/routes.rs"]
mod routes;
#[rustfmt::skip]
#[path = "../src/routes_table.rs"]
mod routes_table;
#[path = "../src/servecontent.rs"]
mod servecontent;
#[path = "../src/servers/mod.rs"]
mod servers;
#[path = "../src/shutdown.rs"]
mod shutdown;
#[path = "../src/social/mod.rs"]
mod social;
#[path = "../src/spam/mod.rs"]
mod spam;
#[path = "../src/startup.rs"]
mod startup;
#[path = "../src/state.rs"]
mod state;
#[path = "../src/strconv_print.rs"]
mod strconv_print;
#[rustfmt::skip]
#[path = "../src/unicode_cf.rs"]
mod unicode_cf;
#[path = "../src/uploads/mod.rs"]
mod uploads;
#[path = "../src/users/mod.rs"]
mod users;
#[path = "../src/voice/mod.rs"]
mod voice;
#[path = "../src/web.rs"]
mod web;

use music::lk::engine::{ConnectParams, Engine, EngineEvents};
use music::lk::{proto, ws};
use music::service::CallerCtx;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{RTCPeerConnectionState, RTCStatsReportEntry, StatsSelector};

fn fatal(message: &str) -> ! {
    eprintln!("FATAL {message}");
    std::process::exit(1);
}

struct Log {
    t0: Instant,
    room: Mutex<Option<proto::JoinResponse>>,
}

impl Log {
    fn say(&self, key: &str, value: impl std::fmt::Display) {
        println!("{key}\t{value}");
    }
}

impl EngineEvents for Log {
    fn on_room_joined(&self, j: &proto::JoinResponse) {
        self.say("subscriber_primary", j.subscriber_primary);
        self.say("fast_publish", j.fast_publish);
        self.say(
            "server_version",
            &j.server_info.clone().unwrap_or_default().version,
        );
        *self.room.lock().unwrap() = Some(j.clone());
    }
    fn on_disconnected(&self, reason: i32) {
        self.say("disconnected", reason);
    }
    fn on_connection_state(&self, target: u64, state: RTCPeerConnectionState) {
        let ms = self.t0.elapsed().as_millis();
        eprintln!("[{ms:>6}] connection {target}: {state}");
    }
    fn on_media_track(&self, track: Arc<dyn TrackRemote>) {
        println!("remote_track\t1");
        tokio::spawn(async move {
            while let Some(e) = track.poll().await {
                if matches!(e, TrackRemoteEvent::OnEnded) {
                    break;
                }
            }
        });
    }
}

fn params() -> ConnectParams {
    ConnectParams {
        dialer: ws::Dialer {
            proxies: ws::Proxies::None,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn without_candidates(sdp: &str) -> String {
    sdp.lines()
        .filter(|l| !l.starts_with("a=candidate:") && !l.starts_with("a=end-of-candidates"))
        .map(|l| format!("{}\r\n", l.trim_end()))
        .collect()
}

async fn join(a: &[String]) {
    let [url, key, secret, room, identity, seconds, out] = &a[..7] else {
        fatal("join: 7 arguments");
    };
    let publish = a.get(7).is_some_and(|p| p == "publish");
    let grant = voice::livekit::VideoGrant {
        room_join: true,
        room: room.clone(),
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(false),
        ..Default::default()
    };
    let token =
        voice::livekit::access_token(key, secret, identity, "MusicBot", &grant, 86400).unwrap();
    let log = Arc::new(Log {
        t0: Instant::now(),
        room: Mutex::new(None),
    });
    let e = Engine::new(url, &token, params(), log.clone());
    let t0 = Instant::now();
    if let Err(err) = e.join(&CallerCtx::default()).await {
        log.say("join_error", &err.text);
        log.say("ms", t0.elapsed().as_millis());
        std::process::exit(2);
    }
    log.say("joined", true);
    log.say("ms", t0.elapsed().as_millis());
    let (p, s) = (e.publisher().await.unwrap(), e.subscriber().await.unwrap());
    log.say("subscriber_connected_at_return", s.is_connected());
    log.say("publisher_connected_at_return", p.is_connected());
    std::fs::create_dir_all(out).unwrap();
    // The first offer goes out 20 ms after the join response.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let save = async |name: &str, sdp: Option<String>| {
        if let Some(sdp) = sdp {
            std::fs::write(format!("{out}/{name}.sdp"), without_candidates(&sdp)).unwrap();
        }
    };
    log.say("has_publish", e.has_publish());
    let local = |t: Arc<music::lk::pc::PcTransport>| async move {
        t.pc().local_description().await.map(|d| d.sdp)
    };
    save("first-offer", local(p.clone()).await).await;
    save("answer", local(s.clone()).await).await;

    let mut writer = None;
    if publish {
        let ssrc = 0x4d55_5349;
        let (stream, cid) = (
            "ST_lkjoinexample".to_string(),
            "TR_lkjoinexample".to_string(),
        );
        let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            stream,
            cid.clone(),
            cid.clone(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: RTCRtpCodec {
                    mime_type: "audio/opus".into(),
                    clock_rate: 48000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                    rtcp_feedback: vec![],
                },
                ..Default::default()
            }],
        )));
        let published = e.register_track_published(&cid);
        p.add_audio_track(track.clone()).await.unwrap();
        let add = proto::add_track(&proto::AddTrackRequest::music(&cid));
        e.signal().send(&add).await.unwrap();
        p.negotiate();
        let info = tokio::time::timeout(Duration::from_secs(10), published).await;
        log.say("published", matches!(info, Ok(Ok(Some(_)))));
        while !p.is_connected() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        save("audio-offer", local(p.clone()).await).await;
        writer = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            let mut n = 0u32;
            loop {
                tick.tick().await;
                let packet = rtc::rtp::Packet {
                    header: rtc::rtp::header::Header {
                        version: 2,
                        marker: n == 0,
                        payload_type: 111,
                        sequence_number: n as u16,
                        timestamp: n.wrapping_mul(960),
                        ssrc,
                        ..Default::default()
                    },
                    payload: vec![0xf8, 0xff, 0xfe].into(),
                };
                let _ = track.write_rtp(packet).await;
                n += 1;
            }
        }));
    }

    tokio::time::sleep(Duration::from_secs_f64(seconds.parse().unwrap())).await;
    for (name, t) in [("publisher", &p), ("subscriber", &s)] {
        let report = t.pc().get_stats(Instant::now(), StatsSelector::None).await;
        for entry in report.iter() {
            if let RTCStatsReportEntry::Transport(x) = entry {
                let v = format!("{:?} {} {}", x.dtls_role, x.dtls_cipher, x.srtp_cipher);
                log.say(&format!("{name}_transport"), v);
            }
        }
    }
    let channels: Vec<String> = e
        .data_channels()
        .iter()
        .map(|(t, l, _)| format!("{t}:{l}"))
        .collect();
    log.say("data_channels", channels.join(" "));
    if let Some(w) = writer {
        w.abort();
    }
    e.disconnect().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    log.say("signal_ended", !e.signal().is_started());
}

async fn fail(a: &[String]) {
    let log = Arc::new(Log {
        t0: Instant::now(),
        room: Mutex::new(None),
    });
    let e = Engine::new(&a[0], &a[1], params(), log);
    let limit = a.get(2).map_or(30_000, |m| m.parse().unwrap());
    let t0 = Instant::now();
    let ctx = a.get(3).map_or_else(CallerCtx::default, |m| {
        CallerCtx::with_timeout(Duration::from_millis(m.parse().unwrap()))
    });
    let r = tokio::time::timeout(Duration::from_millis(limit), e.join(&ctx)).await;
    let ms = t0.elapsed().as_millis();
    match r {
        Err(_) => println!("pending\t{ms}"),
        Ok(Ok(())) => println!("joined\t{ms}"),
        Ok(Err(e)) => println!("error\t{}\t{ms}", e.text),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("join") => join(&args[1..]).await,
        Some("fail") => fail(&args[1..]).await,
        _ => fatal("usage: lk-join join|fail ..."),
    }
}
