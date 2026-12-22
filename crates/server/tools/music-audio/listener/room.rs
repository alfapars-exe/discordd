//! The room as the listener sees it: who is in it, what they publish, what
//! arrives. Written as one JSON line per observation (subscriber.rs).

use super::keys::KeyRing;
use super::playout::{Frame, Playout};
use super::record::{self, Header, Recorder};
use super::tone;
use crate::lk::e2ee::GcmFrameDecryptor;
use crate::lk::engine::EngineEvents;
use crate::lk::pc::RegistryHook;
use crate::lk::proto::{JoinResponse, ParticipantInfo, Response, TrackInfo, enum_name};
use crate::lk::unread::Unread;
use crate::wire::Fields;
use rtc::interceptor::{Interceptor, Packet, StreamInfo, TaggedPacket};
use rtc::sansio::Protocol;
use rtc::shared::error::Error;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};

/// livekit.ParticipantInfo.State DISCONNECTED.
const DISCONNECTED: i32 = 3;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Standard output, each line with `t`, the milliseconds since start.
/// Lines wait until the room is `connected`, which is the first of them.
/// `MUSIC_AUDIO_LISTENER_LOG` names a file that gets a copy.
pub struct Out {
    start: Instant,
    copy: Option<std::fs::File>,
    waiting: Mutex<Option<Vec<Value>>>,
}

impl Out {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Out {
        Out {
            start: Instant::now(),
            copy: std::env::var_os("MUSIC_AUDIO_LISTENER_LOG")
                .map(|p| std::fs::File::create(p).expect("the listener log")),
            waiting: Mutex::new(Some(Vec::new())),
        }
    }

    fn write(&self, mut v: Value) {
        v["t"] = json!(self.start.elapsed().as_millis() as u64);
        println!("{v}");
        if let Some(mut f) = self.copy.as_ref() {
            let _ = writeln!(f, "{v}");
        }
    }

    pub fn line(&self, v: Value) {
        let mut w = lock(&self.waiting);
        match w.as_mut() {
            Some(lines) => lines.push(v),
            None => self.write(v),
        }
    }

