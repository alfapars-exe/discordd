//! The per-channel music bot (handlers/music*.go, services/music_*.go,
//! repository/music_*.go).
//!
//! Ported: every `Music.*` route with Go's validation order, the permission
//! and access checks, the legacy and protocol-2 (guarded) command paths, the
//! durable queue (`music_sessions`, `music_control_heads`,
//! `music_operation_receipts`), the paused sessions restored at startup, the
//! requester privacy tombstones, the play/search limiter, yt-dlp metadata
//! extraction and search with the URL guard, and the in-memory bot state
//! machine (queue edits, play loop, repeat, seek, idle leave, stop).
//!
//! Two boundaries sit behind traits:
//! - [`MusicMedia`]: joining the LiveKit room, publishing the E2EE Opus
//!   track and feeding it (pion WebRTC in Go; a pure-Rust LiveKit client on
//!   webrtc-rs here: `media`, `lk` and `pipeline`).
//! - [`MusicVoice`]: the in-memory voice state, read from the voice
//!   service by [`LiveVoice`] (GetUserVoiceState, GetChannelParticipants).

mod ctx;
pub mod handlers;
pub(crate) mod lk;
mod media;
pub mod metadata;
mod pipeline;
pub mod repo;
pub mod service;

use crate::gojson::{self, Value};
use crate::goresp::{GoError, Sentinel, json_string};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const PERM_MANAGE_CHANNELS: i64 = 1;
pub const PERM_SPEAK: i64 = 1 << 7;
pub const PERM_VIEW_CHANNEL: i64 = 1 << 12;

/// maxQueueLen.
pub const MAX_QUEUE_LEN: usize = 200;

/// models.MusicTrack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    pub queue_item_id: String,
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub thumbnail: String,
    pub duration_seconds: i64,
    pub url: String,
    pub requested_by_user_id: String,
    pub requested_by_name: String,
}

impl Track {
    /// json.Marshal(MusicTrack).
    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"queue_item_id\":{},\"video_id\":{},\"title\":{}",
            json_string(&self.queue_item_id),
            json_string(&self.video_id),
            json_string(&self.title)
        );
        if !self.artist.is_empty() {
            s.push_str(",\"artist\":");
            s.push_str(&json_string(&self.artist));
        }
        if !self.thumbnail.is_empty() {
            s.push_str(",\"thumbnail\":");
            s.push_str(&json_string(&self.thumbnail));
        }
        s.push_str(&format!(
            ",\"duration_seconds\":{},\"url\":{},\"requested_by_user_id\":{},\"requested_by_name\":{}}}",
            self.duration_seconds,
            json_string(&self.url),
            json_string(&self.requested_by_user_id),
            json_string(&self.requested_by_name)
        ));
        s
    }
}

/// json.Marshal of a []MusicTrack: `null` for a nil slice.
pub fn tracks_json(tracks: &[Track], nil: bool) -> String {
    if nil {
        return "null".into();
    }
    let parts: Vec<String> = tracks.iter().map(Track::to_json).collect();
    format!("[{}]", parts.join(","))
}

/// json.Unmarshal(raw, &[]MusicTrack): None where Go returns an error;
/// `null` is a nil (empty) queue.
pub fn decode_tracks(raw: &str) -> Option<Vec<Track>> {
    let value = gojson::parse_document(raw.as_bytes())?;
    let items = match value {
        Value::Null => return Some(Vec::new()),
        Value::Array(items) => items,
        _ => return None,
    };
    let mut out = Vec::with_capacity(items.len());
    let mut ok = true;
    for item in &items {
        let mut t = Track::default();
        match item {
            Value::Null => {}
            Value::Object(members) => {
                for (key, v) in members {
                    let Some(i) = gojson::field_index(TRACK_FIELDS, key) else {
                        continue;
                    };
                    if i == 5 {
                        match v {
                            Value::Null => {}
                            Value::Num(n) => match gojson::go_int(n) {
                                Some(n) => t.duration_seconds = n,
                                None => ok = false,
                            },
                            _ => ok = false,
                        }
                        continue;
                    }
                    let slot = match i {
                        0 => &mut t.queue_item_id,
                        1 => &mut t.video_id,
                        2 => &mut t.title,
                        3 => &mut t.artist,
                        4 => &mut t.thumbnail,
                        6 => &mut t.url,
                        7 => &mut t.requested_by_user_id,
                        _ => &mut t.requested_by_name,
                    };
                    match v {
                        Value::Null => {}
                        Value::Str(s) => *slot = s.clone(),
                        _ => ok = false,
                    }
                }
            }
            _ => ok = false,
        }
        out.push(t);
    }
    ok.then_some(out)
}

