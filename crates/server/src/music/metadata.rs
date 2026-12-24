//! services/music_bot_metadata.go, music_bot_errors.go and
//! music_url_guard.go: yt-dlp metadata extraction and search, the playback
//! failure reason codes, and the SSRF guard in front of every yt-dlp call.

use super::ctx::CallerCtx;
use super::lk::pump::CtxErr;
use super::pipeline::{WAIT_DELAY, WAIT_DELAY_EXPIRED, copy_out};
use super::{MAX_QUEUE_LEN, MusicErr, Track};
use crate::gojson::{self, Value};
use crate::goresp::Sentinel;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_METADATA_BYTES: usize = 4 << 20;
/// ytDlpStderrTailBytes.
pub(super) const YTDLP_TAIL: usize = 8 << 10;

/// musicBotErrorReason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Forbidden,
    BotCheck,
    Unavailable,
    AgeRestricted,
    GeoBlocked,
    RateLimited,
    Network,
    Stalled,
    ToolMissing,
    Unknown,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Forbidden => "forbidden",
            Reason::BotCheck => "bot_check",
            Reason::Unavailable => "unavailable",
            Reason::AgeRestricted => "age_restricted",
            Reason::GeoBlocked => "geo_blocked",
            Reason::RateLimited => "rate_limited",
            Reason::Network => "network",
            Reason::Stalled => "stalled",
            Reason::ToolMissing => "tool_missing",
            Reason::Unknown => "unknown",
        }
    }
    fn from_code(code: &str) -> Option<Reason> {
        Some(match code {
            "forbidden" => Reason::Forbidden,
            "bot_check" => Reason::BotCheck,
            "unavailable" => Reason::Unavailable,
            "age_restricted" => Reason::AgeRestricted,
            "geo_blocked" => Reason::GeoBlocked,
            "rate_limited" => Reason::RateLimited,
            "network" => Reason::Network,
            "stalled" => Reason::Stalled,
            "tool_missing" => Reason::ToolMissing,
            "unknown" => Reason::Unknown,
            _ => return None,
        })
    }
    /// MusicErrorCode for a classified failure.
    pub fn code(self) -> String {
        format!("MUSIC_{}", self.as_str().to_uppercase())
    }
}

/// A failed track or metadata call (trackPlaybackError).
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub reason: Reason,
    pub deadline: bool,
    pub message: String,
}

impl From<Failure> for MusicErr {
    fn from(f: Failure) -> Self {
        MusicErr::Playback {
            reason: f.reason,
            deadline: f.deadline,
            message: f.message,
        }
    }
}

const TEXT_RULES: &[(Reason, &[&str])] = &[
    (
        Reason::BotCheck,
        &[
            "not a bot",
            "confirm you\u{2019}re",
            "confirm you're",
            "confirm you are",
        ],
    ),
    (
        Reason::AgeRestricted,
        &[
            "confirm your age",
            "age-restricted",
            "age restricted",
            "inappropriate for some users",
        ],
    ),
    (
        Reason::GeoBlocked,
        &[
            "available in your country",
            "geo restrict",
            "geo-restrict",
            "from your location",
        ],
    ),
    (
        Reason::RateLimited,
        &["http error 429", "too many requests"],
    ),
    (Reason::Forbidden, &["http error 403", "403: forbidden"]),
    (
        Reason::Unavailable,
        &[
            "video unavailable",
            "private video",
            "this video has been removed",
            "requested format is not available",
        ],
    ),
    (
        Reason::Network,
        &[
            "unable to download webpage",
            "timed out",
            "connection reset",
            "temporary failure in name resolution",
            "name or service not known",
            "network is unreachable",
            "connection refused",
        ],
    ),
];

/// classifyPlaybackFailure over an error's text and flags plus yt-dlp's
/// stderr tail.
pub fn classify(
    err_text: &str,
    tool_missing: bool,
    stalled: bool,
    deadline: bool,
    tail: &str,
) -> Reason {
    if tool_missing {
        return Reason::ToolMissing;
    }
    if stalled {
        return Reason::Stalled;
    }
    let last = last_error_line(tail);
    if let Some(code) = last.strip_prefix("ERROR: HICHAT_MUSIC_ERROR:")
        && let Some(r) = Reason::from_code(code)
    {
        return r;
    }
    for src in [last, tail, err_text] {
        if src.is_empty() {
            continue;
        }
        let text = src.to_lowercase();
        for (reason, patterns) in TEXT_RULES {
            if patterns.iter().any(|p| text.contains(p)) {
                return *reason;
            }
        }
    }
    if deadline {
        return Reason::Network;
    }
    Reason::Unknown
}

/// lastYtDlpErrorLine.
fn last_error_line(tail: &str) -> &str {
    tail.split('\n')
        .rev()
        .map(|l| l.trim_matches(char::is_whitespace))
        .find(|l| l.starts_with("ERROR:"))
        .unwrap_or("")
}