    /// The first line, then what waited for it.
    pub fn first(&self, v: Value) {
        let mut w = lock(&self.waiting);
        self.write(v);
        for v in w.take().into_iter().flatten() {
            self.write(v);
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An enum value the way the LiveKit Rust SDK's Debug prints it:
/// `TF_NO_DTX` is `TfNoDtx`.
pub fn camel(name: &str) -> String {
    name.split('_')
        .map(|w| {
            let (a, b) = w.split_at(w.len().min(1));
            a.to_uppercase() + &b.to_lowercase()
        })
        .collect()
}

fn enum_text(of: &str, v: i32) -> String {
    camel(&enum_name(of, v))
}

/// A repeated enum field, packed or not.
pub fn repeated(f: &Fields, number: u64) -> Vec<i32> {
    let mut out = Vec::new();
    for x in f.0.iter().filter(|x| x.number == number) {
        if x.wire == 0 {
            out.push(x.varint as i32);
            continue;
        }
        let (mut v, mut shift) = (0u64, 0);
        for b in &x.bytes {
            v |= u64::from(b & 0x7f) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                out.push(v as i32);
                (v, shift) = (0, 0);
            }
        }
    }
    out
}

fn publication(t: &TrackInfo, identity: &str) -> Value {
    let raw = Fields::decode(&t.raw).unwrap_or_default();
    json!({
        "identity": identity,
        "sid_prefix": t.sid.chars().take(3).collect::<String>(),
        "name": t.name,
        "kind": enum_text("livekit.TrackType", t.kind),
        "source": enum_text("livekit.TrackSource", t.source),
        "mime_type": t.mime_type,
        "muted": t.muted,
        "simulcasted": raw.flag(7),
        "encryption": enum_text("livekit.Encryption.Type", t.encryption),
        "audio_features": repeated(&raw, 19).into_iter()
            .map(|f| enum_text("livekit.AudioTrackFeature", f)).collect::<Vec<_>>(),
    })
}

fn participant(p: &ParticipantInfo) -> Value {
    json!({
        "ev": "participant",
        "identity": p.identity,
        "name": p.name,
        "metadata": p.metadata,
        "attributes": p.attributes,
        "kind": enum_text("livekit.ParticipantInfo.Kind", p.kind),
        "permission": p.permission.as_ref().map(|x| json!({
            "can_subscribe": x.flag(1), "can_publish": x.flag(2),
            "can_publish_data": x.flag(3), "hidden": x.flag(7),
            "can_update_metadata": x.flag(10),
            "can_publish_sources": repeated(x, 9),
        })),
        "is_encrypted": encrypted(p),
    })
}

/// A participant without a track is not "encrypted" yet.
fn encrypted(p: &ParticipantInfo) -> bool {
    !p.tracks.is_empty() && p.tracks.iter().all(|t| t.encryption != 0)
}

/// What the audio thread is told.
enum Heard {
    Start(String, String),
    Packet(String, Instant, u16, Frame),
    End(String),
}

/// Decodes and measures, on a thread of its own: neither may delay the
/// reading of packets, whose times are recorded.
fn audio_thread(rx: mpsc::Receiver<Heard>, out: Arc<Out>) {
    let mut tracks: BTreeMap<String, (String, Playout)> = BTreeMap::new();
    let write = |identity: &str, windows: Vec<Vec<i16>>| {
        for w in windows {
            let mut v = tone::analyse(&w);
            v["identity"] = json!(identity);
            out.line(v);
        }
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Heard::Start(sid, identity)) => {
                tracks.insert(sid, (identity, Playout::new(Instant::now())));
            }
            Ok(Heard::Packet(sid, at, seq, frame)) => {
                if let Some((identity, p)) = tracks.get_mut(&sid) {
                    write(identity, p.packet(at, seq, frame));
                }
            }
            Ok(Heard::End(sid)) => drop(tracks.remove(&sid)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        for (identity, p) in tracks.values_mut() {
            write(identity, p.tick(Instant::now()));
        }
    }
}

/// When each packet was read from the socket, by (ssrc, sequence number).
#[derive(Default)]
pub struct Arrivals(Mutex<HashMap<(u32, u16), Instant>>);

/// Stands where the bot's [`Unread`] stands and lets everything through:
/// the bot reads one packet of a track, the listener reads them all.
struct ReadAll {
    arrivals: Arc<Arrivals>,
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for ReadAll {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Error> {
        if let Packet::Rtp(p) = &msg.message.packet {
            let mut a = lock(&self.arrivals.0);
            // Nobody takes the times of a track that is not read.
            if a.len() > 10_000 {
                a.clear();
            }
            a.insert((p.header.ssrc, p.header.sequence_number), msg.now);
        }
        self.read_queue.push_back(msg);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.read_queue.pop_front()
    }
    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }
    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for ReadAll {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
}

/// ConnectParams.extra_interceptors of the listener.
pub fn read_all(arrivals: Arc<Arrivals>) -> RegistryHook {
    Arc::new(move |registry| {
        registry.with(
            Unread::slot(),
            ReadAll {
                arrivals: arrivals.clone(),
                read_queue: VecDeque::new(),
                write_queue: VecDeque::new(),
            },
        )
    })
}

/// A subscribed track's counters, for `stats`.
#[derive(Clone, Default)]
struct Inbound {
    ssrc: u32,
    packets: u64,
    bytes: u64,
    lost: i64,
    first: Option<i64>,
    highest: i64,
}

struct Subscribed {
    inbound: Inbound,
    reader: Option<tokio::task::AbortHandle>,
}

#[derive(Default)]
struct State {
    me: ParticipantInfo,
    room: String,
    people: BTreeMap<String, ParticipantInfo>,
    subscribed: BTreeMap<String, Subscribed>,
    speakers: Vec<(String, f32)>,
    e2ee: HashMap<String, &'static str>,
    /// Records of frames no key has opened yet.
    unopened: Vec<(Value, Vec<u8>)>,
}

pub struct Room {
    pub out: Arc<Out>,
    pub keys: Arc<KeyRing>,
    pub arrivals: Arc<Arrivals>,
    decryptor: OnceLock<GcmFrameDecryptor>,
    audio: mpsc::Sender<Heard>,
    state: Mutex<State>,
    /// The state changed: a track may have found its publication.
    changed: Notify,
    pub gone: Notify,
    /// Instant 0 on the wall clock.
    epoch: (Instant, SystemTime),
    /// `MUSIC_AUDIO_LISTENER_RAW` is set: the frames as received, the keys
    /// and the injected frames' trailer are written too, for
    /// tools/lk-packets-ref.go. Only for a room of a test.
    raw: bool,
}

impl Room {
    pub fn new(keys: Arc<KeyRing>) -> Arc<Room> {
        let out = Arc::new(Out::new());
        let (audio, rx) = mpsc::channel();
        let to = out.clone();
        std::thread::spawn(move || audio_thread(rx, to));
        Arc::new(Room {
            out,
            keys,
            arrivals: Arc::default(),
            decryptor: OnceLock::new(),
            audio,
            state: Mutex::default(),
            changed: Notify::new(),
            gone: Notify::new(),
            epoch: (Instant::now(), SystemTime::now()),
            raw: std::env::var_os("MUSIC_AUDIO_LISTENER_RAW").is_some(),
        })
    }

    /// The key of a slot, for a raw record.
    pub fn raw_key(&self, passphrase: &str, index: u32) {
        if self.raw {
            self.out
                .line(json!({"ev": "raw_key", "passphrase": passphrase, "index": index}));
        }
    }

    pub fn connected(&self) {
        let v = {
            let s = lock(&self.state);
            json!({"ev": "connected", "room": s.room, "identity": s.me.identity, "single_pc": false})
        };
        self.out.first(v);
    }

    pub fn unix_us(&self, at: Instant) -> u64 {
        (self.epoch.1 + at.saturating_duration_since(self.epoch.0))
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as u64)
    }

    fn update(&self, s: &mut State, p: &ParticipantInfo) {
        if p.sid == s.me.sid {
            return;
        }
        let old = s.people.get(&p.sid).cloned();
        if p.state == DISCONNECTED {
            if let Some(old) = old {
                for t in &old.tracks {
                    self.track_gone(s, t, &old);
                }
                s.people.remove(&p.sid);
                self.out.line(json!({
                    "ev": "participant_left", "identity": p.identity,
                    "reason": enum_text("livekit.DisconnectReason", p.disconnect_reason),
                }));
            }
            return;
        }
        match &old {
            None => self.out.line(participant(p)),
            Some(o) => {
                if o.metadata != p.metadata {
                    self.out.line(json!({
                        "ev": "metadata_changed", "identity": p.identity, "metadata": p.metadata,
                    }));
                }
                if o.name != p.name {
                    self.out.line(json!({
                        "ev": "name_changed", "identity": p.identity, "name": p.name,
                    }));
                }
            }
        }
        let had = old.map(|o| o.tracks).unwrap_or_default();
        for t in &p.tracks {
            match had.iter().find(|o| o.sid == t.sid) {
                None => {
                    let mut v = publication(t, &p.identity);
                    v["ev"] = json!("track_published");
                    self.out.line(v);
                }
                Some(o) if o.muted != t.muted => {
                    let ev = if t.muted {
                        "track_muted"
                    } else {
                        "track_unmuted"
                    };
                    self.out.line(json!({"ev": ev, "identity": p.identity}));
                }
                Some(_) => {}
            }
        }
        for t in had
            .iter()
            .filter(|t| !p.tracks.iter().any(|x| x.sid == t.sid))
        {
            self.track_gone(s, t, p);
        }
        s.people.insert(p.sid.clone(), p.clone());
        self.changed.notify_waiters();
    }

    fn track_gone(&self, s: &mut State, t: &TrackInfo, who: &ParticipantInfo) {
        let mut v = publication(t, &who.identity);
        if let Some(sub) = s.subscribed.remove(&t.sid) {
            if let Some(r) = sub.reader {
                r.abort();
            }
            let _ = self.audio.send(Heard::End(t.sid.clone()));
            v["ev"] = json!("track_unsubscribed");
            self.out.line(v.clone());
        }
        v["ev"] = json!("track_unpublished");
        self.out.line(v);
    }

    fn speakers(&self, changed: &[Fields]) {
        let mut s = lock(&self.state);
        for f in changed {
            let sid = f.string(1);
            s.speakers.retain(|(x, _)| *x != sid);
            if f.flag(3) {
                let level = f.bytes_of(2).try_into().map_or(0.0, f32::from_le_bytes);
                s.speakers.push((sid, level));
            }
        }
        s.speakers.sort_by(|a, b| b.1.total_cmp(&a.1));
        let identities: Vec<String> = s
            .speakers
            .iter()
            .filter_map(|(sid, _)| {
                if *sid == s.me.sid {
                    return Some(s.me.identity.clone());
                }
                s.people.get(sid).map(|p| p.identity.clone())
            })
            .collect();
        self.out
            .line(json!({"ev": "speakers", "identities": identities}));
    }

    /// Reads one remote track to its end.
    async fn read(self: Arc<Room>, track: Arc<dyn TrackRemote>) {
        let sid = track.track_id().await.to_string();
        // The update that announces the publication may come after it.
        let found = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(x) = self.publication_of(&sid) {
                    return x;
                }
                changed.await;
            }
        })
        .await;
        let Ok((who, info)) = found else {
            self.out.line(json!({
                "ev": "track_subscription_failed", "identity": Value::Null,
                "error": format!("no publication {sid}"),
            }));
            return;
        };
        let mut v = publication(&info, &who.identity);
        v["ev"] = json!("track_subscribed");
        v["participant_is_encrypted"] = json!(encrypted(&who));
        self.out.line(v);
        let _ = self
            .audio
            .send(Heard::Start(sid.clone(), who.identity.clone()));
        let mut recorder = Recorder::default();
        while let Some(event) = track.poll().await {
            match event {
                TrackRemoteEvent::OnRtpPacket(p) => self.packet(&sid, &who, &mut recorder, p),
                TrackRemoteEvent::OnEnded => break,
                _ => {}
            }
        }
    }

    fn publication_of(&self, sid: &str) -> Option<(ParticipantInfo, TrackInfo)> {
        lock(&self.state).people.values().find_map(|p| {
            let t = p.tracks.iter().find(|t| t.sid == sid)?;
            Some((p.clone(), t.clone()))
        })
    }

    fn packet(&self, sid: &str, who: &ParticipantInfo, r: &mut Recorder, p: rtc::rtp::Packet) {
        let h = Header {
            ssrc: p.header.ssrc,
            sequence: p.header.sequence_number,
            timestamp: p.header.timestamp,
            marker: p.header.marker,
            payload_type: p.header.payload_type,
            extension: p.header.extension,
            extension_ids: p.header.extensions.iter().map(|e| e.id).collect(),
        };
        let at = lock(&self.arrivals.0)
            .remove(&(h.ssrc, h.sequence))
            .unwrap_or_else(Instant::now);
        let frame: &[u8] = &p.payload;
        let Some(decryptor) = self.decryptor.get() else {
            return;
        };
        let opened = decryptor.decrypt_frame(frame);
        let mut record = r.packet(&h, frame, self.unix_us(at), matches!(opened, Ok(None)));
        record["identity"] = json!(who.identity);
        record["sid"] = json!(sid);
        if self.raw {
            record["raw"] = json!(hex(frame));
        }

        let mut s = lock(&self.state);
        if let Some(sub) = s.subscribed.get_mut(sid) {
            let i = &mut sub.inbound;
            i.ssrc = h.ssrc;
            i.packets += 1;
            i.bytes += frame.len() as u64;
            let seq = match i.first {
                None => i64::from(h.sequence),
                Some(_) => i.highest + i64::from(h.sequence.wrapping_sub(i.highest as u16) as i16),
            };
            i.highest = i.highest.max(seq);
            let first = *i.first.get_or_insert(seq);
            i.lost = i.highest - first + 1 - i.packets as i64;
        }
        let (state, heard) = match opened {
            Ok(Some(opus)) => {
                self.out.line(record::opened(record, Some(&opus)));
                (Some("Ok"), Frame::Opus(opus))
            }
            Ok(None) => {
                self.out.line(record);
                (None, Frame::Injected)
            }
            Err(_) => {
                let missing = frame.last().is_some_and(|kid| !self.keys.holds(*kid));
                // Held until a key opens it: a rotation reaches the
                // listener after the bot.
                match self.keys.open_for_record(frame) {
                    Some(opus) => {
                        record["late"] = json!(true);
                        self.out.line(record::opened(record, Some(&opus)));
                    }
                    None => s.unopened.push((record, frame.to_vec())),
                }
                let state = if missing {
                    "MissingKey"
                } else {
                    "DecryptionFailed"
                };
                (Some(state), Frame::Unreadable)
            }
        };
        if let Some(state) = state
            && s.e2ee.insert(who.sid.clone(), state) != Some(state)
        {
            self.out
                .line(json!({"ev": "e2ee", "identity": who.identity, "state": state}));
        }
        drop(s);
        let _ = self
            .audio
            .send(Heard::Packet(sid.to_string(), at, h.sequence, heard));
    }

    /// A key came: the records that waited for it. At the end (`all`) the
    /// rest too, without a hash.
    pub fn open_late(&self, all: bool) {
        let mut s = lock(&self.state);
        let waiting = std::mem::take(&mut s.unopened);
        for (mut record, frame) in waiting {
            let opus = self.keys.open_for_record(&frame);
            if opus.is_none() && !all {
                s.unopened.push((record, frame));
                continue;
            }
            record["late"] = json!(true);
            self.out.line(record::opened(record, opus.as_deref()));
        }
    }

    /// The tracks the listener receives now, counted by itself.
    pub fn inbound(&self) -> Vec<Value> {
        lock(&self.state)
            .subscribed
            .values()
            .map(|s| {
                json!({
                    "ssrc": s.inbound.ssrc, "packets_received": s.inbound.packets,
                    "packets_lost": s.inbound.lost, "bytes_received": s.inbound.bytes,
                })
            })
            .collect()
    }

    pub fn subscribed_tracks(&self) -> Vec<String> {
        lock(&self.state).subscribed.keys().cloned().collect()
    }
}

