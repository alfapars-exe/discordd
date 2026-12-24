//! services/music_bot_pipeline.go, the per-track half: playTrack after its
//! URL guard. yt-dlp writes the source audio to a pipe, ffmpeg reads it at
//! its native rate and writes Ogg/Opus (libopus, 128 kbit/s, 20 ms frames,
//! one packet per page) to the server, and the pump thread
//! (`lk::pump`, pumpOggToTrack) hands each page to the published track as
//! one 20 ms sample under the bot's sample clock (musicSampleController,
//! built by `PlaybackCtl::controller`).
//!
//! Everything is Go's: the argv (playTrackFFmpegArgs), the process tree and
//! its pipes, the start order, the stderr tails, the kill on Skip/Seek/Stop,
//! the 45 s stall watchdog fed by every parsed page, the 3 s reap grace, the
//! exit statuses in the failure text, the classification and the log
//! records.

use super::Track;
use super::ctx::CancelToken;
use super::lk::pump::{self, PumpError, TrackSink};
use super::metadata::{self, Failure, Reason};
use super::service::PlaybackCtl;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// trackStallTimeout / trackStallPollInterval.
const STALL_TIMEOUT: Duration = Duration::from_secs(45);
const STALL_POLL: Duration = Duration::from_secs(5);
/// playTrackReapGrace.
const REAP_GRACE: Duration = Duration::from_secs(3);
/// subprocessWaitDelay.
pub(super) const WAIT_DELAY: Duration = Duration::from_secs(5);
/// exec.ErrWaitDelay.
pub(super) const WAIT_DELAY_EXPIRED: &str = "exec: WaitDelay expired before I/O complete";
/// ffmpegStderrTailBytes.
const FFMPEG_TAIL: usize = 2 << 10;
/// maxPlaybackErrorLineLen.
const MAX_ERROR_LINE: usize = 300;

const LOG: &str = "service.musicbot";

/// The published track as one track's pump sees it (playTrack's `sink` and
/// `ready`). Both run on the pump thread with the bot's state lock held, as
/// Go's WriteSample and `ready` run under bot.mu, so neither may take that
/// lock.
pub struct TrackOut {
    /// The write half: `write_sample` under the bot lock, `flush` after it.
    pub sink: Box<dyn TrackSink + Send>,
    /// Go's `ready` (music_bot_pipeline.go:689-700): the track is bound,
    /// the room is connected and the publisher peer connection is
    /// connected.
    pub ready: Box<dyn Fn() -> bool + Send>,
}

impl TrackSink for Box<dyn TrackSink + Send> {
    fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), String> {
        (**self).write_sample(data, duration)
    }
    fn flush(&mut self) {
        (**self).flush()
    }
}

/// newTailBuffer: the last `cap` bytes written.
#[derive(Clone)]
struct Tail {
    buf: Arc<Mutex<Vec<u8>>>,
    cap: usize,
}

