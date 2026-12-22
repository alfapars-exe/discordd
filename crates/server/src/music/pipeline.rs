//! services/music_bot_pipeline.go, the per-track half: playTrack after its
//! URL guard. yt-dlp writes the source audio to a pipe, ffmpeg reads it at
//! its native rate and writes 48 kHz stereo audio to the server, and the
//! server hands that to the published track one 20 ms frame at a time under
//! the bot's sample clock (`PlaybackCtl::write_sample`).
//!
//! What differs from Go is the format between ffmpeg and the track. Go asks
//! ffmpeg for Ogg/Opus (libopus, 128 kbit/s, 20 ms frames) and sends each
//! page as one RTP packet. The LiveKit Rust SDK cannot publish encoded
//! audio: its track takes PCM and libwebrtc encodes Opus itself. So ffmpeg
//! is asked for raw s16le PCM here and the audio is encoded once, by
//! libwebrtc, instead of being decoded and encoded a second time.
//!
//! Everything around the format is Go's: the process tree and its pipes,
//! the start order, the stderr tails, the kill on Skip/Seek/Stop, the 45 s
//! stall watchdog, the 3 s reap grace, the exit statuses in the failure
//! text, the classification and the log records (which keep Go's names).

use super::Track;
use super::metadata::{self, Failure, Reason};
use super::service::{CancelToken, PlaybackCtl};
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The published track's format.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
/// frameDuration: one sample of the clock.
pub const FRAME: Duration = Duration::from_millis(20);
/// One frame: 960 samples per channel, interleaved.
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE as usize / 50) * CHANNELS as usize;
const FRAME_BYTES: usize = FRAME_SAMPLES * 2;

/// trackStallTimeout / trackStallPollInterval.
const STALL_TIMEOUT: Duration = Duration::from_secs(45);
const STALL_POLL: Duration = Duration::from_secs(5);
/// playTrackReapGrace.
const REAP_GRACE: Duration = Duration::from_secs(3);
/// subprocessWaitDelay.
const WAIT_DELAY: Duration = Duration::from_secs(5);
/// ffmpegStderrTailBytes.
const FFMPEG_TAIL: usize = 2 << 10;
/// maxPlaybackErrorLineLen.
const MAX_ERROR_LINE: usize = 300;

const LOG: &str = "service.musicbot";

/// Where the frames go: the published track.
pub trait Sink: Send + Sync {
    /// playTrack's `ready`: the track is bound, the room is connected and
    /// the publishing transport is connected.
    fn ready(&self) -> bool;
    /// One 20 ms frame of interleaved 48 kHz stereo PCM. Called under the
    /// bot's state lock, as Go's WriteSample is.
    fn write(&self, pcm: &[i16]) -> Result<(), String>;
}

/// playTrackFFmpegArgs with PCM in place of Ogg/Opus: the same input side
/// (`-re` paces the read at the native rate, which also holds yt-dlp back),
/// the same channel count and rate, then raw s16le instead of libopus.
pub fn ffmpeg_args() -> Vec<&'static str> {
    vec![
        "-hide_banner",
        "-loglevel",
        "warning",
        "-nostdin",
        "-re",
        "-i",
        "pipe:0",
        "-vn",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-c:a",
        "pcm_s16le",
        "-f",
        "s16le",
        "pipe:1",
    ]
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
    fn text(&self) -> String {
        let b = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&b).into_owned()
    }
}

/// Copies a child's stderr into its tail; the returned flag is set at EOF.
fn tail_thread(mut src: impl Read + Send + 'static, tail: Tail) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match src.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => tail.write(&buf[..n]),
            }
        }
        flag.store(true, Ordering::SeqCst);
    });
    done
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

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// (*exec.ExitError).Error for a finished child; None for a clean exit.
fn exit_text(status: std::io::Result<ExitStatus>) -> Option<String> {
    match status {
        Ok(s) if s.success() => None,
        Ok(s) => Some(exit_status_text(s)),
        Err(e) => Some(e.to_string()),
    }
}

/// os.ProcessState.String for a child that did not exit cleanly.
pub(super) fn exit_status_text(status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            let core = if status.core_dumped() {
                " (core dumped)"
            } else {
                ""
            };
            return format!("signal: {}{core}", signal_name(sig));
        }
    }
    match status.code() {
        // "windows uses large hex numbers": an NTSTATUS such as 0xc0000005.
        Some(code) if cfg!(windows) && (code as u32) >= 1 << 16 => {
            format!("exit status {:#x}", code as u32)
        }
        Some(code) => format!("exit status {code}"),
        // ExitStatus() of a status that is neither an exit nor a signal.
        None => "exit status -1".to_string(),
    }
}