const TRACK_FIELDS: &[&str] = &[
    "queue_item_id",
    "video_id",
    "title",
    "artist",
    "thumbnail",
    "duration_seconds",
    "url",
    "requested_by_user_id",
    "requested_by_name",
];

/// models.MusicSession.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    pub session_id: String,
    pub channel_id: String,
    pub server_id: String,
    pub queue: Vec<Track>,
    pub repeat_mode: String,
    pub revision: u64,
}

/// models.MusicControlHead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Head {
    pub channel_id: String,
    pub server_id: String,
    pub session_id: String,
    pub revision: u64,
    pub minimum_protocol: i64,
}

impl Head {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"channel_id\":{},\"server_id\":{},\"session_id\":{},\"revision\":{},\"minimum_protocol\":{}}}",
            json_string(&self.channel_id),
            json_string(&self.server_id),
            json_string(&self.session_id),
            self.revision,
            self.minimum_protocol
        )
    }
}

/// models.MusicBotChannelState.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub session_id: String,
    pub channel_id: String,
    pub server_id: String,
    pub is_active: bool,
    pub current_track: Option<Track>,
    pub queue: Vec<Track>,
    pub is_paused: bool,
    /// RFC 3339 (nano) text of StartedAt.
    pub started_at: Option<String>,
    pub elapsed_seconds: f64,
    pub revision: u64,
    pub repeat_mode: String,
}

impl State {
    pub fn to_json(&self) -> String {
        let mut s = String::from("{");
        if !self.session_id.is_empty() {
            s.push_str(&format!(
                "\"session_id\":{},",
                json_string(&self.session_id)
            ));
        }
        s.push_str(&format!(
            "\"channel_id\":{},\"server_id\":{},\"is_active\":{}",
            json_string(&self.channel_id),
            json_string(&self.server_id),
            self.is_active
        ));
        if let Some(t) = &self.current_track {
            s.push_str(",\"current_track\":");
            s.push_str(&t.to_json());
        }
        s.push_str(",\"queue\":");
        s.push_str(&tracks_json(&self.queue, false));
        s.push_str(&format!(",\"is_paused\":{}", self.is_paused));
        if let Some(at) = &self.started_at {
            s.push_str(",\"started_at\":");
            s.push_str(&json_string(at));
        }
        s.push_str(&format!(
            ",\"elapsed_seconds\":{},\"revision\":{},\"repeat_mode\":{}}}",
            go_float(self.elapsed_seconds),
            self.revision,
            json_string(&self.repeat_mode)
        ));
        s
    }
}

/// encoding/json's float64 format ('f' below 1e21, 'e' from there).
pub fn go_float(f: f64) -> String {
    if f == f.trunc() && f.abs() < 1e21 {
        return format!("{}", f as i64);
    }
    let abs = f.abs();
    if !(1e-6..1e21).contains(&abs) {
        let s = format!("{f:e}");
        // Go writes e-07 / e+21 with at least two exponent digits.
        if let Some((m, e)) = s.split_once('e') {
            let (sign, digits) = match e.strip_prefix('-') {
                Some(d) => ('-', d),
                None => ('+', e),
            };
            return format!("{m}e{sign}{digits:0>2}");
        }
        return s;
    }
    format!("{f}")
}

/// One voice state, as the music service reads models.VoiceState.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceState {
    pub user_id: String,
    pub server_id: String,
    pub channel_id: String,
    /// JoinedAt as unix nanoseconds; 0 is Go's zero time.
    pub joined_at: i128,
    pub channel_generation: u64,
}

