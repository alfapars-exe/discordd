//! Dev only, never shipped: the music publisher's engine (src/music/lk)
//! against a real LiveKit, to be compared with tools/lk-join-ref.go, which
//! does the same with the Go bot's SDK.
//!
//!   cargo run --release --offline --features dev-examples --example lk-join -- \
//!     join <ws-url> <key> <secret> <room> <identity> <seconds> <out-dir> [publish]
//!   ... -- fail <ws-url> <token> [give up after ms] [the caller's deadline in ms]
//!
//! `join` prints `key<TAB>value` lines and writes the descriptions it sent
//! to <out-dir>; `publish` publishes the music track as the bot does and
//! sends a silent Opus frame every 20 ms. The receiver reports sent about
//! the room's other tracks are summed up at the end. `fail` prints the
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
#[path = "../src/conn_head.rs"]
mod conn_head;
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
#[path = "../src/gofs.rs"]
mod gofs;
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
#[path = "../src/netip.rs"]
mod netip;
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
#[path = "../src/pgconfig.rs"]
mod pgconfig;
#[path = "../src/pgconn.rs"]
mod pgconn;
#[path = "../src/pgroots.rs"]
mod pgroots;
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
#[path = "../src/sentry.rs"]
mod sentry;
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
use music::lk::pump::{FRAME, FrameEncryptor, TrackSink};
use music::lk::track::MusicTrack;
use music::lk::{proto, ws};
use music::service::CallerCtx;
use rtc::interceptor::{Interceptor, Packet, Slot, StreamInfo, TaggedPacket};
use rtc::rtcp::receiver_report::ReceiverReport;
use rtc::sansio::Protocol;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use webrtc::media_stream::track_remote::TrackRemote;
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
    // As the bot: nobody reads it.
    fn on_media_track(&self, _: Arc<dyn TrackRemote>) {
        println!("remote_track\t1");
    }
}

/// The receiver reports the connections send: ssrc, highest sequence
/// number, fraction lost, total lost, jitter.
#[derive(Default)]
struct Reports(Mutex<Vec<[u32; 5]>>);

struct Watch(Arc<Reports>, VecDeque<TaggedPacket>, VecDeque<TaggedPacket>);

impl Protocol<TaggedPacket, TaggedPacket, ()> for Watch {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, m: TaggedPacket) -> Result<(), Self::Error> {
        self.1.push_back(m);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.1.pop_front()
    }
    fn handle_write(&mut self, m: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &m.message.packet {
            for p in packets {
                if let Some(r) = p.as_any().downcast_ref::<ReceiverReport>() {
                    self.0.0.lock().unwrap().extend(r.reports.iter().map(|b| {
                        [
                            b.ssrc,
                            b.last_sequence_number,
                            b.fraction_lost.into(),
                            b.total_lost,
                            b.jitter,
                        ]
                    }));
                }
            }
        }
        self.2.push_back(m);
        Ok(())
    }
    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.2.pop_front()
    }
}

impl Interceptor for Watch {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
}

struct Plain;
impl FrameEncryptor for Plain {
    fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        Ok(payload.to_vec())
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
    let reports = Arc::new(Reports::default());
    let watched = reports.clone();
    let params = ConnectParams {
        extra_interceptors: Some(Arc::new(move |r| {
            let w = Watch(watched.clone(), VecDeque::new(), VecDeque::new());
            r.with(Slot::from(100), w)
        })),
        ..params()
    };
    let e = Engine::new(url, &token, params, log.clone());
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

    let stop = Arc::new(AtomicBool::new(false));
    let mut writer = None;
    if publish {
        let track = MusicTrack::new(Box::new(Plain));
        log.say("published", e.publish_track(&track).await.is_ok());
        while !p.is_connected() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        save("audio-offer", local(p.clone()).await).await;
        while !e.gate().ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ended = stop.clone();
        writer = Some(std::thread::spawn(move || {
            let mut song = track.output();
            let mut at = Instant::now();
            while !ended.load(Ordering::SeqCst) {
                song.write_sample(&[0xf8, 0xff, 0xfe], FRAME).unwrap();
                song.flush();
                at += FRAME;
                std::thread::sleep(at.saturating_duration_since(Instant::now()));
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
    // What the server is told of each track, without the ssrc and the
    // number itself: how many numbers, the largest figures.
    let all = reports.0.lock().unwrap().clone();
    let mut ssrcs: Vec<u32> = all.iter().map(|r| r[0]).collect();
    ssrcs.sort();
    ssrcs.dedup();
    for ssrc in ssrcs {
        let of: Vec<_> = all.iter().filter(|r| r[0] == ssrc).collect();
        let mut highest: Vec<u32> = of.iter().map(|r| r[1]).collect();
        highest.dedup();
        let max = |i: usize| of.iter().map(|r| r[i]).max().unwrap_or(0);
        eprintln!("receiver reports of {ssrc}: {}", of.len());
        let v = format!(
            "highest_changes={} fraction={} lost={} jitter={}",
            highest.len() - 1,
            max(2),
            max(3),
            max(4)
        );
        log.say("receiver_reports", v);
    }
    stop.store(true, Ordering::SeqCst);
    if let Some(w) = writer {
        let _ = tokio::task::spawn_blocking(move || w.join()).await;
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