/// syscall.Signal.String on Linux (zerrors_linux_amd64.go), where the
/// server runs; the numbers of the other Unixes differ above 15.
#[cfg_attr(not(unix), allow(dead_code))]
fn signal_name(sig: i32) -> String {
    const NAMES: [&str; 32] = [
        "",
        "hangup",
        "interrupt",
        "quit",
        "illegal instruction",
        "trace/breakpoint trap",
        "aborted",
        "bus error",
        "floating point exception",
        "killed",
        "user defined signal 1",
        "segmentation fault",
        "user defined signal 2",
        "broken pipe",
        "alarm clock",
        "terminated",
        "stack fault",
        "child exited",
        "continued",
        "stopped (signal)",
        "stopped",
        "stopped (tty input)",
        "stopped (tty output)",
        "urgent I/O condition",
        "CPU time limit exceeded",
        "file size limit exceeded",
        "virtual timer expired",
        "profiling timer expired",
        "window changed",
        "I/O possible",
        "power failure",
        "bad system call",
    ];
    match usize::try_from(sig).ok().and_then(|n| NAMES.get(n)) {
        Some(name) if !name.is_empty() => (*name).to_string(),
        _ => format!("signal {sig}"),
    }
}

/// yt.Wait(); ff.Wait() with the reaper's grace: with none the pair is
/// killed first; otherwise it gets `grace` to exit by itself. A stderr
/// pipe that stays open after its process exited is given WaitDelay.
fn reap(
    procs: &Procs,
    grace: Duration,
    tails_done: [Arc<AtomicBool>; 2],
) -> (Option<String>, Option<String>) {
    if grace.is_zero() {
        procs.kill();
    }
    let started = Instant::now();
    let mut killed = grace.is_zero();
    let (mut yt, mut ff) = (None, None);
    loop {
        if yt.is_none() {
            yt = Procs::try_wait(&procs.yt);
        }
        if ff.is_none() {
            ff = Procs::try_wait(&procs.ff);
        }
        if yt.is_some() && ff.is_some() {
            break;
        }
        if !killed && started.elapsed() >= grace {
            procs.kill();
            killed = true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    procs.reaped.store(true, Ordering::SeqCst);
    let exited = Instant::now();
    let mut texts = [yt, ff].map(|s| exit_text(s.expect("both exited")));
    for (text, done) in texts.iter_mut().zip(tails_done) {
        while !done.load(Ordering::SeqCst) && exited.elapsed() < WAIT_DELAY {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !done.load(Ordering::SeqCst) && text.is_none() {
            *text = Some("exec: WaitDelay expired before I/O complete".to_string());
        }
    }
    let [yt, ff] = texts;
    (yt, ff)
}

/// What the ffmpeg reader thread hands over: a frame, or the read error.
type FrameResult = Result<Vec<i16>, String>;

/// Reads ffmpeg's stdout into 20 ms frames. A stream that ends inside a
/// frame gets that frame padded with silence. The channel holds one frame,
/// so a blocked pump stalls ffmpeg, which stalls yt-dlp, as in Go.
fn frame_thread(mut src: impl Read + Send + 'static, tx: tokio::sync::mpsc::Sender<FrameResult>) {
    std::thread::spawn(move || {
        loop {
            let mut bytes = [0u8; FRAME_BYTES];
            let mut filled = 0;
            let mut failed = None;
            while filled < FRAME_BYTES {
                match src.read(&mut bytes[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        failed = Some(e.to_string());
                        break;
                    }
                }
            }
            if filled > 0 {
                let frame: Vec<i16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b))
                    .collect();
                if tx.blocking_send(Ok(frame)).is_err() {
                    return;
                }
            }
            if let Some(e) = failed {
                let _ = tx.blocking_send(Err(e));
                return;
            }
            if filled < FRAME_BYTES {
                return;
            }
        }
    });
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

/// pumpOggToTrack over PCM frames: each frame is one sample of the clock.
/// Ok is a clean end of stream; Err is the pump error text.
async fn pump(
    rx: &mut tokio::sync::mpsc::Receiver<FrameResult>,
    sink: &dyn Sink,
    ctl: &mut PlaybackCtl,
    stall: &Stall,
    cancel: &CancelToken,
) -> Result<(), String> {
    let mut written: u64 = 0;
    loop {
        // After a cancel the pair is killed and the stream ends; the bound
        // only covers a pipe that something else still holds open.
        let next = tokio::select! {
            f = rx.recv() => f,
            _ = async { cancel.cancelled().await; tokio::time::sleep(WAIT_DELAY).await } => {
                return Err("context canceled".to_string());
            }
        };
        let frame = match next {
            None => {
                if written == 0 {
                    // Go: the Ogg reader finds no header in an empty stream.
                    crate::logx::Rec::error(LOG, "pumpOggToTrack: oggreader init failed")
                        .err("err", "EOF")
                        .log();
                    return Err("oggreader init: EOF".to_string());
                }
                eprintln!("INFO {LOG} pumpOggToTrack: clean EOF samples_written={written}");
                return Ok(());
            }
            Some(Err(e)) => {
                crate::logx::Rec::error(LOG, "pumpOggToTrack: ogg parse error")
                    .raw("samples_written", written)
                    .err("err", &e)
                    .log();
                return Err(format!("ogg parse: {e}"));
            }
            Some(Ok(frame)) => frame,
        };
        stall.progress();
        match ctl
            .write_sample(FRAME, || sink.ready(), || sink.write(&frame))
            .await
        {
            Ok(()) => {}
            Err(None) => return Err("context canceled".to_string()),
            Err(Some(e)) => {
                crate::logx::Rec::error(LOG, "pumpOggToTrack: WriteSample failed")
                    .raw("samples_written", written)
                    .err("err", &e)
                    .log();
                return Err(format!("write sample: {e}"));
            }
        }
        written += 1;
        if written == 1 {
            eprintln!("INFO {LOG} pumpOggToTrack: first sample written successfully");
        }
    }
}

/// playTrack from the tool lookup on. Ok is a finished, skipped or stopped
/// track; Err is the classified failure (a Seek's kill lands here too, and
/// the play loop discards it before the replay, as in Go).
pub async fn play(
    sink: &dyn Sink,
    track: &Track,
    offset_seconds: u64,
    mut ctl: PlaybackCtl,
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
            not_found("yt-dlp")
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
        .args(ffmpeg_args())
        .stdin(Stdio::from(pipe_r))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ff = match ff_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if ended_on_purpose() {
                eprintln!(
                    "INFO {LOG} playTrack: ffmpeg start interrupted by skip/stop channel_id={channel_id} err={e}"
                );
                return Ok(());
            }
            crate::logx::Rec::error(
                LOG,
                "playTrack: ffmpeg start failed (binary missing in PATH?)",
            )
            .err("err", &e.to_string())
            .log();
            return Err(tool_missing(format!("ffmpeg start: {e}")));
        }
    };
    // ffmpeg holds its own copy of the pipe's read end now. Dropping the
    // command drops ours, or yt-dlp would never see the pipe break when
    // ffmpeg dies.
    drop(ff_cmd);
    let mut yt_cmd = Command::new(&yt_bin);
    yt_cmd
        .args(metadata::play_args(&track.url, offset_seconds))
        .stdin(Stdio::null())
        .stdout(Stdio::from(pipe_w))
        .stderr(Stdio::piped());
    let mut yt = match yt_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = ff.kill();
            let _ = ff.wait();
            if ended_on_purpose() {
                eprintln!(
                    "INFO {LOG} playTrack: yt-dlp start interrupted by skip/stop channel_id={channel_id} err={e}"
                );
                return Ok(());
            }
            crate::logx::Rec::error(
                LOG,
                "playTrack: yt-dlp start failed (binary missing in PATH?)",
            )
            .err("err", &e.to_string())
            .log();
            return Err(tool_missing(format!("yt-dlp start: {e}")));
        }
    };
    // The same for the write end: ffmpeg must see the end of its input
    // when yt-dlp exits.
    drop(yt_cmd);
    eprintln!(
        "INFO {LOG} playTrack: pipeline started ytdlp_pid={} ffmpeg_pid={}",
        yt.id(),
        ff.id()
    );

    let ff_out = ff.stdout.take().expect("piped stdout");
    let tails_done = [
        tail_thread(yt.stderr.take().expect("piped stderr"), yt_tail.clone()),
        tail_thread(ff.stderr.take().expect("piped stderr"), ff_tail.clone()),
    ];
    let procs = Arc::new(Procs {
        yt: Mutex::new(yt),
        ff: Mutex::new(ff),
        reaped: AtomicBool::new(false),
    });
    let _kill_on_drop = KillOnDrop(procs.clone());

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

    // Stall watchdog: progress is one frame read from ffmpeg; a paused bot
    // counts as progress.
    let stall = Arc::new(Stall {
        last: Mutex::new(Instant::now()),
        fired: AtomicBool::new(false),
    });
    let watchdog = {
        let (stall, cancel, probe) = (stall.clone(), cancel.clone(), probe.clone());
        let channel_id = channel_id.clone();
        AbortOnDrop(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(STALL_POLL) => {}
                }
                if probe.paused() {
                    stall.progress();
                    continue;
                }
                if stall.since() < STALL_TIMEOUT {
                    continue;
                }
                stall.fired.store(true, Ordering::SeqCst);
                crate::logx::Rec::warn(LOG, "stall watchdog: no audio progress, killing pipeline")
                    .str("timeout", &go_duration(STALL_TIMEOUT))
                    .str("channel_id", &channel_id)
                    .log();
                cancel.cancel();
                return;
            }
        }))
    };

    let (tx, mut rx) = tokio::sync::mpsc::channel::<FrameResult>(1);
    frame_thread(ff_out, tx);
    let pump_err = pump(&mut rx, sink, &mut ctl, &stall, &cancel).await.err();
    drop(rx);

    // Skip/Stop: the exit status is irrelevant, so the next track is not
    // held for the grace period.
    let grace = if probe.kill_requested() {
        Duration::ZERO
    } else {
        REAP_GRACE
    };
    let reaper = {
        let procs = procs.clone();
        tokio::task::spawn_blocking(move || reap(&procs, grace, tails_done))
    };
    let (yt_err, ff_err) = match reaper.await {
        Ok(r) => r,
        Err(e) => (Some(e.to_string()), None),
    };
    drop(killer);
    drop(watchdog);

    if probe.skipped_or_stopped() {
        // Killed on purpose: not a playback failure.
        return Ok(());
    }

    let yt_stderr = yt_tail.text();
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
        let reason = metadata::classify(&cause, false, false, false, &yt_stderr);
        let line = metadata::last_error_line(&yt_stderr);
        if !line.is_empty() {
            cause = format!(
                "yt-dlp: {}: {cause}",
                crate::social::go_quote(&metadata::truncate_runes(line, MAX_ERROR_LINE))
            );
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
        .str("yt_stderr_tail", &crate::social::go_quote(&yt_stderr))
        .str("ff_stderr_tail", &crate::social::go_quote(&ff_tail.text()))
        .err("yt_exit", yt_err.as_deref().unwrap_or(""))
        .err("ff_exit", ff_err.as_deref().unwrap_or(""))
        .log();
    Err(failure)
}