/// The voice service as the music bot uses it.
pub trait MusicVoice: Send + Sync {
    /// GetUserVoiceState.
    fn user_voice_state(&self, user_id: &str) -> Option<VoiceState>;
    /// GetChannelParticipants.
    fn channel_participants(&self, channel_id: &str) -> Vec<VoiceState>;
    /// GetUserVoiceChannelID.
    fn user_voice_channel_id(&self, user_id: &str) -> String {
        self.user_voice_state(user_id)
            .map(|s| s.channel_id)
            .unwrap_or_default()
    }
}

/// The voice service's state. The voice service starts after the music
/// service, so it is looked up on every read.
pub struct LiveVoice;

fn music_state(s: crate::voice::state::VoiceState) -> VoiceState {
    let joined_at = s
        .joined_at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128);
    VoiceState {
        user_id: s.user_id,
        server_id: s.server_id,
        channel_id: s.channel_id,
        joined_at,
        channel_generation: s.channel_generation,
    }
}

impl MusicVoice for LiveVoice {
    fn user_voice_state(&self, user_id: &str) -> Option<VoiceState> {
        crate::voice::get()?.user_state(user_id).map(music_state)
    }
    fn channel_participants(&self, channel_id: &str) -> Vec<VoiceState> {
        crate::voice::get()
            .map(|v| v.channel_participants(channel_id))
            .unwrap_or_default()
            .into_iter()
            .map(music_state)
            .collect()
    }
}

/// What connectBotToRoom gets: the room (`serverID:channelID`), the access
/// re-check Go runs between the join, the track and the publication
/// (RecheckMusicAccess), and a hook for the room's OnDisconnected callback.
pub struct ConnectRequest {
    pub server_id: String,
    pub channel_id: String,
    pub room_name: String,
    /// The caller's context (plan-v2 3, item 1): the join fails with its
    /// error once it ends, as lksdk's JoinWithContextAndToken does.
    pub ctx: service::CallerCtx,
    pub recheck: service::AccessCheck,
    /// The room's OnDisconnected callback.
    pub on_disconnected: Box<dyn Fn() + Send + Sync>,
}

/// Why connectBotToRoom did not produce a room.
pub enum ConnectErr {
    /// The connect failure. `deadline`: errors.Is(err,
    /// context.DeadlineExceeded).
    Failed { text: String, deadline: bool },
    /// A re-check refused the caller while the bot was dialing. The room
    /// is already left.
    Access(MusicErr),
    /// pkg.ErrNotFound is in the chain: the server has no LiveKit instance.
    /// The answer is a 404 with this text.
    NoInstance(MusicErr),
}

/// The LiveKit side of the bot: join + publish (connectBotToRoom), and
/// the per-track audio pipeline (playTrack).
pub trait MusicMedia: Send + Sync {
    /// connectBotToRoom: the E2EE frame encryptor from the voice room key,
    /// the LiveKit instance of the server, the bot token, the join and the
    /// Opus track publication.
    fn connect(&self, req: ConnectRequest) -> BoxFut<'_, Result<Arc<dyn MediaRoom>, ConnectErr>>;
}

/// A connected bot room.
pub trait MediaRoom: Send + Sync {
    /// The published track's write half and readiness gate for one track's
    /// pump (playTrack's `sink` and `ready`).
    fn output(&self) -> pipeline::TrackOut;
    /// playTrack after its URL guard: yt-dlp | ffmpeg's Ogg/Opus pages into
    /// the published track until the stream ends or `ctl` is cancelled.
    /// Every page goes through the controller `ctl` builds, which is the
    /// pause gate, the delivery clock and the first-sample report.
    fn play<'a>(
        &'a self,
        track: &'a Track,
        offset_seconds: u64,
        ctl: service::PlaybackCtl,
    ) -> BoxFut<'a, Result<(), metadata::Failure>> {
        Box::pin(pipeline::play(self.output(), track, offset_seconds, ctl))
    }
    /// Room.Disconnect: returns once the bot has left.
    fn disconnect(&self) -> BoxFut<'_, ()>;
    /// The published track's sid (the "bot joined room" record).
    fn pub_sid(&self) -> String;
}