impl Tail {
    fn new(cap: usize) -> Tail {
        Tail {
            buf: Arc::new(Mutex::new(Vec::new())),
            cap,
        }
    }
    fn write(&self, p: &[u8]) {
        let mut b = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        if p.len() >= self.cap {
            b.clear();
            b.extend_from_slice(&p[p.len() - self.cap..]);
            return;
        }
        let over = (b.len() + p.len()).saturating_sub(self.cap);
        if over > 0 {
            b.drain(..over);
        }
        b.extend_from_slice(p);
    }
    /// The bytes as they came: a tool's output need not be UTF-8, and Go
    /// quotes the byte itself.
    fn bytes(&self) -> Vec<u8> {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// strconv.Quote(truncateRunes(lastYtDlpErrorLine(tail), 300)); None without
/// such a line (music_bot_errors.go:178-199). Only a line that is cut has
/// its invalid bytes replaced (string of []rune).
fn quoted_error_line(tail: &[u8]) -> Option<String> {
    let line = tail
        .rsplit(|b| *b == b'\n')
        .map(trim_space)
        .find(|l| l.starts_with(b"ERROR:"))?;
    let runes = crate::gojson::go_lossy(line);
    Some(if runes.chars().count() > MAX_ERROR_LINE {
        crate::social::go_quote(&metadata::truncate_runes(&runes, MAX_ERROR_LINE))
    } else {
        crate::social::go_quote_bytes(line)
    })
}

/// strings.TrimSpace: an invalid byte is no space.
fn trim_space(mut s: &[u8]) -> &[u8] {
    if let Some(first) = s.utf8_chunks().next() {
        s = &s[first.valid().len() - first.valid().trim_start().len()..];
    }
    if let Some(last) = s.utf8_chunks().last()
        && last.invalid().is_empty()
    {
        s = &s[..s.len() - (last.valid().len() - last.valid().trim_end().len())];
    }
    s
}

/// The copy of a child's output, while it runs.
pub(super) struct TailCopy {
    /// Set at the end of the pipe.
    done: Arc<AtomicBool>,
    #[cfg(unix)]
    task: tokio::task::AbortHandle,
}

impl TailCopy {
    pub(super) fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// WaitDelay is over: exec.Cmd.Wait closes its end of the pipe, which
    /// ends the copy (os/exec exec.go awaitGoroutines). On Windows a
    /// blocked read cannot be taken back; its thread ends when whoever holds
    /// the pipe does.
    pub(super) fn give_up(&self) {
        #[cfg(unix)]
        self.task.abort();
    }
}

fn copy_tail(src: ChildStderr, tail: Tail) -> TailCopy {
    copy_out(src, move |p| tail.write(p), || {})
}

/// os/exec's copying goroutine: what a tool writes goes to `write`, and
/// `closed` runs at the end of the pipe (not after `give_up`).
#[cfg(unix)]
pub(super) fn copy_out(
    src: impl Into<std::os::fd::OwnedFd>,
    mut write: impl FnMut(&[u8]) + Send + 'static,
    closed: impl FnOnce() + Send + 'static,
) -> TailCopy {
    use tokio::io::AsyncReadExt;
    let src = tokio::net::unix::pipe::Receiver::from_owned_fd(src.into());
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 16 << 10];
        if let Ok(mut src) = src {
            while let Ok(n @ 1..) = src.read(&mut buf).await {
                write(&buf[..n]);
            }
        }
        flag.store(true, Ordering::SeqCst);
        closed();
    });
    TailCopy {
        done,
        task: task.abort_handle(),
    }
}

#[cfg(not(unix))]
pub(super) fn copy_out(
    mut src: impl std::io::Read + Send + 'static,
    mut write: impl FnMut(&[u8]) + Send + 'static,
    closed: impl FnOnce() + Send + 'static,
) -> TailCopy {
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 << 10];
        while let Ok(n @ 1..) = src.read(&mut buf) {
            write(&buf[..n]);
        }
        flag.store(true, Ordering::SeqCst);
        closed();
    });
    TailCopy { done }
}

/// The two children. Killing is what exec.CommandContext does when the
/// track's context ends: each direct child, no process group.
struct Procs {
    yt: Mutex<Child>,
    ff: Mutex<Child>,
    reaped: AtomicBool,
}