/// time.Duration.String for whole seconds below a minute.
fn go_duration(d: Duration) -> String {
    format!("{}s", d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Go prints for a child's end (os.ProcessState.String): the
    /// code in decimal, a Windows NTSTATUS in hexadecimal, a signal by its
    /// Linux name.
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
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            let signaled = |raw: i32| exit_text(Ok(ExitStatus::from_raw(raw)));
            assert_eq!(signaled(9).as_deref(), Some("signal: killed"));
            assert_eq!(signaled(15).as_deref(), Some("signal: terminated"));
            assert_eq!(signaled(13).as_deref(), Some("signal: broken pipe"));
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

    #[test]
    fn signal_names_are_linuxs() {
        assert_eq!(signal_name(1), "hangup");
        assert_eq!(signal_name(7), "bus error");
        assert_eq!(signal_name(9), "killed");
        assert_eq!(signal_name(31), "bad system call");
        assert_eq!(signal_name(0), "signal 0");
        assert_eq!(signal_name(32), "signal 32");
        assert_eq!(signal_name(-1), "signal -1");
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
        assert_eq!(t.text(), "bcde");
        t.write(b"0123456789");
        assert_eq!(t.text(), "6789");
        t.write(b"");
        assert_eq!(t.text(), "6789");
    }

    #[test]
    fn frames_are_20ms_of_48k_stereo() {
        assert_eq!(FRAME_SAMPLES, 1920);
        assert_eq!(FRAME_BYTES, 3840);
        let args = ffmpeg_args();
        // Go's input side, then PCM.
        assert_eq!(
            &args[..12],
            [
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-re",
                "-i",
                "pipe:0",
                "-vn",
                "-ac",
                "2",
                "-ar",
                "48000"
            ]
        );
        assert_eq!(&args[12..], ["-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"]);
    }

    #[tokio::test]
    async fn frame_reader_pads_the_last_frame() {
        let mut bytes = vec![0u8; FRAME_BYTES + 6];
        bytes[0] = 1;
        bytes[FRAME_BYTES] = 2;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        frame_thread(std::io::Cursor::new(bytes), tx);
        let first = rx.recv().await.unwrap().unwrap();
        assert_eq!((first.len(), first[0]), (FRAME_SAMPLES, 1));
        let last = rx.recv().await.unwrap().unwrap();
        assert_eq!((last.len(), last[0], last[3]), (FRAME_SAMPLES, 2, 0));
        assert!(rx.recv().await.is_none());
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