/// truncateRunes.
pub(super) fn truncate_runes(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// exec.LookPath: a name with a separator is checked as is; otherwise each
/// PATH directory, with PATHEXT's extensions on Windows.
pub fn look_path(name: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        let has_ext = std::path::Path::new(name).extension().is_some();
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".com;.exe;.bat;.cmd".into());
        let mut v: Vec<String> = pathext
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.to_lowercase())
            .collect();
        if has_ext {
            v.insert(0, String::new());
        }
        v
    } else {
        vec![String::new()]
    };
    // findExecutable (lp_unix.go) / chkStat (lp_windows.go): os.Stat, a
    // directory is refused, and on Unix the effective ids must be allowed
    // to execute it.
    let is_exec = |p: &std::path::Path| {
        let Ok(meta) = std::fs::metadata(p) else {
            return false;
        };
        if meta.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            may_execute(p).unwrap_or(meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            true
        }
    };
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        return exts
            .iter()
            .map(|e| PathBuf::from(format!("{name}{e}")))
            .find(|p| is_exec(p));
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() || dir.is_relative() {
            continue;
        }
        for e in &exts {
            let p = dir.join(format!("{name}{e}"));
            if is_exec(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// unix.Eaccess(path, X_OK) as findExecutable reads it: Some(allowed), or
/// None where Go falls back to the permission bits (ENOSYS, or EPERM from
/// a seccomp filter). glibc's faccessat with AT_EACCESS is the call
/// x/sys/unix makes (faccessat2, emulated where the kernel lacks it).
#[cfg(target_os = "linux")]
fn may_execute(path: &std::path::Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    const AT_FDCWD: i32 = -100;
    const AT_EACCESS: i32 = 0x200;
    const X_OK: i32 = 1;
    const EPERM: i32 = 1;
    const ENOSYS: i32 = 38;
    unsafe extern "C" {
        fn faccessat(dirfd: i32, pathname: *const std::ffi::c_char, mode: i32, flags: i32) -> i32;
    }
    // A path with a NUL byte cannot reach the system; Go's call fails with
    // EINVAL there.
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Some(false);
    };
    // SAFETY: c is NUL-terminated and outlives the call, which only reads it.
    if unsafe { faccessat(AT_FDCWD, c.as_ptr(), X_OK, AT_EACCESS) } == 0 {
        return Some(true);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(EPERM | ENOSYS) => None,
        _ => Some(false),
    }
}

/// Other Unix systems: the permission bits.
#[cfg(all(unix, not(target_os = "linux")))]
fn may_execute(_path: &std::path::Path) -> Option<bool> {
    None
}

/// ytDlpPath: resolved once for the process, at the first use, which is
/// after the worker bridge has started: with it, the remote executor's
/// helper in yt-dlp's place.
pub fn ytdlp_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| look_path(super::worker::ytdlp_name()))
        .clone()
}

/// ffmpegPath: resolved once for the process.
pub fn ffmpeg_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| look_path("ffmpeg")).clone()
}