/// Everything a music call can fail with, mapped to Go's error chains.
#[derive(Debug, Clone, PartialEq)]
pub enum MusicErr {
    /// A pkg sentinel (with its message chain).
    Go(GoError),
    /// ErrMusicProtocolRequired.
    ProtocolRequired,
    /// errMusicPlayRateLimited.
    RateLimited,
    /// A classified media failure (trackPlaybackError / errToolMissing).
    /// `deadline` is true when context.DeadlineExceeded is in the chain.
    Playback {
        reason: metadata::Reason,
        deadline: bool,
        message: String,
    },
    /// connectBotToRoom's failure. The text is never searched for a
    /// context error: `could not connect after timeout` and `timed out
    /// publishing track` are none, and a dial's own error may end like one.
    Connect { text: String, deadline: bool },
    /// Anything else; a 500.
    Internal(String),
}

impl MusicErr {
    pub fn bare(s: Sentinel) -> Self {
        MusicErr::Go(GoError::bare(s))
    }
    pub fn new(s: Sentinel, detail: &str) -> Self {
        MusicErr::Go(GoError::new(s, detail))
    }
    pub fn is(&self, s: Sentinel) -> bool {
        matches!(self, MusicErr::Go(e) if e.sentinel == s)
    }
    /// fmt.Errorf("prefix: %w", err).
    pub fn wrap(self, prefix: &str) -> Self {
        match self {
            MusicErr::Go(e) => MusicErr::Go(GoError::chain(
                e.sentinel,
                format!("{prefix}: {}", e.message()),
            )),
            MusicErr::Playback {
                reason,
                deadline,
                message,
            } => MusicErr::Playback {
                reason,
                deadline,
                message: format!("{prefix}: {message}"),
            },
            MusicErr::Connect { text, deadline } => MusicErr::Connect {
                text: format!("{prefix}: {text}"),
                deadline,
            },
            MusicErr::Internal(m) => MusicErr::Internal(format!("{prefix}: {m}")),
            other => other,
        }
    }
}

impl MusicErr {
    /// The error text Go logs (pkg.ErrText); database errors keep sqlx's text.
    pub fn text(&self) -> String {
        match self {
            MusicErr::Go(e) => e.message(),
            MusicErr::Playback { message, .. } => message.clone(),
            MusicErr::Connect { text, .. } => text.clone(),
            MusicErr::Internal(m) => m.clone(),
            other => format!("{other:?}"),
        }
    }
}

impl From<sqlx::Error> for MusicErr {
    fn from(e: sqlx::Error) -> Self {
        MusicErr::Internal(e.to_string())
    }
}

/// The application-level music state: the service and the play limiter.
pub struct Music {
    pub service: Arc<service::Service>,
    /// limiters.MusicPlay: 5 per minute per user, then a 30-second
    /// cooldown; shared by Search and Play.
    pub play_limiter: crate::ratelimit::MessageRateLimiter,
}

impl Music {
    /// NewMusicBotService (loads the paused sessions) and the limiter.
    pub async fn new(pool: sqlx::PgPool) -> Music {
        if std::env::var("HICHAT_MUSIC_WORKER_TOKEN").is_ok_and(|v| !v.is_empty()) {
            // startMusicWorkerBridge: the remote executor bridge is not ported.
            eprintln!(
                "WARN service.musicbot HICHAT_MUSIC_WORKER_TOKEN is set but the remote music executor is not ported; yt-dlp runs locally"
            );
        }
        let service =
            service::Service::new(pool, Arc::new(LiveVoice), Arc::new(media::LiveKitMedia)).await;
        // voiceService.SetMusicBotHook: the last listener leaving stops the
        // channel's bot (dispatched, as Go's operations.child).
        let weak = Arc::downgrade(&service);
        crate::voice::set_music_stop_hook(Box::new(move |channel: &str| {
            let Some(svc) = weak.upgrade() else { return };
            if tokio::runtime::Handle::try_current().is_err() {
                return;
            }
            let channel = channel.to_string();
            let s2 = svc.clone();
            svc.launch(async move { s2.stop_all_for_channel(&channel).await });
        }));
        Music {
            service,
            play_limiter: crate::ratelimit::MessageRateLimiter::new(
                5,
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(30),
            ),
        }
    }

    pub fn sweep(&self) {
        self.play_limiter.cleanup();
    }
}