impl Procs {
    fn kill(&self) {
        let _ = self.ff.lock().unwrap_or_else(|e| e.into_inner()).kill();
        let _ = self.yt.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
    fn try_wait(child: &Mutex<Child>) -> Option<std::io::Result<ExitStatus>> {
        let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
        match c.try_wait() {
            Ok(Some(status)) => Some(Ok(status)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        }
    }
}

/// The deferred reap(0): a play future that is dropped (shutdown) or
/// unwinds must not leave the pair running.
struct KillOnDrop(Arc<Procs>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !self.0.reaped.load(Ordering::SeqCst) {
            self.0.kill();
            // Collect the exit statuses off the async threads.
            let procs = self.0.clone();
            std::thread::spawn(move || {
                let _ = procs.yt.lock().unwrap_or_else(|e| e.into_inner()).wait();
                let _ = procs.ff.lock().unwrap_or_else(|e| e.into_inner()).wait();
            });
        }
    }
}

/// The running pair and what is read from it. Dropped, it is killed and
/// collected.
struct Started {
    procs: KillOnDrop,
    ff_out: ChildStdout,
    /// yt-dlp's, ffmpeg's.
    stderr: [ChildStderr; 2],
}

/// Which of the two did not start.
enum StartError {
    Ffmpeg(std::io::Error),
    YtDlp(std::io::Error),
}

/// ff.Start(), then yt.Start() (music_bot_pipeline.go:603-625); both blocking.
/// Neither starts once `cancel` has ended (os/exec exec.go, Start).
fn start_pair(
    mut ff_cmd: Command,
    mut yt_cmd: Command,
    cancel: &CancelToken,
) -> Result<Started, StartError> {
    let start = |cmd: &mut Command| {
        if cancel.is_cancelled() {
            return Err(std::io::Error::other("context canceled"));
        }
        cmd.spawn()
    };
    let mut ff = start(&mut ff_cmd).map_err(StartError::Ffmpeg)?;
    // ffmpeg holds its own copy of the pipe's read end now. Dropping the
    // command drops ours, or yt-dlp would never see the pipe break when
    // ffmpeg dies.
    drop(ff_cmd);
    let mut yt = match start(&mut yt_cmd) {
        Ok(c) => c,
        Err(e) => {
            let _ = ff.kill();
            let _ = ff.wait();
            return Err(StartError::YtDlp(e));
        }
    };
    // The same for the write end: ffmpeg must see the end of its input
    // when yt-dlp exits.
    drop(yt_cmd);
    let ff_out = ff.stdout.take().expect("piped stdout");
    let stderr = [&mut yt, &mut ff].map(|c| c.stderr.take().expect("piped stderr"));
    Ok(Started {
        procs: KillOnDrop(Arc::new(Procs {
            yt: Mutex::new(yt),
            ff: Mutex::new(ff),
            reaped: AtomicBool::new(false),
        })),
        ff_out,
        stderr,
    })
}

/// Runs the two starts off the async workers. A start that is running goes
/// on when the caller is dropped; its result is then dropped, which kills
/// the pair.
async fn off_worker(
    start: impl FnOnce() -> Result<Started, StartError> + Send + 'static,
) -> Result<Started, StartError> {
    match tokio::task::spawn_blocking(start).await {
        Ok(r) => r,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        // The runtime ends; nothing was started.
        Err(e) => Err(StartError::Ffmpeg(std::io::Error::other(e))),
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// (*exec.ExitError).Error for a finished child; None for a clean exit,
/// the wait error's text if waiting failed. The status text is
/// `ops::backup::exit_text`, the one port of os.ProcessState.String.
fn exit_text(status: std::io::Result<ExitStatus>) -> Option<String> {
    pump::exit_text(status)
}

/// What exec.Cmd.Wait says of a clean exit when the context ended before it
/// was collected. The kill counts as delivered on Unix, where the process is
/// a zombie; Windows refuses it (in the system's language).
fn canceled_text() -> String {
    if cfg!(windows) {
        const ERROR_ACCESS_DENIED: i32 = 5;
        let e = std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED).to_string();
        let e = e.split(" (os error").next().unwrap_or_default();
        format!("exec: canceling Cmd: TerminateProcess: {e}")
    } else {
        "context canceled".to_string()
    }
}

/// yt.Wait(); ff.Wait() with the reaper's grace (music_bot_pipeline.go:
/// 649-673): with none the pair is killed first; otherwise it gets `grace` to
/// exit by itself. One after the other: ffmpeg is not collected before
/// yt-dlp and its stderr are through, so a grace that ends meanwhile is the
/// end of ffmpeg as well. A stderr pipe that stays open is given WaitDelay
/// from the process's exit, or from the kill if that was earlier.
/// `canceled`: the track's context ended by itself (watchdog, Skip, Seek).
fn reap(
    procs: &Procs,
    grace: Duration,
    canceled: impl Fn() -> bool,
    tails: [TailCopy; 2],
) -> (Option<String>, Option<String>) {
    let started = Instant::now();
    let mut killed: Option<Instant> = None;
    let mut poll = |wait: bool| {
        if killed.is_none() && (canceled() || started.elapsed() >= grace) {
            procs.kill();
            killed = Some(Instant::now());
        }
        if wait {
            std::thread::sleep(Duration::from_millis(10));
        }
        killed
    };
    let mut tails = tails.into_iter();
    let mut wait = |child: &Mutex<Child>| {
        let mut killed = poll(false);
        let status = loop {
            if let Some(status) = Procs::try_wait(child) {
                break status;
            }
            killed = poll(true);
        };
        let mut text = exit_text(status).or_else(|| killed.map(|_| canceled_text()));
        let tail = tails.next().expect("one for each");
        let end = killed.unwrap_or_else(Instant::now) + WAIT_DELAY;
        while !tail.done() && Instant::now() < end {
            poll(true);
        }
        if !tail.done() {
            tail.give_up();
            text.get_or_insert_with(|| WAIT_DELAY_EXPIRED.to_string());
        }
        text
    };
    let yt = wait(&procs.yt);
    let ff = wait(&procs.ff);
    procs.reaped.store(true, Ordering::SeqCst);
    (yt, ff)
}

/// The stall watchdog's shared state.
struct Stall {
    last: Mutex<Instant>,
    fired: AtomicBool,
}

impl Stall {
    fn progress(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
    fn since(&self) -> Duration {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }
}

fn not_found(tool: &str) -> String {
    let var = if cfg!(windows) { "%PATH%" } else { "$PATH" };
    format!("exec: \"{tool}\": executable file not found in {var}")
}

fn tool_missing(message: String) -> Failure {
    Failure {
        reason: Reason::ToolMissing,
        deadline: false,
        message: format!("audio tool unavailable: {message}"),
    }
}

/// playTrack from the tool lookup on. Ok is a finished, skipped or stopped
/// track; Err is the classified failure (a Seek's kill lands here too, and
/// the play loop discards it before the replay, as in Go).
pub async fn play(
    out: TrackOut,
    track: &Track,
    offset_seconds: u64,
    ctl: PlaybackCtl,
) -> Result<(), Failure> {
    let probe = ctl.probe();
    let cancel = ctl.cancel.clone();
    let channel_id = probe.channel_id().to_string();
    let ended_on_purpose = || cancel.is_cancelled() || probe.kill_requested();

    let Some(yt_bin) = metadata::ytdlp_path() else {
        if ended_on_purpose() {
            return Ok(());
        }
        return Err(tool_missing(format!(
            "yt-dlp not available: {}",
            not_found(super::worker::ytdlp_name())
        )));
    };
    let Some(ff_bin) = metadata::ffmpeg_path() else {
        if ended_on_purpose() {
            return Ok(());
        }
        return Err(tool_missing(format!(
            "ffmpeg not available: {}",
            not_found("ffmpeg")
        )));
    };

    // yt-dlp's stdout is ffmpeg's stdin: an OS pipe between the two, the
    // server copies nothing.
    let (pipe_r, pipe_w) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => {
            crate::logx::Rec::error(LOG, "playTrack: yt-dlp stdout pipe failed")
                .err("err", &e.to_string())
                .log();
            return Err(Failure {
                reason: metadata::classify(&format!("yt-dlp pipe: {e}"), false, false, false, ""),
                deadline: false,
                message: format!("yt-dlp pipe: {e}"),
            });
        }
    };
    let yt_tail = Tail::new(metadata::YTDLP_TAIL);
    let ff_tail = Tail::new(FFMPEG_TAIL);

    // ffmpeg first, then yt-dlp.
    let mut ff_cmd = Command::new(&ff_bin);
    ff_cmd
        .args(pump::FFMPEG_ARGS)
        .stdin(Stdio::from(pipe_r))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut yt_cmd = Command::new(&yt_bin);
    super::worker::pass_socket(&mut yt_cmd);
    yt_cmd
        .args(metadata::play_args(&track.url, offset_seconds))
        .stdin(Stdio::null())
        .stdout(Stdio::from(pipe_w))
        .stderr(Stdio::piped());
    let ctx = cancel.clone();
    let started = match off_worker(move || start_pair(ff_cmd, yt_cmd, &ctx)).await {
        Ok(s) => s,
        Err(e) => {
            let (tool, e) = match e {
                StartError::Ffmpeg(e) => ("ffmpeg", e),
                StartError::YtDlp(e) => ("yt-dlp", e),
            };
            if ended_on_purpose() {
                crate::logx::Rec::info(
                    LOG,
                    &format!("playTrack: {tool} start interrupted by skip/stop"),
                )
                .str("channel_id", &channel_id)
                .err("err", &e.to_string())
                .log();
                return Ok(());
            }
            crate::logx::Rec::error(
                LOG,
                &format!("playTrack: {tool} start failed (binary missing in PATH?)"),
            )
            .err("err", &e.to_string())
            .log();
            return Err(tool_missing(format!("{tool} start: {e}")));
        }
    };
    let Started {
        procs: kill_on_drop,
        ff_out,
        stderr: [yt_stderr, ff_stderr],
    } = started;
    let procs = kill_on_drop.0.clone();
    let pid = |c: &Mutex<Child>| c.lock().unwrap_or_else(|e| e.into_inner()).id();
    crate::logx::Rec::info(LOG, "playTrack: pipeline started")
        .raw("ytdlp_pid", pid(&procs.yt))
        .raw("ffmpeg_pid", pid(&procs.ff))
        .log();
    let tails = [
        copy_tail(yt_stderr, yt_tail.clone()),
        copy_tail(ff_stderr, ff_tail.clone()),
    ];

    // exec.CommandContext: the end of the track's context (Skip, Seek,
    // Stop, the watchdog) kills both children. A Skip or Stop that landed
    // while the pipeline was starting is seen here at once.
    let killer = {
        let (procs, cancel, probe) = (procs.clone(), cancel.clone(), probe.clone());
        AbortOnDrop(tokio::spawn(async move {
            if !probe.kill_requested() {
                cancel.cancelled().await;
            }
            procs.kill();
        }))
    };

    // Stall watchdog: progress is one Ogg page parsed from ffmpeg's output;
    // a paused bot counts as progress.
    let stall = Arc::new(Stall {
        last: Mutex::new(Instant::now()),
        fired: AtomicBool::new(false),
    });
    let watchdog = {
        let (stall, cancel, probe) = (stall.clone(), cancel.clone(), probe.clone());
        let channel_id = channel_id.clone();
        AbortOnDrop(tokio::spawn(async move {
            if !stalled(&stall, STALL_TIMEOUT, STALL_POLL, &cancel, || {
                probe.paused()
            })
            .await
            {
                return;
            }
            stall.fired.store(true, Ordering::SeqCst);
            crate::logx::Rec::warn(LOG, "stall watchdog: no audio progress, killing pipeline")
                .str("timeout", &go_duration(STALL_TIMEOUT))
                .str("channel_id", &channel_id)
                .log();
            cancel.cancel();
        }))
    };

    // pumpOggToTrack(ffOut, controller, watchdog.progress) on its own OS
    // thread (plan-v2 10.1); this task waits for it off the runtime threads.
    let controller = ctl.controller(out.sink, out.ready);
    let progress = {
        let stall = stall.clone();
        move || stall.progress()
    };
    // `ff_out` stays open until both tools are collected: ff.Wait closes it
    // in Go, so a tool that plays on after the pump failed blocks on its
    // full pipe and is killed when the grace ends.
    let (pump_err, ff_out) = match pump::spawn_pump(ff_out, controller, progress) {
        Ok(thread) => match tokio::task::spawn_blocking(move || thread.join()).await {
            Ok(Ok((result, ff_out))) => (result.err(), Some(ff_out)),
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(e) => (Some(PumpError::Failed(e.to_string())), None),
        },
        Err(e) => (Some(PumpError::Failed(e.to_string())), None),
    };
    let pump_err = pump_err.map(|e| e.to_string());

    // Skip/Stop: the exit status is irrelevant, so the next track is not
    // held for the grace period.
    let grace = if probe.kill_requested() {
        Duration::ZERO
    } else {
        REAP_GRACE
    };
    let reaper = {
        let (procs, cancel) = (procs.clone(), cancel.clone());
        tokio::task::spawn_blocking(move || reap(&procs, grace, || cancel.is_cancelled(), tails))
    };
    let (yt_err, ff_err) = match reaper.await {
        Ok(r) => r,
        Err(e) => (Some(e.to_string()), None),
    };
    drop(ff_out);
    drop(killer);
    drop(watchdog);

    if probe.skipped_or_stopped() {
        // Killed on purpose: not a playback failure.
        return Ok(());
    }

    let yt_stderr = yt_tail.bytes();
    let failure = if stall.fired.load(Ordering::SeqCst) {
        Failure {
            reason: Reason::Stalled,
            deadline: false,
            message: format!(
                "playback stalled: no audio progress for {}",
                go_duration(STALL_TIMEOUT)
            ),
        }
    } else if pump_err.is_some() || yt_err.is_some() || ff_err.is_some() {
        let mut cause = match (&pump_err, &yt_err) {
            (None, Some(y)) => format!("yt-dlp exit: {y}"),
            (Some(p), Some(y)) => format!("{p}; yt-dlp exit: {y}"),
            (Some(p), None) => p.clone(),
            (None, None) => String::new(),
        };
        if let Some(f) = &ff_err {
            // errors.Join: one error per line.
            if !cause.is_empty() {
                cause.push('\n');
            }
            cause.push_str(&format!("ffmpeg exit: {f}"));
        }
        let text = crate::gojson::go_lossy(&yt_stderr);
        let reason = metadata::classify(&cause, false, false, false, &text);
        if let Some(line) = quoted_error_line(&yt_stderr) {
            cause = format!("yt-dlp: {line}: {cause}");
        }
        Failure {
            reason,
            deadline: false,
            message: cause,
        }
    } else {
        return Ok(());
    };

    // Server-side only; subprocess output is quoted.
    crate::logx::Rec::warn(LOG, "playTrack failed")
        .str("channel_id", &channel_id)
        .str("video_id", &track.video_id)
        .str("reason", failure.reason.as_str())
        .err("err", &failure.message)
        .str("yt_stderr_tail", &crate::social::go_quote_bytes(&yt_stderr))
        .str(
            "ff_stderr_tail",
            &crate::social::go_quote_bytes(&ff_tail.bytes()),
        )
        .err("yt_exit", yt_err.as_deref().unwrap_or(""))
        .err("ff_exit", ff_err.as_deref().unwrap_or(""))
        .log();
    Err(failure)
}

/// The stall watchdog's loop (music_bot_pipeline.go:840-872): true once a
/// poll finds no progress for `timeout`, false when the track ends first.
///
/// The polls keep to their schedule, as time.NewTicker's do: a sleep after
/// every poll runs late by the timer's grain each time, and nine of them
/// are enough to end a song at 45 s that Go ends at 50 s (the first page,
/// at some 0.1 s, is the last progress of a song nobody can hear).
async fn stalled(
    stall: &Stall,
    timeout: Duration,
    poll: Duration,
    ended: &CancelToken,
    paused: impl Fn() -> bool,
) -> bool {
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + poll, poll);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ended.cancelled() => return false,
            _ = ticks.tick() => {}
        }
        if paused() {
            stall.progress();
        } else if stall.since() >= timeout {
            return true;
        }
    }
}