/// extractTracksArgs.
pub fn extract_args(url: &str) -> Vec<String> {
    [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-remote-components",
        "--no-playlist",
        "--flat-playlist",
        "--lazy-playlist",
        "--playlist-end",
        &(MAX_QUEUE_LEN + 1).to_string(),
        "--skip-download",
        "--print",
        "%(.{id,title,uploader,channel,duration,thumbnail})j",
        "--ignore-errors",
        "--socket-timeout",
        "10",
        "--extractor-retries",
        "1",
        "--use-extractors",
        "Youtube.*",
        "--",
        url,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// searchMusicArgs.
pub fn search_args(query: &str) -> Vec<String> {
    [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-remote-components",
        "--flat-playlist",
        "--playlist-end",
        "5",
        "--skip-download",
        "--print",
        "%(.{id,title,uploader,channel,duration,thumbnail})j",
        "--socket-timeout",
        "10",
        "--extractor-retries",
        "1",
        "--use-extractors",
        "Youtube.*",
        "--",
        &format!("ytsearch5:{query}"),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// playTrackYtdlpArgs.
pub fn play_args(url: &str, seek_seconds: u64) -> Vec<String> {
    let mut args: Vec<String> = [
        "--ignore-config",
        "--no-plugin-dirs",
        "--no-remote-components",
        "--no-playlist",
        "--no-progress",
        "-f",
        "bestaudio/best",
        "--use-extractors",
        "Youtube.*",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if seek_seconds > 0 {
        args.push("--download-sections".into());
        args.push(format!("*{seek_seconds}-inf"));
    }
    args.extend(["-o".into(), "-".into(), "--".into(), url.to_string()]);
    args
}

/// What one metadata subprocess produced.
#[derive(Default)]
struct Run {
    stdout: Vec<u8>,
    overflow: bool,
    stderr: String,
    /// The partial-diagnostic flag of musicMetadataStderr.
    saw_error: bool,
    /// cmd.Run's error text ("exit status 1"), None for a clean exit.
    run_err: Option<String>,
    /// ctx.Err() after the run.
    ended: Option<CtxErr>,
}

/// musicMetadataPartialDiagnostic.
fn partial_diagnostic(line: &[u8]) -> bool {
    let text = String::from_utf8_lossy(line).trim().to_lowercase();
    if text.starts_with("error:") {
        return true;
    }
    text.starts_with("warning: [youtube:tab] youtube said:")
        && text.contains("unavailable video")
        && text.contains("hidden")
}

/// musicMetadataBuffer: at most 4 MiB.
#[derive(Default)]
struct Stdout {
    buf: Vec<u8>,
    overflow: bool,
}

impl Stdout {
    fn write(&mut self, p: &[u8]) {
        if self.overflow || p.len() > MAX_METADATA_BYTES - self.buf.len() {
            self.overflow = true;
            return;
        }
        self.buf.extend_from_slice(p);
    }
}

/// musicMetadataStderr: the tail, and whether a line was a diagnostic.
#[derive(Default)]
struct Stderr {
    tail: Vec<u8>,
    line: Vec<u8>,
    saw: bool,
}

impl Stderr {
    fn write(&mut self, p: &[u8]) {
        self.tail.extend_from_slice(p);
        if self.tail.len() > YTDLP_TAIL {
            self.tail.drain(..self.tail.len() - YTDLP_TAIL);
        }
        for &b in p {
            if b == b'\n' {
                self.saw |= partial_diagnostic(&self.line);
                self.line.clear();
            } else if self.line.len() < 512 {
                self.line.push(b);
            }
        }
    }
}

/// What wakes the wait for a tool.
enum Event {
    /// One of its two outputs has ended.
    Closed,
    /// The context is over.
    Ended,
}

/// exec.CommandContext(ctx, bin, args...).Run() with WaitDelay
/// (music_bot_metadata.go:181-186).
async fn run_command(bin: PathBuf, args: Vec<String>, ctx: &CallerCtx) -> Run {
    let (tx, rx) = std::sync::mpsc::channel();
    // A context keeps its first reason: a stop while the outputs of a tool
    // killed at its deadline are awaited changes nothing.
    let reason = Arc::new(OnceLock::new());
    let watch = {
        let (ctx, tx, reason) = (ctx.clone(), tx.clone(), reason.clone());
        tokio::spawn(async move {
            let _ = reason.set(ctx.done().await);
            let _ = tx.send(Event::Ended);
        })
    };
    let over = ctx.clone();
    let run = tokio::task::spawn_blocking(move || run_blocking(&bin, &args, &over, tx, &rx)).await;
    watch.abort();
    let mut run = run.unwrap_or_else(|e| Run {
        run_err: Some(e.to_string()),
        ..Run::default()
    });
    run.ended = reason.get().copied().or_else(|| ctx.err());
    run
}

fn run_blocking(
    bin: &std::path::Path,
    args: &[String],
    ctx: &CallerCtx,
    tx: Sender<Event>,
    rx: &Receiver<Event>,
) -> Run {
    let failed = |text: String| Run {
        run_err: Some(text),
        ..Run::default()
    };
    // Start refuses a context that is over.
    if let Some(e) = ctx.err() {
        return failed(e.to_string());
    }
    let mut cmd = Command::new(bin);
    super::worker::pass_socket(&mut cmd);
    let child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        // os.StartProcess's *PathError, which cmd.Run returns as is.
        Err(e) => {
            return failed(format!(
                "fork/exec {}: {}",
                bin.display(),
                crate::ops::backup::os_text(&e)
            ));
        }
    };
    let (out, err) = <(Arc<Mutex<Stdout>>, Arc<Mutex<Stderr>>)>::default();
    let closed = |tx: Sender<Event>| {
        move || {
            let _ = tx.send(Event::Closed);
        }
    };
    let copies = [
        {
            let out = out.clone();
            copy_out(
                child.stdout.take().expect("stdout"),
                move |p| lock(&out).write(p),
                closed(tx.clone()),
            )
        },
        {
            let err = err.clone();
            copy_out(
                child.stderr.take().expect("stderr"),
                move |p| lock(&err).write(p),
                closed(tx),
            )
        },
    ];
    // Process.Wait. std has none with a deadline or for two things at once:
    // the end of the outputs, which the exit follows, wakes this loop, and
    // a tool that leaves them to a child of its own is seen at a poll.
    const POLL: Duration = Duration::from_millis(20);
    let mut pause = Duration::from_micros(100);
    let mut killed: Option<Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        let wait = if copies.iter().all(|c| c.done()) {
            pause = (pause * 2).min(POLL);
            pause
        } else {
            POLL
        };
        match rx.recv_timeout(wait) {
            Ok(Event::Ended) => {
                let _ = child.kill();
                killed = Some(Instant::now());
            }
            // Nobody is left to wake us.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
            _ => {}
        }
    };
    // awaitGoroutines: WaitDelay from the kill, or else from the exit.
    let end = killed.unwrap_or_else(Instant::now) + WAIT_DELAY;
    while !copies.iter().all(|c| c.done()) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let _ = rx.recv_timeout(left);
    }
    let given_up = !copies.iter().all(|c| c.done());
    if given_up {
        copies.iter().for_each(|c| c.give_up());
    }
    // A reader that goes on after this (`give_up` on Windows) keeps nothing.
    let deaf = Stdout {
        overflow: true,
        ..Stdout::default()
    };
    let out = std::mem::replace(&mut *lock(&out), deaf);
    let err = std::mem::take(&mut *lock(&err));
    let run_err = match status {
        // *exec.ExitError: the ProcessState's text, a signal by its name.
        Some(s) if !s.success() => Some(crate::ops::backup::exit_text(s)),
        None => Some("wait failed".into()),
        Some(_) if given_up => Some(WAIT_DELAY_EXPIRED.into()),
        Some(_) if out.overflow => Some("short write".into()),
        Some(_) => None,
    };
    Run {
        stdout: out.buf,
        overflow: out.overflow,
        stderr: crate::gojson::go_lossy(&err.tail),
        saw_error: err.saw || partial_diagnostic(&err.line),
        run_err,
        ended: None,
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The run's end by its context: the diagnostic of a deadline
/// (runMusicMetadataCommand), then musicMetadataInterruptedError.
fn interrupted(
    operation: &str,
    cause: CtxErr,
    validation: Duration,
    run_time: Duration,
    stderr: &str,
) -> MusicErr {
    let message = format!("music {operation} interrupted: {cause}");
    if cause != CtxErr::DeadlineExceeded {
        return MusicErr::Internal(message);
    }
    let reason = classify("context deadline exceeded", false, false, true, stderr);
    log_failure(operation, validation, run_time, true, reason, stderr, true);
    MusicErr::Playback {
        reason: Reason::Network,
        deadline: true,
        message,
    }
}

/// The parsed metadata lines (parseMusicMetadataDetailed).
pub struct Parsed {
    pub tracks: Vec<Track>,
    pub saw_skipped: bool,
}

/// parseMusicMetadataDetailed: one JSON object per line, invalid or
/// non-video lines skipped, at most maxQueueLen+1 tracks. A line over
/// 256 KiB is bufio.ErrTooLong.
pub fn parse_metadata(
    out: &[u8],
    requester_id: &str,
    requester_name: &str,
) -> Result<Parsed, MusicErr> {
    let mut parsed = Parsed {
        tracks: Vec::new(),
        saw_skipped: false,
    };
    let mut rest = out;
    while !rest.is_empty() {
        let (mut line, next) = match rest.iter().position(|b| *b == b'\n') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, &rest[rest.len()..]),
        };
        if line.len() > 256 << 10 {
            return Err(MusicErr::Internal("bufio.Scanner: token too long".into()));
        }
        rest = next;
        if let Some(stripped) = line.strip_suffix(b"\r") {
            line = stripped;
        }
        let Some(entry) = gojson::parse_document(line).and_then(|v| entry_of(&v)) else {
            parsed.saw_skipped = true;
            continue;
        };
        let track = entry.to_track(requester_id, requester_name);
        if track.video_id.is_empty() {
            parsed.saw_skipped = true;
            continue;
        }
        parsed.tracks.push(track);
        if parsed.tracks.len() == MAX_QUEUE_LEN + 1 {
            break;
        }
    }
    Ok(parsed)
}

#[derive(Default)]
struct Entry {
    id: String,
    title: String,
    uploader: String,
    channel: String,
    duration: f64,
}

/// json.Unmarshal into ytdlpEntry: None on any type error.
fn entry_of(v: &Value) -> Option<Entry> {
    const NAMES: &[&str] = &[
        "id",
        "title",
        "uploader",
        "channel",
        "duration",
        "thumbnail",
        "webpage_url",
        "original_url",
        "url",
    ];
    let mut e = Entry::default();
    let members = match v {
        Value::Null => return Some(e),
        Value::Object(m) => m,
        _ => return None,
    };
    let mut ok = true;
    for (key, val) in members {
        let Some(i) = gojson::field_index(NAMES, key) else {
            continue;
        };
        if i == 4 {
            match val {
                Value::Null => {}
                Value::Num(n) => match n.parse::<f64>() {
                    Ok(f) if f.is_finite() => e.duration = f,
                    _ => ok = false,
                },
                _ => ok = false,
            }
            continue;
        }
        match val {
            Value::Null => {}
            Value::Str(s) => match i {
                0 => e.id = s.clone(),
                1 => e.title = s.clone(),
                2 => e.uploader = s.clone(),
                3 => e.channel = s.clone(),
                _ => {}
            },
            _ => ok = false,
        }
    }
    ok.then_some(e)
}

impl Entry {
    /// ytdlpEntry.toTrack.
    fn to_track(&self, requester_id: &str, requester_name: &str) -> Track {
        let valid_id = self.id.len() == 11
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid_id {
            return Track::default();
        }
        let artist = if self.uploader.is_empty() {
            &self.channel
        } else {
            &self.uploader
        };
        let title = self.title.trim_matches(char::is_whitespace);
        let title = if title.is_empty() { &self.id } else { title };
        let duration = if self.duration > 0.0 && self.duration < i64::MAX as f64 {
            self.duration as i64
        } else {
            0
        };
        Track {
            video_id: self.id.clone(),
            title: truncate_runes(title, 300),
            artist: truncate_runes(artist, 200),
            thumbnail: format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", self.id),
            duration_seconds: duration,
            url: format!("https://www.youtube.com/watch?v={}", self.id),
            requested_by_user_id: requester_id.into(),
            requested_by_name: requester_name.into(),
            ..Track::default()
        }
    }
}

/// extractTracksDetailed: the URL guard, then yt-dlp's metadata.
pub async fn extract(
    parent: &CallerCtx,
    url: &str,
    requester_id: &str,
    requester_name: &str,
) -> Result<Parsed, MusicErr> {
    let ctx = parent.within(Duration::from_secs(30));
    let started = Instant::now();
    validate_url_network(&ctx, url).await?;
    let Some(bin) = ytdlp_path() else {
        return Err(MusicErr::Playback {
            reason: Reason::ToolMissing,
            deadline: false,
            message:
                "audio tool unavailable: yt-dlp not available: executable file not found in %PATH%"
                    .into(),
        });
    };
    let validation = started.elapsed();
    let args = extract_args(url);
    run_extract(&ctx, bin, args, validation, requester_id, requester_name).await
}

/// extractTracksDetailed from its subprocess on.
async fn run_extract(
    ctx: &CallerCtx,
    bin: PathBuf,
    args: Vec<String>,
    validation: Duration,
    requester_id: &str,
    requester_name: &str,
) -> Result<Parsed, MusicErr> {
    let run_started = Instant::now();
    let run = run_command(bin, args, ctx).await;
    let run_time = run_started.elapsed();
    // A cancelled request must not go on with a partial extraction.
    if let Some(cause) = run.ended {
        return Err(interrupted(
            "extraction",
            cause,
            validation,
            run_time,
            &run.stderr,
        ));
    }
    if run.overflow {
        return Err(MusicErr::Internal(
            "music metadata exceeds size limit".into(),
        ));
    }
    let parsed = parse_metadata(&run.stdout, requester_id, requester_name)?;
    let saw = parsed.saw_skipped || run.saw_error || run.run_err.is_some();
    if parsed.tracks.is_empty() {
        eprintln!(
            "WARN service.musicbot yt-dlp metadata diagnostic operation=extraction reason={}",
            classify(
                run.run_err.as_deref().unwrap_or(""),
                false,
                false,
                false,
                &run.stderr
            )
            .as_str()
        );
        let reason = classify(
            run.run_err.as_deref().unwrap_or(""),
            false,
            false,
            false,
            &run.stderr,
        );
        log_failure(
            "extraction",
            validation,
            run_time,
            false,
            reason,
            &run.stderr,
            false,
        );
        if let Some(e) = &run.run_err {
            return Err(MusicErr::Playback {
                reason: classify(e, false, false, false, &run.stderr),
                deadline: false,
                message: format!("yt-dlp metadata failed: {e}"),
            });
        }
        return Err(MusicErr::Playback {
            reason: Reason::Unavailable,
            deadline: false,
            message: "no playable YouTube videos found".into(),
        });
    }
    Ok(Parsed {
        tracks: parsed.tracks,
        saw_skipped: saw,
    })
}

/// logMusicMetadataFailure: the "yt-dlp metadata diagnostic" warning
/// (printed here only when the caller has no line of its own).
fn log_failure(
    operation: &str,
    validation: Duration,
    run: Duration,
    deadline: bool,
    reason: Reason,
    stderr: &str,
    print: bool,
) {
    let rec = crate::logx::Rec::warn("service.musicbot", "yt-dlp metadata diagnostic")
        .str("operation", operation)
        .raw("validation_ms", validation.as_millis())
        .raw("subprocess_ms", run.as_millis())
        .raw("deadline", deadline)
        .str("reason", reason.as_str())
        .str("stderr_tail", &metadata_diagnostic(stderr));
    if print {
        rec.log();
    } else {
        rec.forward();
    }
}

/// musicMetadataDiagnostic: only provider WARNING:/ERROR: lines, with URLs,
/// secrets and video ids masked, the last 1280 characters.
fn metadata_diagnostic(tail: &str) -> String {
    use regex::Regex;
    static RES: OnceLock<[Regex; 4]> = OnceLock::new();
    let [ansi, url, secret, video] = RES.get_or_init(|| {
        [
            Regex::new(r"\x1b\[[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]").expect("ansi"),
            Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>]+"#).expect("url"),
            Regex::new(r#"(?i)\b(?:authorization|proxy-authorization|cookie|set-cookie|password|passphrase|secret|(?:api[-_]?|auth[-_]?)?token|api[-_]?key|ticket)\b\s*["']?\s*[:=].*$"#).expect("secret"),
            Regex::new(r"(\[youtube[^\]]*\]\s+)[A-Za-z0-9_-]{11}:").expect("video"),
        ]
    });
    let clean = ansi.replace_all(tail, "");
    let mut lines = Vec::new();
    for line in clean.split('\n') {
        let line: String = line.chars().filter(|c| !c.is_control()).collect();
        let line = line.trim();
        if !line.starts_with("WARNING:") && !line.starts_with("ERROR:") {
            continue;
        }
        let line = url.replace_all(line, "[url]");
        let line = secret.replace_all(&line, "[redacted]");
        let line = video.replace_all(&line, "${1}[video]:");
        lines.push(crate::redact::redact_secrets(&line));
    }
    let joined: Vec<char> = lines.join(" | ").chars().collect();
    let start = joined.len().saturating_sub(1280);
    joined[start..].iter().collect()
}

/// SearchMusicTracks: at most five YouTube results for a name search.
pub async fn search(parent: &CallerCtx, query: &str) -> Result<Vec<Track>, MusicErr> {
    let query = query.trim_matches(char::is_whitespace);
    if query.is_empty() || query.chars().count() > 100 || query.contains(['\0', '\r', '\n']) {
        return Err(MusicErr::new(
            Sentinel::BadRequest,
            "search query must be 1-100 characters",
        ));
    }
    let ctx = parent.within(Duration::from_secs(20));
    let Some(bin) = ytdlp_path() else {
        return Err(MusicErr::Playback {
            reason: Reason::ToolMissing,
            deadline: false,
            message: "audio tool unavailable: yt-dlp not available".into(),
        });
    };
    run_search(&ctx, bin, search_args(query)).await
}

/// SearchMusicTracks from its subprocess on.
async fn run_search(
    ctx: &CallerCtx,
    bin: PathBuf,
    args: Vec<String>,
) -> Result<Vec<Track>, MusicErr> {
    let validation = Duration::ZERO;
    let run_started = Instant::now();
    let run = run_command(bin, args, ctx).await;
    let run_time = run_started.elapsed();
    // A cancelled request must not go on with a partial extraction.
    if let Some(cause) = run.ended {
        return Err(interrupted(
            "search",
            cause,
            validation,
            run_time,
            &run.stderr,
        ));
    }
    if run.overflow {
        return Err(MusicErr::Internal(
            "music metadata exceeds size limit".into(),
        ));
    }
    let mut tracks = parse_metadata(&run.stdout, "", "")?.tracks;
    tracks.truncate(5);
    if tracks.is_empty() {
        let reason = classify(
            run.run_err.as_deref().unwrap_or(""),
            false,
            false,
            false,
            &run.stderr,
        );
        eprintln!(
            "WARN service.musicbot yt-dlp metadata diagnostic operation=search reason={}",
            reason.as_str()
        );
        log_failure(
            "search",
            validation,
            run_time,
            false,
            reason,
            &run.stderr,
            false,
        );
        return Err(MusicErr::Playback {
            reason,
            deadline: false,
            message: "no YouTube search results".into(),
        });
    }
    Ok(tracks)
}

const ALLOWED_HOSTS: &[&str] = &[
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "www.youtu.be",
    "youtube-nocookie.com",
    "www.youtube-nocookie.com",
];

fn bad(detail: &str) -> MusicErr {
    MusicErr::new(Sentinel::BadRequest, detail)
}

/// validateMusicURLSyntax: the host is returned for the DNS check.
pub fn validate_url_syntax(raw: &str) -> Result<String, MusicErr> {
    let u = crate::msgextras::gourl::parse(raw.as_bytes()).ok_or_else(|| bad("invalid URL"))?;
    let scheme = String::from_utf8_lossy(&u.scheme).to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(bad("unsupported URL scheme"));
    }
    if u.user.is_some() {
        return Err(bad("URL must not contain credentials"));
    }
    let host = String::from_utf8_lossy(&u.hostname()).to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host).to_string();
    let port = String::from_utf8_lossy(&u.port()).into_owned();
    if !port.is_empty() {
        let want = if scheme == "https" { "443" } else { "80" };
        if port != want {
            return Err(bad("non-standard port not allowed"));
        }
    }
    if !ALLOWED_HOSTS.contains(&host.as_str()) {
        return Err(bad("host not allowed"));
    }
    let path = String::from_utf8_lossy(&u.path).into_owned();
    let cleaned = crate::mux::path_clean(&path);
    if cleaned != path && format!("{cleaned}/") != path {
        return Err(bad("non-canonical URL path"));
    }
    validate_url_path(&host, &path)?;
    Ok(host)
}