/// logMusicBotDeps (bootstrap.go:28-47): `yt-dlp --version` and
/// `ffmpeg -version` run as exec.Command(…).Output() does; their first
/// line, strconv.Quote'd, or the error.
pub fn log_deps() {
    for (tool, flag) in [("yt-dlp", "--version"), ("ffmpeg", "-version")] {
        match version_of(tool, flag) {
            Ok(out) => {
                let text = if tool == "ffmpeg" {
                    out.split('\n').next().unwrap_or("").to_string()
                } else {
                    out
                };
                crate::logx::Rec::info("boot", &format!("{tool} version detected"))
                    .str("version", &crate::social::go_quote(text.trim()))
                    .log();
            }
            Err(e) => crate::logx::Rec::warn(
                "boot",
                &format!("{tool} not available \u{2014} music bot will fail"),
            )
            .err("err", &e)
            .log(),
        }
    }
}

/// exec.Command(name, arg).Output(): LookPath's error, the start error, or
/// the exit status; stdout otherwise.
fn version_of(tool: &str, flag: &str) -> Result<String, String> {
    let path_var = if cfg!(windows) { "%PATH%" } else { "$PATH" };
    let Some(bin) = metadata::look_path(tool) else {
        return Err(format!(
            "exec: {}: executable file not found in {path_var}",
            crate::social::go_quote(tool)
        ));
    };
    let out = std::process::Command::new(&bin)
        .arg(flag)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            format!(
                "fork/exec {}: {}",
                bin.display(),
                crate::ops::backup::os_text(&e)
            )
        })?;
    if !out.status.success() {
        return Err(crate::ops::backup::exit_text(out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// uuid.Parse (google/uuid): the 36-character form, `urn:uuid:` (any case)
/// plus 36, 38 characters (the outer two are not checked), or 32 hex digits.
pub fn go_uuid_parse(s: &str) -> bool {
    let b = s.as_bytes();
    let hex = |c: u8| c.is_ascii_hexdigit();
    let body: &[u8] = match b.len() {
        36 => b,
        45 => {
            if !b[..9].eq_ignore_ascii_case(b"urn:uuid:") {
                return false;
            }
            &b[9..]
        }
        38 => &b[1..],
        32 => return b.iter().all(|c| hex(*c)),
        _ => return false,
    };
    if body[8] != b'-' || body[13] != b'-' || body[18] != b'-' || body[23] != b'-' {
        return false;
    }
    [0, 2, 4, 6, 9, 11, 14, 16, 19, 21, 24, 26, 28, 30, 32, 34]
        .iter()
        .all(|&i| hex(body[i]) && hex(body[i + 1]))
}

/// uuid.NewString.
pub fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// strconv.ParseUint(s, 10, 64).
pub fn parse_uint(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_parse_like_go() {
        let u = "123e4567-e89b-12d3-a456-426614174000";
        assert!(go_uuid_parse(u));
        assert!(go_uuid_parse(&format!("URN:uuid:{u}")));
        assert!(go_uuid_parse(&format!("x{u}y")));
        assert!(go_uuid_parse(&u.replace('-', "")));
        assert!(!go_uuid_parse("123e4567-e89b-12d3-a456-42661417400g"));
        assert!(!go_uuid_parse("123e4567e-89b-12d3-a456-426614174000"));
        assert!(!go_uuid_parse(""));
    }

    #[test]
    fn tracks_round_trip_like_go() {
        let raw = r#"[{"queue_item_id":"q","VIDEO_ID":"v","title":"<t>","duration_seconds":3,"url":"u","requested_by_user_id":"r","requested_by_name":"n","extra":1},null]"#;
        let t = decode_tracks(raw).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].video_id, "v");
        assert_eq!(
            t[0].to_json(),
            r#"{"queue_item_id":"q","video_id":"v","title":"\u003ct\u003e","duration_seconds":3,"url":"u","requested_by_user_id":"r","requested_by_name":"n"}"#
        );
        assert!(decode_tracks("[{\"duration_seconds\":1.5}]").is_none());
        assert!(decode_tracks("{}").is_none());
        assert_eq!(decode_tracks("null"), Some(vec![]));
        assert!(decode_tracks("[1]").is_none());
    }

    #[test]
    fn floats_like_go() {
        assert_eq!(go_float(0.0), "0");
        assert_eq!(go_float(12.5), "12.5");
        assert_eq!(go_float(3.0), "3");
    }
}