/// time.Duration.String for whole seconds below a minute.
fn go_duration(d: Duration) -> String {
    format!("{}s", d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// yt-dlp's last ERROR line in the error text: the results of Go's
    /// lastYtDlpErrorLine, truncateRunes and strconv.Quote
    /// (tools/yt-error-line-vectors.go).
    #[test]
    fn error_lines_match_go() {
        let vectors = include_str!("../../tests/yt_error_line_go_vectors.txt");
        for l in vectors.lines() {
            let (tail, want) = l.split_once('\t').unwrap();
            let tail = hex::decode(tail).unwrap();
            assert_eq!(quoted_error_line(&tail).unwrap_or_default(), want);
        }
        assert!(vectors.lines().count() > 20);
    }

    /// The watchdog's polls keep to their schedule: with the last progress
    /// just after the start, the tenth poll fires, not a ninth that has
    /// drifted past the timeout.
    #[tokio::test]
    async fn the_stall_watchdog_polls_on_schedule() {
        let ms = Duration::from_millis;
        let run = async |progress_at: Option<Duration>, paused_polls: usize| {
            let stall = Stall {
                last: Mutex::new(Instant::now()),
                fired: AtomicBool::new(false),
            };
            let polls = std::sync::atomic::AtomicUsize::new(0);
            let started = Instant::now();
            let ended = CancelToken::default();
            let watch = stalled(&stall, ms(900), ms(100), &ended, || {
                polls.fetch_add(1, Ordering::SeqCst) < paused_polls
            });
            let page = async {
                if let Some(at) = progress_at {
                    tokio::time::sleep(at).await;
                    stall.progress();
                }
            };
            let (fired, ()) = tokio::join!(watch, page);
            assert!(fired);
            (polls.load(Ordering::SeqCst), started.elapsed())
        };
        let (polls, after) = run(Some(ms(20)), 0).await;
        assert_eq!(polls, 10);
        assert!(after >= ms(990) && after < ms(1090), "{after:?}");
        // A paused poll is progress: three of them, then the timeout.
        let (polls, _) = run(None, 3).await;
        assert!((12..=13).contains(&polls), "{polls}");
    }

    #[tokio::test]
    async fn the_stall_watchdog_ends_with_the_track() {
        let stall = Stall {
            last: Mutex::new(Instant::now()),
            fired: AtomicBool::new(false),
        };
        let ended = CancelToken::default();
        ended.cancel();
        let poll = Duration::from_millis(50);
        assert!(!stalled(&stall, Duration::from_secs(9), poll, &ended, || false).await);
    }

    /// A child that lives for 30 s unless it is killed. It holds `alive`,
    /// whose other end is at its end when the child is gone.
    fn long(alive: std::io::PipeWriter) -> Command {
        let (bin, args): (_, &[&str]) = if cfg!(windows) {
            ("ping", &["-n", "30", "127.0.0.1"])
        } else {
            ("sleep", &["30"])
        };
        let mut c = Command::new(bin);
        c.args(args)
            .stdin(alive)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// Reads to the end: true if it came well before the 30 s.
    async fn gone(mut alive: std::io::PipeReader) -> bool {
        let read = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            std::io::Read::read(&mut alive, &mut [0]).unwrap();
            started.elapsed()
        });
        read.await.unwrap() < Duration::from_secs(15)
    }

    /// play() dropped while the two starts run: they run to their end off
    /// the async worker (this runtime has only one), and neither child
    /// stays.
    #[tokio::test]
    async fn a_play_dropped_while_the_tools_start_leaves_no_child() {
        use std::sync::mpsc;
        let ((ff_r, ff_w), (yt_r, yt_w)) = (std::io::pipe().unwrap(), std::io::pipe().unwrap());
        let (running, is_running) = tokio::sync::oneshot::channel();
        let (go_on, held) = mpsc::channel::<()>();
        let (started, has_started) = tokio::sync::oneshot::channel();
        let play = tokio::spawn(off_worker(move || {
            running.send(()).unwrap();
            held.recv_timeout(Duration::from_secs(10)).unwrap();
            let pair = start_pair(long(ff_w), long(yt_w), &CancelToken::default());
            started.send(pair.is_ok()).unwrap();
            pair
        }));
        is_running.await.unwrap();
        play.abort();
        assert!(play.await.err().unwrap().is_cancelled());
        go_on.send(()).unwrap();
        assert!(has_started.await.unwrap());
        assert!(gone(ff_r).await, "ffmpeg stays");
        assert!(gone(yt_r).await, "yt-dlp stays");
    }

    /// yt-dlp does not start: ffmpeg is killed and collected, and the error
    /// names yt-dlp.
    #[tokio::test]
    async fn ffmpeg_does_not_outlive_a_failed_yt_dlp_start() {
        let (alive, held) = std::io::pipe().unwrap();
        let missing = Command::new("hichat-no-such-tool");
        let started = Instant::now();
        let r = off_worker(move || start_pair(long(held), missing, &CancelToken::default())).await;
        assert!(started.elapsed() < Duration::from_secs(15), "not killed");
        assert!(matches!(r, Err(StartError::YtDlp(_))));
        assert!(gone(alive).await);
    }

    /// A song whose context has ended starts neither tool (os/exec exec.go,
    /// Start).
    #[tokio::test]
    async fn no_tool_starts_after_the_songs_end() {
        let ended = CancelToken::default();
        ended.cancel();
        let ((ff_r, ff_w), (yt_r, yt_w)) = (std::io::pipe().unwrap(), std::io::pipe().unwrap());
        let r = start_pair(long(ff_w), long(yt_w), &ended);
        let Err(StartError::Ffmpeg(e)) = r else {
            panic!("ffmpeg started")
        };
        assert_eq!(e.to_string(), "context canceled");
        assert!(gone(ff_r).await && gone(yt_r).await);
    }

    /// A process that is gone while its child keeps the stderr pipe: Wait
    /// returns after WaitDelay with its error, and our end of the pipe is
    /// closed by then (music_bot_pipeline.go:587-588).
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_stderr_pipe_is_given_up() {
        let sh = |script: &str| {
            Command::new("sh")
                .args(["-c", script])
                .stderr(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        // The second write, after we have closed, ends its writer.
        let mark = std::env::temp_dir().join(format!("hichat-tail-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let held = format!(
            "echo said >&2; (trap '' PIPE; sleep 7; echo more >&2 || touch {}) &",
            mark.display()
        );
        let (mut yt, mut ff) = (sh(&held), sh("true"));
        let tail = Tail::new(100);
        let tails = [
            copy_tail(yt.stderr.take().unwrap(), tail.clone()),
            copy_tail(ff.stderr.take().unwrap(), Tail::new(100)),
        ];
        let procs = Arc::new(Procs {
            yt: Mutex::new(yt),
            ff: Mutex::new(ff),
            reaped: AtomicBool::new(false),
        });
        let started = Instant::now();
        let r = tokio::task::spawn_blocking(move || reap(&procs, REAP_GRACE, || false, tails))
            .await
            .unwrap();
        let took = started.elapsed();
        let want = "exec: WaitDelay expired before I/O complete".to_string();
        // The grace ended before ffmpeg was collected (the_reaper_matches_go).
        assert_eq!(r, (Some(want), Some("context canceled".to_string())));
        assert!(took >= WAIT_DELAY && took < WAIT_DELAY + Duration::from_secs(1));
        assert_eq!(tail.bytes(), b"said\n");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(mark.exists(), "the pipe is still open");
        let _ = std::fs::remove_file(&mark);
    }

    /// Go's reaper over the same scripts (tools/reap-vectors.go): both texts
    /// and how long it takes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_reaper_matches_go() {
        let vectors = if cfg!(windows) {
            include_str!("../../tests/reap_go_vectors_windows.txt")
        } else {
            include_str!("../../tests/reap_go_vectors_linux.txt")
        };
        let mut runs = Vec::new();
        for line in vectors.lines() {
            runs.push(tokio::spawn(async move {
                let f: Vec<&str> = line.split('|').collect();
                let ms = |s: &str| Duration::from_millis(s.parse().unwrap());
                let start = |script: &str| {
                    let (shell, flag) = if cfg!(windows) {
                        ("cmd", "/C")
                    } else {
                        ("sh", "-c")
                    };
                    Command::new(shell)
                        .args([flag, script])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap()
                };
                let (mut ff, mut yt) = (start(f[4]), start(f[3]));
                let tails = [
                    copy_tail(yt.stderr.take().unwrap(), Tail::new(100)),
                    copy_tail(ff.stderr.take().unwrap(), Tail::new(100)),
                ];
                let procs = Procs {
                    yt: Mutex::new(yt),
                    ff: Mutex::new(ff),
                    reaped: AtomicBool::new(false),
                };
                tokio::time::sleep(ms(f[2])).await;
                let grace = ms(f[1]);
                let started = Instant::now();
                let (yt, ff) =
                    tokio::task::spawn_blocking(move || reap(&procs, grace, || false, tails))
                        .await
                        .unwrap();
                // Windows says why in its own language.
                let kind = |s: &str| match s.split_once("TerminateProcess: ") {
                    Some((before, why)) => {
                        assert!(!why.is_empty() && !why.contains("os error"), "{why}");
                        before.to_string()
                    }
                    None => s.to_string(),
                };
                let got = [yt, ff].map(|t| kind(&t.unwrap_or_default()));
                assert_eq!(got, [kind(f[5]), kind(f[6])], "{line}");
                let (took, go) = (
                    started.elapsed().as_secs_f64(),
                    f[7].parse::<f64>().unwrap(),
                );
                assert!((go - 0.1..go + 0.9).contains(&took), "{line}: {took}");
            }));
        }
        assert!(runs.len() >= 4);
        for run in runs {
            run.await.unwrap();
        }
    }

    /// What Go prints for a child's end (os.ProcessState.String through
    /// `ops::backup::exit_text`): the code in decimal, a Windows NTSTATUS in
    /// hexadecimal, a signal by its Linux name.
    #[test]
    fn exit_texts_like_go() {
        #[cfg(windows)]
        let exited = |code: u32| {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code)
        };
        #[cfg(unix)]
        let exited = |code: u32| {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw((code as i32 & 0xff) << 8)
        };
        assert_eq!(exit_text(Ok(exited(0))), None);
        assert_eq!(exit_text(Ok(exited(1))).as_deref(), Some("exit status 1"));
        assert_eq!(
            exit_text(Ok(exited(101))).as_deref(),
            Some("exit status 101")
        );
        #[cfg(windows)]
        {
            assert_eq!(
                exit_text(Ok(exited(65535))).as_deref(),
                Some("exit status 65535")
            );
            assert_eq!(
                exit_text(Ok(exited(65536))).as_deref(),
                Some("exit status 0x10000")
            );
            assert_eq!(
                exit_text(Ok(exited(0xC000_0005))).as_deref(),
                Some("exit status 0xc0000005")
            );
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::ExitStatusExt;
            let signaled = |raw: i32| exit_text(Ok(ExitStatus::from_raw(raw)));
            assert_eq!(signaled(9).as_deref(), Some("signal: killed"));
            assert_eq!(signaled(15).as_deref(), Some("signal: terminated"));
            assert_eq!(signaled(13).as_deref(), Some("signal: broken pipe"));
            assert_eq!(signaled(7).as_deref(), Some("signal: bus error"));
            assert_eq!(signaled(31).as_deref(), Some("signal: bad system call"));
            assert_eq!(
                signaled(11 | 0x80).as_deref(),
                Some("signal: segmentation fault (core dumped)")
            );
            assert_eq!(signaled(64).as_deref(), Some("signal: signal 64"));
        }
        let failed = std::io::Error::other("wait: no child processes");
        assert_eq!(
            exit_text(Err(failed)).as_deref(),
            Some("wait: no child processes")
        );
    }

    /// A real child: the status the operating system reports for it.
    #[test]
    fn a_real_childs_exit_text() {
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        let flag = if cfg!(windows) { "/C" } else { "-c" };
        let run = |script: &str| Command::new(shell).args([flag, script]).status();
        assert_eq!(exit_text(run("exit 0")), None);
        assert_eq!(exit_text(run("exit 3")).as_deref(), Some("exit status 3"));
    }

    #[test]
    fn tail_keeps_the_last_bytes() {
        let t = Tail::new(4);
        t.write(b"ab");
        t.write(b"cde");
        assert_eq!(t.bytes(), b"bcde");
        t.write(b"0123456789");
        assert_eq!(t.bytes(), b"6789");
        t.write(b"");
        assert_eq!(t.bytes(), b"6789");
    }

    #[test]
    fn missing_tool_text_like_go() {
        let f = tool_missing(format!("ffmpeg not available: {}", not_found("ffmpeg")));
        assert_eq!(f.reason, Reason::ToolMissing);
        assert!(
            f.message
                .starts_with("audio tool unavailable: ffmpeg not available: exec: \"ffmpeg\": executable file not found in ")
        );
        assert_eq!(go_duration(STALL_TIMEOUT), "45s");
    }
}