/// The handler the engine calls; the room itself is shared with the tasks.
pub struct Events(pub Arc<Room>);

impl EngineEvents for Events {
    fn on_room_joined(&self, join: &JoinResponse) {
        // Go's Room.SifTrailer() of a join without one would drop every
        // frame (lk/e2ee.rs); here no trailer is no trailer.
        let trailer = Some(join.sif_trailer.clone()).filter(|t| !t.is_empty());
        if self.0.raw {
            let trailer = trailer.as_deref().map(hex);
            self.0
                .out
                .line(json!({"ev": "raw_trailer", "trailer": trailer.unwrap_or_default()}));
        }
        let _ = self
            .0
            .decryptor
            .set(GcmFrameDecryptor::new(self.0.keys.clone(), trailer));
        let mut s = lock(&self.0.state);
        s.me = join.participant.clone().unwrap_or_default();
        s.room = join
            .room
            .as_ref()
            .map(|r| r.name.clone())
            .unwrap_or_default();
        for p in &join.other_participants {
            self.0.update(&mut s, p);
        }
    }

    fn on_disconnected(&self, reason: i32) {
        self.0.out.line(json!({
            "ev": "disconnected", "reason": enum_text("livekit.DisconnectReason", reason),
        }));
        self.0.gone.notify_one();
    }