/// validateMusicURLPath.
fn validate_url_path(host: &str, path: &str) -> Result<(), MusicErr> {
    let unsupported = || {
        bad(&format!(
            "path {} is not a supported YouTube URL",
            crate::social::go_quote(path)
        ))
    };
    match host {
        "youtu.be" | "www.youtu.be" => {
            let trimmed = path.trim_matches('/');
            if trimmed.is_empty() || trimmed.contains('/') {
                return Err(unsupported());
            }
            Ok(())
        }
        _ => {
            const PREFIXES: &[&str] = &[
                "/watch",
                "/playlist",
                "/shorts/",
                "/embed/",
                "/live/",
                "/v/",
            ];
            if PREFIXES.iter().any(|p| path.starts_with(p)) {
                Ok(())
            } else {
                Err(unsupported())
            }
        }
    }
}

/// validateMusicURLNetwork: the syntax check, then every resolved address
/// must be public. A context that ends reads as a failed lookup.
pub async fn validate_url_network(ctx: &CallerCtx, raw: &str) -> Result<(), MusicErr> {
    let host = validate_url_syntax(raw)?;
    if ctx.err().is_some() {
        return Err(bad("DNS lookup failed"));
    }
    let lookup = tokio::task::spawn_blocking(move || {
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Ok(vec![ip]);
        }
        crate::gohttp::resolve(&host, 0).map(|a| a.into_iter().map(|s| s.ip()).collect::<Vec<_>>())
    });
    let found = tokio::select! {
        r = lookup => r,
        _ = ctx.done() => return Err(bad("DNS lookup failed")),
    };
    let Ok(Ok(ips)) = found else {
        return Err(bad("DNS lookup failed"));
    };
    if ips.is_empty() {
        return Err(bad("DNS lookup returned no addresses"));
    }
    if ips.into_iter().any(crate::msgextras::fetch::is_private_ip) {
        return Err(bad("host resolves to a disallowed address"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_like_go() {
        assert_eq!(classify("", true, false, false, ""), Reason::ToolMissing);
        assert_eq!(
            classify(
                "exit status 1",
                false,
                false,
                false,
                "WARNING: x\nERROR: [youtube] abc: Video unavailable\n"
            ),
            Reason::Unavailable
        );
        assert_eq!(
            classify(
                "exit status 1",
                false,
                false,
                false,
                "ERROR: HICHAT_MUSIC_ERROR:geo_blocked"
            ),
            Reason::GeoBlocked
        );
        assert_eq!(
            classify(
                "",
                false,
                false,
                false,
                "ERROR: Sign in to confirm your age"
            ),
            Reason::AgeRestricted
        );
        assert_eq!(classify("x", false, false, true, ""), Reason::Network);
        assert_eq!(classify("x", false, false, false, ""), Reason::Unknown);
    }

    #[test]
    fn url_guard_like_go() {
        assert!(validate_url_syntax("https://www.youtube.com/watch?v=dQw4w9WgXcQ").is_ok());
        assert!(validate_url_syntax("https://youtu.be/dQw4w9WgXcQ").is_ok());
        let msg = |r: Result<String, MusicErr>| match r {
            Err(MusicErr::Go(e)) => e.message(),
            other => format!("{other:?}"),
        };
        assert_eq!(
            msg(validate_url_syntax("ftp://youtube.com/watch")),
            "bad request: unsupported URL scheme"
        );
        assert_eq!(
            msg(validate_url_syntax("https://a@youtube.com/watch")),
            "bad request: URL must not contain credentials"
        );
        assert_eq!(
            msg(validate_url_syntax("https://youtube.com:8443/watch")),
            "bad request: non-standard port not allowed"
        );
        assert_eq!(
            msg(validate_url_syntax("https://evil.example/watch")),
            "bad request: host not allowed"
        );
        assert_eq!(
            msg(validate_url_syntax("https://youtube.com/watch/../redirect")),
            "bad request: non-canonical URL path"
        );
        assert_eq!(
            msg(validate_url_syntax("https://youtube.com/redirect")),
            "bad request: path \"/redirect\" is not a supported YouTube URL"
        );
        assert_eq!(
            msg(validate_url_syntax("https://youtu.be/a/b")),
            "bad request: path \"/a/b\" is not a supported YouTube URL"
        );
        assert!(validate_url_syntax("https://youtube.com:443/watch/").is_ok());
    }

    #[test]
    fn parses_metadata_like_go() {
        let out = b"{\"id\":\"dQw4w9WgXcQ\",\"title\":\"  Song \",\"channel\":\"C\",\"duration\":212.9}\r\nnot json\n{\"id\":\"short\"}\n{\"id\":\"aaaaaaaaaaa\",\"duration\":\"x\"}\n";
        let p = parse_metadata(out, "u", "U").unwrap();
        assert_eq!(p.tracks.len(), 1);
        assert!(p.saw_skipped);
        let t = &p.tracks[0];
        assert_eq!(t.title, "Song");
        assert_eq!(t.artist, "C");
        assert_eq!(t.duration_seconds, 212);
        assert_eq!(t.url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(
            play_args("u", 5)[9..11],
            ["--download-sections".to_string(), "*5-inf".to_string()]
        );
    }

    /// A tool that prints one track; then it ends and leaves its outputs to
    /// a child that runs for 20 s (`held`), or goes on that long itself, in
    /// a child that outlives its kill (`hangs`).
    struct Tool(PathBuf, PathBuf);

    impl Tool {
        fn new(name: &str) -> Tool {
            let file = format!("hichat-metadata-{}-{name}", std::process::id());
            let file = std::env::temp_dir().join(file);
            std::fs::write(&file, "{\"id\":\"dQw4w9WgXcQ\",\"title\":\"Song\"}\n").unwrap();
            let shell = if cfg!(windows) { "cmd" } else { "/bin/sh" };
            Tool(look_path(shell).unwrap(), file)
        }
        fn args(&self, hangs: bool) -> Vec<String> {
            let file = self.1.to_str().unwrap();
            if cfg!(windows) {
                let start: &[&str] = if hangs { &[] } else { &["start", "/b"] };
                [
                    &["/c", "type", file, "&"],
                    start,
                    &["ping", "-n", "21", "127.0.0.1"],
                ]
                .concat()
                .iter()
                .map(|s| s.to_string())
                .collect()
            } else {
                let end = if hangs { "; true" } else { "&" };
                vec!["-c".into(), format!("cat '{file}'; sleep 20 {end}")]
            }
        }
    }

    impl Drop for Tool {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.1);
        }
    }

    fn near(started: Instant, seconds: u64) {
        let (took, want) = (started.elapsed(), Duration::from_secs(seconds));
        // The child that holds the outputs would let go after 20 s.
        assert!(
            took >= want && took < want + Duration::from_secs(8),
            "{took:?}"
        );
    }

    /// The tool has ended, a child of its holds the outputs: they are given
    /// up after WaitDelay, with Go's text, and what was read counts.
    #[tokio::test]
    async fn outputs_held_after_the_exit_are_given_up() {
        let tool = Tool::new("held");
        let ctx = CallerCtx::with_timeout(Duration::from_secs(60));
        let started = Instant::now();
        let (run, extracted, found) = tokio::join!(
            run_command(tool.0.clone(), tool.args(false), &ctx),
            run_extract(
                &ctx,
                tool.0.clone(),
                tool.args(false),
                Duration::ZERO,
                "u",
                "U"
            ),
            run_search(&ctx, tool.0.clone(), tool.args(false)),
        );
        near(started, 5);
        assert_eq!(run.run_err.as_deref(), Some(WAIT_DELAY_EXPIRED));
        assert_eq!(run.ended, None);
        let extracted = extracted.unwrap();
        assert_eq!(extracted.tracks.len(), 1);
        assert!(extracted.saw_skipped, "a run error means a partial result");
        assert_eq!(found.unwrap().len(), 1);
    }

    /// The tool is killed at the end of its time and a child of its holds
    /// the outputs: WaitDelay counts from the kill.
    #[tokio::test]
    async fn outputs_held_after_the_kill_are_given_up() {
        let tool = Tool::new("hangs");
        let ctx = CallerCtx::with_timeout(Duration::from_secs(1));
        let started = Instant::now();
        let (extracted, found) = tokio::join!(
            run_extract(
                &ctx,
                tool.0.clone(),
                tool.args(true),
                Duration::ZERO,
                "u",
                "U"
            ),
            run_search(&ctx, tool.0.clone(), tool.args(true)),
        );
        near(started, 6);
        for (e, operation) in [(extracted.err(), "extraction"), (found.err(), "search")] {
            let Some(MusicErr::Playback {
                reason: Reason::Network,
                deadline: true,
                message,
            }) = e
            else {
                panic!("{operation}: {e:?}")
            };
            let want = format!("music {operation} interrupted: context deadline exceeded");
            assert_eq!(message, want);
        }
    }

    /// The first reason counts, as in Go: a stop that comes while the
    /// outputs of a tool killed at its deadline are awaited is not it.
    #[tokio::test]
    async fn a_stop_after_the_deadline_is_not_the_reason() {
        let tool = Tool::new("late-stop");
        let ctx = CallerCtx::with_timeout(Duration::from_secs(1));
        let started = Instant::now();
        let stop = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            ctx.cancel.cancel();
        };
        let (run, ()) = tokio::join!(run_command(tool.0.clone(), tool.args(true), &ctx), stop);
        near(started, 6);
        assert_eq!(ctx.err(), Some(CtxErr::Canceled));
        assert_eq!(run.ended, Some(CtxErr::DeadlineExceeded));
    }

    /// The end of the call kills the tool, as exec.CommandContext does; a
    /// call that is over starts none, and its URL guard fails.
    #[tokio::test]
    async fn a_cancelled_call_kills_the_tool() {
        let (bin, args): (_, &[&str]) = if cfg!(windows) {
            ("ping", &["-n", "31", "127.0.0.1"])
        } else {
            ("sleep", &["30"])
        };
        let bin = look_path(bin).unwrap();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let ctx = CallerCtx::default();
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ctx.cancel.cancel();
        };
        let started = Instant::now();
        let (r, ()) = tokio::join!(
            run_extract(&ctx, bin.clone(), args.clone(), Duration::ZERO, "u", "U"),
            cancel
        );
        assert!(started.elapsed() < Duration::from_secs(4), "not killed");
        let text = r.err().unwrap().text();
        assert_eq!(text, "music extraction interrupted: context canceled");
        let run = run_command(bin, args, &ctx).await;
        assert_eq!(run.run_err.as_deref(), Some("context canceled"));
        assert_eq!(run.ended, Some(CtxErr::Canceled));
        let guard = validate_url_network(&ctx, "https://youtu.be/dQw4w9WgXcQ").await;
        assert_eq!(
            guard.err().unwrap().text(),
            "bad request: DNS lookup failed"
        );
    }

    /// findExecutable: a directory and a file nobody may execute are not
    /// programs, while a FIFO with execute bits is one (Eaccess decides; a
    /// regular-file check would refuse it); cmd.Run's errors carry Go's
    /// texts.
    #[cfg(unix)]
    #[tokio::test]
    async fn look_path_and_run_errors_follow_go() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        /// Removes the directory however the test ends.
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        unsafe extern "C" {
            fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
        }
        let dir =
            Scratch(std::env::temp_dir().join(format!("hichat-lookpath-{}", std::process::id())));
        let dir = &dir.0;
        std::fs::create_dir_all(dir.join("sub")).expect("dir");
        let plain = dir.join("plain");
        let tool = dir.join("tool");
        let fifo = dir.join("fifo");
        std::fs::write(&plain, b"#!/bin/sh\n").expect("plain");
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        // Written by another process. Were it open for writing here, a child
        // that another test starts at that moment would hold it open too
        // until its exec, and running it would be "text file busy".
        let script = r#"printf '#!/bin/sh\nkill -USR1 $$\n' > "$0" && chmod 755 "$0""#;
        let written = std::process::Command::new("sh")
            .args(["-c", script])
            .arg(&tool)
            .status();
        assert!(written.expect("sh").success());
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("path");
        // SAFETY: c is NUL-terminated and outlives the call.
        assert_eq!(unsafe { mkfifo(c.as_ptr(), 0o755) }, 0, "mkfifo");
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ten = || CallerCtx::with_timeout(Duration::from_secs(10));
        let p = |p: &std::path::Path| p.to_str().expect("utf-8").to_string();
        assert_eq!(look_path(&p(&plain)), None);
        assert_eq!(look_path(&p(&dir.join("sub"))), None);
        assert_eq!(look_path(&p(&fifo)), Some(fifo.clone()));
        assert_eq!(look_path(&p(&tool)), Some(tool.clone()));
        // Go's own exec tests retry on ETXTBSY for the same reason.
        let mut run = run_command(tool.clone(), Vec::new(), &ten()).await;
        for _ in 0..20 {
            if !run
                .run_err
                .as_deref()
                .is_some_and(|e| e.ends_with("text file busy"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            run = run_command(tool.clone(), Vec::new(), &ten()).await;
        }
        assert_eq!(
            run.run_err.as_deref(),
            Some("signal: user defined signal 1")
        );
        let gone = dir.join("gone");
        let run = run_command(gone.clone(), Vec::new(), &ten()).await;
        assert_eq!(
            run.run_err,
            Some(format!(
                "fork/exec {}: no such file or directory",
                gone.display()
            ))
        );
    }
}