    fn on_message(&self, message: &Response) {
        match message {
            Response::Update(list) => {
                let mut s = lock(&self.0.state);
                for p in list {
                    self.0.update(&mut s, p);
                }
            }
            Response::SpeakersChanged(list) => self.0.speakers(list),
            _ => {}
        }
    }

    fn on_media_track(&self, track: Arc<dyn TrackRemote>) {
        let room = self.0.clone();
        tokio::spawn(async move {
            let sid = track.track_id().await.to_string();
            let reader = tokio::spawn(room.clone().read(track)).abort_handle();
            let subscribed = Subscribed {
                inbound: Inbound::default(),
                reader: Some(reader),
            };
            // One reader per track.
            if let Some(old) = lock(&room.state).subscribed.insert(sid, subscribed)
                && let Some(r) = old.reader
            {
                r.abort();
            }
        });
    }
}

/// The Opus codec of the section of `sdp` that carries track `sid`, or of
/// the section `mid`: (mid, codec).
pub fn opus_of(sdp: &str, sid: Option<&str>, mid: Option<&str>) -> Option<(String, Value)> {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for l in sdp.lines().map(str::trim_end) {
        if l.starts_with("m=") {
            sections.push(Vec::new());
        }
        if let Some(s) = sections.last_mut() {
            s.push(l);
        }
    }
    for s in sections {
        let own = s.iter().find_map(|l| l.strip_prefix("a=mid:"))?;
        let carries = |sid: &str| {
            s.iter()
                .any(|l| l.starts_with("a=msid:") && l.ends_with(&format!(" {sid}")))
        };
        if !sid.is_none_or(carries) || !mid.is_none_or(|m| m == own) {
            continue;
        }
        for l in &s {
            let Some((pt, name)) = l.strip_prefix("a=rtpmap:").and_then(|r| r.split_once(' '))
            else {
                continue;
            };
            if !name.to_ascii_lowercase().starts_with("opus/") {
                continue;
            }
            let mut parts = name.split('/').skip(1).map(|n| n.parse::<u32>().ok());
            let (rate, channels) = (parts.next().flatten(), parts.next().flatten());
            let fmtp = s
                .iter()
                .find_map(|l| l.strip_prefix(&format!("a=fmtp:{pt} ")));
            // The parameters in order of name: what they say, not how the
            // stacks happen to print them.
            let mut fmtp: Vec<&str> = fmtp.unwrap_or("").split(';').map(str::trim).collect();
            fmtp.sort_unstable();
            return Some((
                own.to_string(),
                json!({
                    "mime_type": "audio/opus", "channels": channels.unwrap_or(1),
                    "clock_rate": rate, "fmtp": fmtp.join(";"),
                    "payload_type": pt.parse::<u8>().ok(),
                }),
            ));
        }
    }
    None
}
