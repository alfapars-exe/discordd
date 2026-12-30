//! The music pump without a peer connection (plan-v2 §9 "the pump's use",
//! §10.1 to §10.5):
//!
//! - [`pump_ogg_to_track`]: Go's `pumpOggToTrack`
//!   (`server/services/music_bot_pipeline.go:886-948`), one Ogg page to one
//!   20 ms sample, with its skips, its log records and its error texts;
//! - [`SampleController`]: Go's `musicSampleController.WriteSample`
//!   (`server/services/music_bot_clock.go`), the 20 ms delivery clock with
//!   the catch-up rule, pause, kill and the readiness gate, on an injected
//!   [`Clock`] so tests run without sleeping; [`ThreadClock`] is the real
//!   one, `std::thread::sleep` on the dedicated pump thread;
//! - [`TrackWriter`] and [`TrackOutput`]: the synchronous half of server-sdk-go's
//!   `LocalTrack.WriteSample` (frame encryption, pion's packetizer, the
//!   1200-byte limit of `LimitSizeInterceptor`), which runs under the bot
//!   lock, and the hand-off of the finished packet ([`PacketSink`]), which
//!   runs after the lock is released;
//! - [`ReadyGate`]: the three conditions of Go's `ready` closure;
//! - [`exit_text`]: `(*exec.ExitError).Error` for ffmpeg and yt-dlp.

use super::ogg::OggReader;
use std::io::Read;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// musicBotLogger's component.
pub const LOG: &str = "service.musicbot";
/// frameDuration: one Ogg page, one sample, one RTP packet.
pub const FRAME: Duration = Duration::from_millis(20);
/// The longest single wait of the clock.
const MAX_WAIT: Duration = Duration::from_millis(20);
/// The longest single sleep of [`ThreadClock::wait`]: a cancel is seen
/// within this, where Go's `waitFor` sees it at once.
pub const WAIT_SLICE: Duration = Duration::from_millis(2);
/// The Opus RTP clock.
pub const OPUS_CLOCK_RATE: u32 = 48_000;
/// MaxPayloadSize of server-sdk-go's limit-size interceptor.
pub const MAX_PAYLOAD_SIZE: usize = 1200;
/// ErrPayloadSizeTooLarge.
pub const PAYLOAD_TOO_LARGE: &str = "packetization payload size should not greater than 1200 bytes";

/// playTrackFFmpegArgs (the argv after the program name): ffmpeg writes
/// Ogg/Opus, one 20 ms packet per page.
pub const FFMPEG_ARGS: [&str; 25] = [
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
    "libopus",
    "-b:a",
    "128k",
    "-application",
    "audio",
    "-frame_duration",
    "20",
    "-page_duration",
    "20000",
    "-f",
    "ogg",
    "pipe:1",
];

// ---------------------------------------------------------------- errors

/// `ctx.Err()`: why a context ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxErr {
    /// context.Canceled.
    Canceled,
    /// context.DeadlineExceeded.
    DeadlineExceeded,
}

impl std::fmt::Display for CtxErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CtxErr::Canceled => "context canceled",
            CtxErr::DeadlineExceeded => "context deadline exceeded",
        })
    }
}

/// The track's context.
pub trait Ctx {
    /// ctx.Err(): None while the context is live.
    fn err(&self) -> Option<CtxErr>;
}

/// What a sample write returns when it fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The context ended, or Skip/Seek/Stop asked the pipeline to end
    /// (`context.Canceled`).
    Ctx(CtxErr),
    /// Any other failure, by its text.
    Failed(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Ctx(e) => e.fmt(f),
            WriteError::Failed(text) => f.write_str(text),
        }
    }
}

/// sampleWriter: what the Ogg loop writes each page to.
pub trait SampleWriter {
    fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), WriteError>;
}

// ---------------------------------------------------------------- the Ogg loop

/// One of pumpOggToTrack's log records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PumpLog {
    /// Error "pumpOggToTrack: oggreader init failed" err.
    InitFailed { err: String },
    /// Info "pumpOggToTrack: clean EOF" samples_written.
    CleanEof { samples_written: u64 },
    /// Error "pumpOggToTrack: ogg parse error" samples_written err.
    ParseError { samples_written: u64, err: String },
    /// Error "pumpOggToTrack: WriteSample failed" samples_written err.
    WriteFailed { samples_written: u64, err: String },
    /// Info "pumpOggToTrack: first sample written successfully".
    FirstSample,
}

impl PumpLog {
    /// Logs the record as musicBotLogger does: errors go through the app
    /// log pipeline, info lines to stderr only (Go's pipeline handler
    /// forwards warn and error records only).
    pub fn emit(&self) {
        match self {
            PumpLog::InitFailed { err } => {
                crate::logx::Rec::error(LOG, "pumpOggToTrack: oggreader init failed")
                    .err("err", err)
                    .log();
            }
            PumpLog::ParseError {
                samples_written,
                err,
            } => {
                crate::logx::Rec::error(LOG, "pumpOggToTrack: ogg parse error")
                    .raw("samples_written", samples_written)
                    .err("err", err)
                    .log();
            }
            PumpLog::WriteFailed {
                samples_written,
                err,
            } => {
                crate::logx::Rec::error(LOG, "pumpOggToTrack: WriteSample failed")
                    .raw("samples_written", samples_written)
                    .err("err", err)
                    .log();
            }
            PumpLog::CleanEof { samples_written } => {
                crate::logx::Rec::info(LOG, "pumpOggToTrack: clean EOF")
                    .raw("samples_written", samples_written)
                    .log();
            }
            PumpLog::FirstSample => {
                crate::logx::Rec::info(LOG, "pumpOggToTrack: first sample written successfully")
                    .log();
            }
        }
    }
}

/// pumpOggToTrack's error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PumpError {
    /// A write ended with context.Canceled, returned as is.
    Canceled,
    /// Everything else, by its text.
    Failed(String),
}

impl std::fmt::Display for PumpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PumpError::Canceled => CtxErr::Canceled.fmt(f),
            PumpError::Failed(text) => f.write_str(text),
        }
    }
}

/// pumpOggToTrack: reads Ogg/Opus pages and writes each audio page as one
/// 20 ms sample. Ok is a clean end of stream. `on_page` fires once per page
/// parsed after the OpusHead page, empty pages included (the stall
/// watchdog's progress).
pub fn pump_ogg_to_track<R: Read>(
    reader: R,
    track: &mut dyn SampleWriter,
    on_page: &mut dyn FnMut(),
    log: &mut dyn FnMut(PumpLog),
) -> Result<(), PumpError> {
    let mut ogg = match OggReader::new_with(reader) {
        Ok((ogg, _)) => ogg,
        Err(e) => {
            log(PumpLog::InitFailed { err: e.to_string() });
            return Err(PumpError::Failed(format!("oggreader init: {e}")));
        }
    };
    let mut samples_written: u64 = 0;
    loop {
        let page = match ogg.parse_next_page() {
            Ok((page, _)) => page,
            Err(e) if e.is_eof() => {
                if samples_written == 0 {
                    return Err(PumpError::Failed(
                        "audio stream ended without any Opus samples".into(),
                    ));
                }
                log(PumpLog::CleanEof { samples_written });
                return Ok(());
            }
            Err(e) => {
                log(PumpLog::ParseError {
                    samples_written,
                    err: e.to_string(),
                });
                return Err(PumpError::Failed(format!("ogg parse: {e}")));
            }
        };
        on_page();
        // OpusTags (and any later OpusHead) is not encoded audio.
        if page.is_empty() || page.starts_with(b"OpusTags") || page.starts_with(b"OpusHead") {
            continue;
        }
        match track.write_sample(&page, FRAME) {
            Ok(()) => {}
            Err(WriteError::Ctx(CtxErr::Canceled)) => return Err(PumpError::Canceled),
            Err(e) => {
                log(PumpLog::WriteFailed {
                    samples_written,
                    err: e.to_string(),
                });
                return Err(PumpError::Failed(format!("write sample: {e}")));
            }
        }
        samples_written += 1;
        if samples_written == 1 {
            log(PumpLog::FirstSample);
        }
    }
}

// ---------------------------------------------------------------- the clock

/// The controller's clock: Go's `now` and `wait` hooks.
pub trait Clock {
    /// Monotonic time since the clock's origin.
    fn now(&self) -> Duration;
    /// Waits `delay`, or less if the context ends; returns `ctx.Err()`.
    fn wait(&self, ctx: &dyn Ctx, delay: Duration) -> Result<(), CtxErr>;
}

/// The real clock of the pump thread: `std::thread::sleep` towards an
/// absolute deadline, in slices of at most [`WAIT_SLICE`], with the context
/// checked before each slice.
///
/// Go's `waitFor` returns as soon as `ctx.Done()` fires. A sliced sleep sees
/// a cancel within one slice and keeps the high-resolution timer of
/// `std::thread::sleep` that gates-a measured: only the last slice decides
/// when the wait ends, and it ends at the deadline as one sleep would.
/// `Condvar::wait_timeout` and `park_timeout` would see a cancel at once,
/// but on Windows they wait in whole milliseconds on the system tick.
pub struct ThreadClock {
    origin: Instant,
    wall: SystemTime,
}

impl ThreadClock {
    pub fn new() -> ThreadClock {
        ThreadClock {
            origin: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// The wall time of a reading of this clock (Go's `startedAt`).
    pub fn wall(&self, at: Duration) -> SystemTime {
        self.wall + at
    }
}

impl Default for ThreadClock {
    fn default() -> Self {
        ThreadClock::new()
    }
}

impl Clock for ThreadClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
    fn wait(&self, ctx: &dyn Ctx, delay: Duration) -> Result<(), CtxErr> {
        let deadline = Instant::now() + delay;
        loop {
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // The timer fired: Go returns nil and the loop's next
                // ctx.Err() check sees a cancel that raced it.
                return Ok(());
            }
            std::thread::sleep(left.min(WAIT_SLICE));
        }
    }
}

/// The bot's state as the clock sees it, under the bot lock.
pub trait LockedBot {
    /// killRequestedLocked: Skip, Seek, Stop or the service stopping.
    fn kill_requested(&self) -> bool;
    fn is_paused(&self) -> bool;
    /// `startedAt != nil`.
    fn started(&self) -> bool;
    /// `startedAt = &now`, with the clock reading that drove the write.
    fn mark_started(&mut self, now: Duration);
    /// `elapsed += d`.
    fn add_elapsed(&mut self, d: Duration);
}

/// The bot lock (`bot.mu`).
pub trait BotGate {
    /// Runs `f` with the bot lock held.
    fn lock(&self, f: &mut dyn FnMut(&mut dyn LockedBot));
}

/// The track write, split at the bot lock: `write_sample` runs under it,
/// `flush` after it is released.
pub trait TrackSink {
    fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), String>;
    fn flush(&mut self) {}
}

/// musicSampleController.
pub struct SampleController<C: Ctx, B: BotGate, K: Clock, S: TrackSink> {
    pub ctx: C,
    pub bot: B,
    pub clock: K,
    pub sink: S,
    /// None counts as always ready.
    pub ready: Option<Box<dyn Fn() -> bool + Send>>,
    /// Runs after the first successful write, outside the lock.
    pub on_start: Option<Box<dyn FnMut() + Send>>,
    next: Option<Duration>,
}

enum Step {
    Killed,
    Wrote(Result<(), String>, bool),
    Wait(Duration),
}

impl<C: Ctx, B: BotGate, K: Clock, S: TrackSink> SampleController<C, B, K, S> {
    pub fn new(ctx: C, bot: B, clock: K, sink: S) -> Self {
        SampleController {
            ctx,
            bot,
            clock,
            sink,
            ready: None,
            on_start: None,
            next: None,
        }
    }

    /// The next frame slot; None is Go's zero time.
    #[cfg(test)]
    pub fn next(&self) -> Option<Duration> {
        self.next
    }
}

impl<C: Ctx, B: BotGate, K: Clock, S: TrackSink> SampleWriter for SampleController<C, B, K, S> {
    /// WriteSample: waits for the next frame slot, holding the sample while
    /// paused or not ready, then writes it under the bot lock.
    fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), WriteError> {
        loop {
            if let Some(e) = self.ctx.err() {
                return Err(WriteError::Ctx(e));
            }
            let mut step = Step::Wait(MAX_WAIT);
            let (ready, clock, sink, next) =
                (&self.ready, &self.clock, &mut self.sink, &mut self.next);
            self.bot.lock(&mut |st| {
                if st.kill_requested() {
                    step = Step::Killed;
                    return;
                }
                let paused = st.is_paused();
                let is_ready = ready.as_ref().is_none_or(|r| r());
                let now = clock.now();
                if paused || !is_ready {
                    // Resume from the current time, never from a backlog.
                    *next = None;
                }
                // c.next.Sub(now); the zero time is always in the past.
                let delay =
                    next.map_or(i128::MIN, |n| n.as_nanos() as i128 - now.as_nanos() as i128);
                if !paused && is_ready && delay <= 0 {
                    // A whole missed frame starts a new schedule.
                    let deadline = match *next {
                        Some(n) if now.saturating_sub(n) < duration => n,
                        _ => now,
                    };
                    let result = sink.write_sample(data, duration);
                    let first = !st.started();
                    if result.is_ok() {
                        if first {
                            st.mark_started(now);
                        }
                        st.add_elapsed(duration);
                        *next = Some(deadline + duration);
                    }
                    step = Step::Wrote(result, first);
                } else if paused || !is_ready || delay > MAX_WAIT.as_nanos() as i128 {
                    step = Step::Wait(MAX_WAIT);
                } else {
                    step = Step::Wait(Duration::from_nanos(delay as u64));
                }
            });
            match step {
                Step::Killed => return Err(WriteError::Ctx(CtxErr::Canceled)),
                Step::Wrote(result, first) => {
                    self.sink.flush();
                    if result.is_ok()
                        && first
                        && let Some(on_start) = self.on_start.as_mut()
                    {
                        on_start();
                    }
                    return result.map_err(WriteError::Failed);
                }
                Step::Wait(delay) => self.clock.wait(&self.ctx, delay).map_err(WriteError::Ctx)?,
            }
        }
    }
}

// ---------------------------------------------------------------- readiness

/// Go's `ready` closure (`music_bot_pipeline.go:689-700`): the track is
/// bound, the room is connected and the publisher peer connection is
/// connected. Each flag is set by the callback that changes it.
#[derive(Default)]
pub struct ReadyGate {
    /// LocalTrack.IsBound.
    pub bound: AtomicBool,
    /// room.ConnectionState() == Connected.
    pub room_connected: AtomicBool,
    /// The publisher PC's state == Connected.
    pub publisher_connected: AtomicBool,
}

impl ReadyGate {
    pub fn ready(&self) -> bool {
        self.bound.load(Ordering::SeqCst)
            && self.room_connected.load(Ordering::SeqCst)
            && self.publisher_connected.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------- the write

/// One RTP packet, as webrtc-rs's `TrackLocalStaticRTP::write_rtp` takes it.
///
/// webrtc-rs forwards the packet untouched (`static_rtp.rs` `send_rtp`; the
/// driver only adds negotiated header extensions) and the sender checks
/// `header.ssrc` against its own, so the header must be complete here: Go's
/// pion packetizer sets version 2, no padding, no extension and no CSRC
/// (`rtp/packetizer.go`), and pion's `writeRTP` stamps the binding's SSRC
/// and payload type (`track_local_static.go:202-203`).
pub type RtpPacket = rtc::rtp::Packet;

/// The pion sequencer's random origin: `Intn(1<<15 - 1)` from a u16 drawn
/// uniformly. The two values that would bias `% 32767` are rejected.
fn random_seq_state(draw: u16) -> Option<u16> {
    (draw < 2 * 32767).then_some(draw % 32767)
}

/// pion's packetizer with the Opus payloader and a sequencer: one packet
/// per sample, the whole frame (the MTU is ignored for Opus).
#[derive(Debug, Clone)]
pub struct Packetizer {
    /// The sequencer's state: the last number handed out.
    seq: u16,
    timestamp: u32,
    /// The binding's SSRC and payload type.
    ssrc: u32,
    payload_type: u8,
}

impl Packetizer {
    /// `NewRandomSequencer` (state uniform in [0, 32767)) and a random
    /// timestamp, as `LocalTrack.Bind` makes them, for the binding's SSRC
    /// and payload type.
    pub fn random(ssrc: u32, payload_type: u8) -> Packetizer {
        let seq = loop {
            let mut b = [0u8; 2];
            getrandom::fill(&mut b).expect("random");
            if let Some(s) = random_seq_state(u16::from_le_bytes(b)) {
                break s;
            }
        };
        let mut t = [0u8; 4];
        getrandom::fill(&mut t).expect("random");
        Packetizer {
            seq,
            timestamp: u32::from_le_bytes(t),
            ssrc,
            payload_type,
        }
    }

    /// The first packet gets `first_seq` and `timestamp`
    /// (`NewFixedSequencer`, `WithTimestamp`, `WithSSRC`, `WithPayloadType`).
    #[cfg(test)]
    pub fn with_origin(first_seq: u16, timestamp: u32, ssrc: u32, payload_type: u8) -> Packetizer {
        Packetizer {
            seq: first_seq.wrapping_sub(1),
            timestamp,
            ssrc,
            payload_type,
        }
    }

    /// Packetize: an empty payload only advances the timestamp.
    pub fn packetize(&mut self, payload: &[u8], samples: u32) -> Option<RtpPacket> {
        if payload.is_empty() {
            self.timestamp = self.timestamp.wrapping_add(samples);
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        let packet = RtpPacket {
            header: rtc::rtp::Header {
                version: 2,
                padding: false,
                extension: false,
                marker: true,
                payload_type: self.payload_type,
                sequence_number: self.seq,
                timestamp: self.timestamp,
                ssrc: self.ssrc,
                ..Default::default()
            },
            payload: payload.to_vec().into(),
        };
        self.timestamp = self.timestamp.wrapping_add(samples);
        Some(packet)
    }
}

/// The track's frame encryptor (`e2eetypes.FrameEncryptor`).
pub trait FrameEncryptor {
    fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String>;
}

/// Where a finished packet goes after the bot lock is released: the
/// track's writer channel. A closed channel is the track going away and is
/// not an error (plan-v2 §10.4 step 6).
///
/// Two differences from Go follow from this, both accepted by the plan:
/// - Go writes the packet to the SRTP stream while it holds `bot.mu`
///   (`music_bot_clock.go:51-54`), so once Pause returns nothing more leaves.
///   Here the sample is committed under the lock (seq, ts, elapsed, next),
///   but handed off after it: a Pause landing in between lets that one
///   committed packet out after it returns, more only if the channel is
///   full (§20.4). Sending under a `std::sync::Mutex` could block every
///   task that takes it, the writer task included.
/// - Go returns SRTP, interceptor and closed-pipe errors of the write
///   synchronously (`localtrack.go:548-556`, `track_local_static.go:209-214`,
///   `srtp_writer_future.go:124-134`). webrtc-rs's driver only logs them
///   (`driver.rs` `SenderRtp`: "Failed to send RTP"), so `send` has nothing
///   to return (§20.1). Only frame encryption and the size limit fail a
///   write synchronously, in both.
pub trait PacketSink {
    fn send(&mut self, packet: RtpPacket);
}

/// LocalTrack.WriteSample for a sample with only a Duration, up to the
/// finished packet. One writer belongs to one track for the track's whole
/// life: its numbers and its encryptor go on across songs, seeks and pauses.
#[derive(Default)]
pub struct TrackWriter {
    /// None until the track is bound (Go's `packetizer == nil`).
    pub packetizer: Option<Packetizer>,
    pub encryptor: Option<Box<dyn FrameEncryptor + Send>>,
    /// LocalTrack.disconnected: packets are built and dropped. The SDK sets
    /// it only when the publication is taken back (publication.go:363-366),
    /// which the bot never asks for.
    pub disconnected: bool,
}

impl TrackWriter {
    /// WriteSample: the packet to send, None where Go sends nothing.
    pub fn write(&mut self, data: &[u8], duration: Duration) -> Result<Option<RtpPacket>, String> {
        let Some(packetizer) = self.packetizer.as_mut() else {
            return Ok(None);
        };
        // uint32(1 * Duration.Seconds() * clockRate): 960 for 20 ms.
        let samples = (duration.as_secs_f64() * f64::from(OPUS_CLOCK_RATE)) as u32;
        let encrypted;
        let data = match self.encryptor.as_mut() {
            Some(enc) => {
                encrypted = enc
                    .encrypt_frame(data)
                    .map_err(|e| format!("frame encryption: {e}"))?;
                &encrypted[..]
            }
            None => data,
        };
        let Some(packet) = packetizer.packetize(data, samples) else {
            return Ok(None);
        };
        if self.disconnected {
            return Ok(None);
        }
        // LimitSizeInterceptor, after the sequence number and timestamp
        // have advanced.
        if packet.payload.len() > MAX_PAYLOAD_SIZE {
            return Err(PAYLOAD_TOO_LARGE.to_string());
        }
        Ok(Some(packet))
    }
}

/// One song's end of a track: the shared writer, and the packet that waits
/// for the bot lock to be released. `pending` is not shared, so a pump that
/// is ending can never hand off another pump's packet.
pub struct TrackOutput<P: PacketSink> {
    writer: Arc<Mutex<TrackWriter>>,
    out: P,
    pending: Option<RtpPacket>,
}

impl<P: PacketSink> TrackOutput<P> {
    pub fn new(writer: Arc<Mutex<TrackWriter>>, out: P) -> TrackOutput<P> {
        TrackOutput {
            writer,
            out,
            pending: None,
        }
    }
}

impl<P: PacketSink> TrackSink for TrackOutput<P> {
    fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), String> {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.pending = writer.write(data, duration)?;
        Ok(())
    }

    fn flush(&mut self) {
        if let Some(packet) = self.pending.take() {
            self.out.send(packet);
        }
    }
}

/// What the pump's thread ends with: the result, and the reader.
pub type Pumped<R> = (Result<(), PumpError>, R);

/// Runs the pump on its own OS thread, `music-pump` (plan-v2 §10.1). The
/// reader comes back: ffmpeg's output stays open until ffmpeg is collected,
/// as in Go (exec's Wait closes it), also when the pump failed before its end.
pub fn spawn_pump<R, W>(
    mut reader: R,
    mut track: W,
    mut on_page: impl FnMut() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<Pumped<R>>>
where
    R: Read + Send + 'static,
    W: SampleWriter + Send + 'static,
{
    std::thread::Builder::new()
        .name("music-pump".into())
        .spawn(move || {
            let r = pump_ogg_to_track(&mut reader, &mut track, &mut on_page, &mut |r| r.emit());
            (r, reader)
        })
}

// ---------------------------------------------------------------- exit texts

/// `(*exec.ExitError).Error` for a finished child; None for a clean exit,
/// the wait error's text if waiting failed. The status text is
/// `ops::backup::exit_text`, the server's one port of
/// `os.ProcessState.String` (decimal codes, Windows NTSTATUS values from
/// 1 << 16 in hexadecimal, signals by the platform's names).
pub fn exit_text(status: std::io::Result<ExitStatus>) -> Option<String> {
    match status {
        Ok(s) if s.success() => None,
        Ok(s) => Some(crate::ops::backup::exit_text(s)),
        Err(e) => Some(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::ogg::vectors::{self, quote, unquote};
    use super::*;
    use rtc::shared::marshal::Marshal;
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};

    const PUMP_VECTORS: &str = include_str!("../../../tests/lk_pump_go_vectors.txt");

    /// The lines of one `section` of tests/lk_pump_go_vectors.txt.
    fn section(name: &str) -> Vec<&'static str> {
        let head = format!("section {name}");
        let mut lines = PUMP_VECTORS.lines().skip_while(|l| *l != head);
        assert!(lines.next().is_some(), "section {name}");
        lines.take_while(|l| !l.starts_with("section ")).collect()
    }

    /// The cases of a section: name and lines.
    fn split_cases(lines: &[&'static str]) -> Vec<(String, Vec<&'static str>)> {
        let mut out: Vec<(String, Vec<&'static str>)> = Vec::new();
        for l in lines {
            match l.strip_prefix("case ") {
                Some(name) => out.push((name.to_string(), Vec::new())),
                None => {
                    if let Some(last) = out.last_mut() {
                        last.1.push(l)
                    }
                }
            }
        }
        out
    }

    fn sha(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }

    // ------------------------------------------------------------ U2: the Ogg loop

    fn log_line(rec: &PumpLog) -> String {
        match rec {
            PumpLog::InitFailed { err } => format!(
                "log ERROR {} err={}",
                quote("pumpOggToTrack: oggreader init failed"),
                quote(err)
            ),
            PumpLog::CleanEof { samples_written } => format!(
                "log INFO {} samples_written={samples_written}",
                quote("pumpOggToTrack: clean EOF")
            ),
            PumpLog::ParseError {
                samples_written,
                err,
            } => format!(
                "log ERROR {} samples_written={samples_written} err={}",
                quote("pumpOggToTrack: ogg parse error"),
                quote(err)
            ),
            PumpLog::WriteFailed {
                samples_written,
                err,
            } => format!(
                "log ERROR {} samples_written={samples_written} err={}",
                quote("pumpOggToTrack: WriteSample failed"),
                quote(err)
            ),
            PumpLog::FirstSample => format!(
                "log INFO {}",
                quote("pumpOggToTrack: first sample written successfully")
            ),
        }
    }

    struct RecSink<'a> {
        lines: &'a RefCell<Vec<String>>,
        n: usize,
        fail: Option<(usize, String)>,
    }

    impl SampleWriter for RecSink<'_> {
        fn write_sample(&mut self, data: &[u8], duration: Duration) -> Result<(), WriteError> {
            self.n += 1;
            if let Some((at, what)) = &self.fail
                && *at == self.n
            {
                return Err(match what.as_str() {
                    "canceled" => WriteError::Ctx(CtxErr::Canceled),
                    "deadline" => WriteError::Ctx(CtxErr::DeadlineExceeded),
                    text => WriteError::Failed(text.to_string()),
                });
            }
            assert_eq!(duration, FRAME);
            self.lines
                .borrow_mut()
                .push(format!("write {} {}", data.len(), sha(data)));
            Ok(())
        }
    }

    /// U2, the loop half: pumpOggToTrack over every stream of
    /// tools/lk-ogg-vectors.go writes the same samples, logs the same
    /// records, reports the same progress and returns the same text.
    #[test]
    fn ogg_loop_matches_go_pump() {
        for case in vectors::cases() {
            let want: Vec<String> = case
                .lines
                .iter()
                .filter(|l| {
                    ["write ", "log ", "onpage ", "result "]
                        .iter()
                        .any(|p| l.starts_with(p))
                })
                .cloned()
                .collect();
            let lines = RefCell::new(Vec::new());
            let mut sink = RecSink {
                lines: &lines,
                n: 0,
                fail: case.sink.clone(),
            };
            let mut pages = 0;
            let result =
                pump_ogg_to_track(case.reader(), &mut sink, &mut || pages += 1, &mut |r| {
                    lines.borrow_mut().push(log_line(&r))
                });
            let mut got = lines.into_inner();
            got.push(format!("onpage {pages}"));
            got.push(match &result {
                Ok(()) => "result nil".to_string(),
                Err(e) => format!("result {}", quote(&e.to_string())),
            });
            assert_eq!(got, want, "case {}", case.name);
            if case.sink.as_ref().is_some_and(|s| s.1 == "canceled") {
                assert_eq!(result, Err(PumpError::Canceled));
            }
        }
    }

    /// The Ogg loop over a real child's stdout (`ChildStdout`), as step 8
    /// will read ffmpeg's, against Go's pump over `exec.Cmd.StdoutPipe`
    /// (tools/lk-ogg-vectors.go `pipe`): the child ends by itself or is
    /// killed while the read blocks, at a page boundary or inside a header
    /// or payload. Both read the end of a Windows pipe (ERROR_BROKEN_PIPE)
    /// as EOF: Go in `internal/poll/fd_windows.go` (kindPipe), Rust std in
    /// `sys/pal/windows/handle.rs`. So the texts are `unexpected EOF` and
    /// the clean ends, never an OS error text.
    #[cfg(windows)]
    #[test]
    fn ogg_loop_over_a_child_pipe_matches_go() {
        use std::process::{Command, Stdio};
        use std::sync::atomic::AtomicUsize;
        const TEXT: &str = include_str!("../../../tests/lk_ogg_pipe_go_vectors.txt");
        struct Counted<R>(R, Arc<AtomicUsize>);
        impl<R: Read> Read for Counted<R> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(buf)?;
                self.1.fetch_add(n, Ordering::SeqCst);
                Ok(n)
            }
        }
        let dir = std::env::temp_dir().join(format!("lk-ogg-pipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cases: Vec<(String, Vec<String>)> = Vec::new();
        for line in TEXT.lines() {
            match line.strip_prefix("case ") {
                Some(name) => cases.push((name.to_string(), Vec::new())),
                None => cases.last_mut().unwrap().1.push(line.to_string()),
            }
        }
        assert_eq!(cases.len(), 10);
        for (name, lines) in cases {
            let f: Vec<&str> = lines[0]
                .strip_prefix("source ffmpeg ")
                .unwrap()
                .split(' ')
                .collect();
            let cut: i64 = f[0].parse().unwrap();
            let child: Vec<&str> = lines[1]
                .strip_prefix("child ")
                .unwrap()
                .split(' ')
                .collect();
            let (kill, pages): (bool, usize) = (child[0] == "kill", child[1].parse().unwrap());
            let mut data = vectors::FFMPEG_SAMPLE.to_vec();
            if cut >= 0 {
                data.truncate(cut as usize);
            }
            let path = dir.join(format!("{name}.ogg"));
            std::fs::write(&path, &data).unwrap();
            let mut line = format!("type {}", path.display());
            if kill {
                line.push_str(" & set /p x=");
            }
            let mut proc = Command::new("cmd")
                .args(["/C", &line])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = proc.stdout.take().unwrap();
            let stdin = proc.stdin.take().unwrap();
            let seen = Arc::new(AtomicUsize::new(0));
            let watch = seen.clone();
            let stdout = Counted(stdout, Arc::default());
            let (read, all) = (stdout.1.clone(), data.len());
            let killer = std::thread::spawn(move || {
                if kill {
                    // Every byte has come, however slow `cmd` was.
                    while watch.load(Ordering::SeqCst) < pages || read.load(Ordering::SeqCst) < all
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    // The pump is in its next read by now.
                    std::thread::sleep(Duration::from_millis(300));
                    proc.kill().unwrap();
                }
                proc
            });
            let got_lines = RefCell::new(Vec::new());
            let mut sink = RecSink {
                lines: &got_lines,
                n: 0,
                fail: None,
            };
            let result = pump_ogg_to_track(
                stdout,
                &mut sink,
                &mut || {
                    seen.fetch_add(1, Ordering::SeqCst);
                },
                &mut |r| got_lines.borrow_mut().push(log_line(&r)),
            );
            let mut proc = killer.join().unwrap();
            drop(stdin);
            let _ = proc.wait();
            let mut got = got_lines.into_inner();
            got.push(format!("onpage {}", seen.load(Ordering::SeqCst)));
            got.push(match &result {
                Ok(()) => "result nil".to_string(),
                Err(e) => format!("result {}", quote(&e.to_string())),
            });
            assert_eq!(got, lines[2..].to_vec(), "case {name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------ U8: the clock

    #[derive(Default)]
    struct H {
        t: i64,
        events: VecDeque<(i64, String)>,
        paused: bool,
        kill: bool,
        stopping: bool,
        ctx_err: Option<CtxErr>,
        ready: bool,
        writes: usize,
        cost: i64,
        fail: HashMap<usize, String>,
        started: Option<i64>,
        elapsed: i64,
        lines: Vec<String>,
    }

    impl H {
        fn apply(&mut self, upto: i64) {
            while let Some((at, kind)) = self.events.front().cloned() {
                if at > upto {
                    break;
                }
                match kind.as_str() {
                    "pause" => self.paused = true,
                    "resume" => self.paused = false,
                    "notready" => self.ready = false,
                    "ready" => self.ready = true,
                    "kill" => self.kill = true,
                    "stopping" => self.stopping = true,
                    "cancel" => self.ctx_err = Some(CtxErr::Canceled),
                    "deadline" => self.ctx_err = Some(CtxErr::DeadlineExceeded),
                    other => panic!("event {other}"),
                }
                self.events.pop_front();
            }
        }
    }

    type Shared = Arc<Mutex<H>>;

    fn h(s: &Shared) -> std::sync::MutexGuard<'_, H> {
        s.lock().unwrap()
    }

    struct HCtx(Shared);
    impl Ctx for HCtx {
        fn err(&self) -> Option<CtxErr> {
            h(&self.0).ctx_err
        }
    }

    struct HBot(Shared);
    struct HView(Shared);
    impl BotGate for HBot {
        fn lock(&self, f: &mut dyn FnMut(&mut dyn LockedBot)) {
            f(&mut HView(self.0.clone()))
        }
    }
    impl LockedBot for HView {
        fn kill_requested(&self) -> bool {
            let h = h(&self.0);
            h.kill || h.stopping
        }
        fn is_paused(&self) -> bool {
            h(&self.0).paused
        }
        fn started(&self) -> bool {
            h(&self.0).started.is_some()
        }
        fn mark_started(&mut self, now: Duration) {
            h(&self.0).started = Some(now.as_nanos() as i64);
        }
        fn add_elapsed(&mut self, d: Duration) {
            h(&self.0).elapsed += d.as_nanos() as i64;
        }
    }

    struct HClock(Shared);
    impl Clock for HClock {
        fn now(&self) -> Duration {
            Duration::from_nanos(h(&self.0).t as u64)
        }
        fn wait(&self, ctx: &dyn Ctx, delay: Duration) -> Result<(), CtxErr> {
            {
                let mut h = h(&self.0);
                let line = format!("wait {} {}", h.t, delay.as_nanos());
                h.lines.push(line);
                h.t += delay.as_nanos() as i64;
                let t = h.t;
                h.apply(t);
            }
            ctx.err().map_or(Ok(()), Err)
        }
    }

    struct HSink(Shared);
    impl TrackSink for HSink {
        fn write_sample(&mut self, _: &[u8], _: Duration) -> Result<(), String> {
            let mut h = h(&self.0);
            h.writes += 1;
            let line = format!("write {}", h.t);
            h.lines.push(line);
            if let Some(text) = h.fail.get(&h.writes) {
                return Err(text.clone());
            }
            h.t += h.cost;
            let t = h.t;
            h.apply(t);
            Ok(())
        }
    }

    /// U8: musicSampleController's decisions. Every scenario Go ran
    /// (tools/lk-pump-vectors.go, the copied controller on a fake clock)
    /// gives the same ready checks, waits, writes, start callbacks, results,
    /// next slots, elapsed and startedAt.
    #[test]
    fn clock_matches_go_controller() {
        let cases = split_cases(&section("clock"));
        assert!(cases.len() >= 25);
        for (name, lines) in cases {
            let mut arrivals: Vec<i64> = Vec::new();
            let mut st = H {
                ready: true,
                ..H::default()
            };
            let mut no_ready = false;
            let mut want = Vec::new();
            for l in &lines {
                let (tag, rest) = l.split_once(' ').unwrap();
                match tag {
                    "arrivals" => arrivals = rest.split(' ').map(|a| a.parse().unwrap()).collect(),
                    "event" => {
                        let (at, kind) = rest.split_once(' ').unwrap();
                        st.events.push_back((at.parse().unwrap(), kind.to_string()));
                    }
                    "cost" => st.cost = rest.parse().unwrap(),
                    "fail" => {
                        let (k, text) = rest.split_once(' ').unwrap();
                        st.fail.insert(k.parse().unwrap(), unquote(text));
                    }
                    "flag" if rest == "started" => st.started = Some(-3_600_000_000_000),
                    "flag" if rest == "noready" => no_ready = true,
                    _ => want.push(l.to_string()),
                }
            }
            st.events.make_contiguous().sort_by_key(|e| e.0);
            st.apply(0);
            let shared: Shared = Arc::new(Mutex::new(st));
            let mut c = SampleController::new(
                HCtx(shared.clone()),
                HBot(shared.clone()),
                HClock(shared.clone()),
                HSink(shared.clone()),
            );
            if !no_ready {
                let s = shared.clone();
                c.ready = Some(Box::new(move || {
                    let mut h = h(&s);
                    let line = format!("ready {} {}", h.t, h.ready);
                    h.lines.push(line);
                    h.ready
                }));
            }
            let s = shared.clone();
            c.on_start = Some(Box::new(move || {
                let mut h = h(&s);
                let line = format!("onstart {}", h.t);
                h.lines.push(line);
            }));
            for (k, a) in arrivals.iter().enumerate() {
                {
                    let mut h = h(&shared);
                    if h.t < *a {
                        h.t = *a;
                    }
                    let t = h.t;
                    h.apply(t);
                    h.lines.push(format!("call {} {t}", k + 1));
                }
                let result = c.write_sample(&[1], FRAME);
                let res = match result {
                    Ok(()) => "ok".to_string(),
                    Err(e) => quote(&e.to_string()),
                };
                let next = c
                    .next()
                    .map_or("zero".to_string(), |n| n.as_nanos().to_string());
                let mut h = h(&shared);
                let started = h.started.map_or("nil".to_string(), |s| s.to_string());
                let line = format!(
                    "done {} {} {res} next={next} elapsed={} started={started}",
                    k + 1,
                    h.t,
                    h.elapsed
                );
                h.lines.push(line);
            }
            let got = std::mem::take(&mut h(&shared).lines);
            assert_eq!(got, want, "case {name}");
        }
    }

    // ------------------------------------------------------------ the RTP write

    struct FakeEnc(Arc<Mutex<String>>);
    /// An output over a writer of its own.
    fn output<P: PacketSink>(out: P, packetizer: Option<Packetizer>) -> TrackOutput<P> {
        let writer = TrackWriter {
            packetizer,
            ..TrackWriter::default()
        };
        TrackOutput::new(Arc::new(Mutex::new(writer)), out)
    }

    impl FrameEncryptor for FakeEnc {
        fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
            match self.0.lock().unwrap().as_str() {
                "pad30" => {
                    let mut out = payload.to_vec();
                    out.extend([0xee; 30]);
                    Ok(out)
                }
                "fail" => Err("no key for index 3".into()),
                _ => Ok(payload.to_vec()),
            }
        }
    }

    #[derive(Clone, Default)]
    struct Collect(Arc<Mutex<Vec<RtpPacket>>>);
    impl PacketSink for Collect {
        fn send(&mut self, packet: RtpPacket) {
            self.0.lock().unwrap().push(packet);
        }
    }

    /// U7 as far as it needs no peer connection: server-sdk-go's
    /// LocalTrack.WriteSample bound to a fake context with the real
    /// limit-size interceptor (tools/lk-pump-vectors.go) gives the same
    /// results and the same sequence-number, timestamp and marker steps:
    /// - the limit counts the encrypted payload, and a rejected packet has
    ///   used its sequence number and timestamp;
    /// - a failed encryption uses neither;
    /// - an empty sample only advances the timestamp;
    /// - an unbound track accepts everything and sends nothing.
    #[test]
    fn rtp_write_matches_go_local_track() {
        let lines = section("rtp");
        assert_eq!(lines[0], format!("limit {}", quote(PAYLOAD_TOO_LARGE)));
        for (name, lines) in split_cases(&lines[1..]) {
            let want: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
            let mut got = Vec::new();
            if name == "packetizer-wrap" {
                let mut p = Packetizer::with_origin(65534, 0xFFFF_F000, 7, 111);
                for l in &lines {
                    if let Some(rest) = l.strip_prefix("packetize ") {
                        let f: Vec<usize> = rest.split(' ').map(|x| x.parse().unwrap()).collect();
                        let out = p.packetize(&vec![0u8; f[1]], 960);
                        got.push(format!(
                            "packetize {} {} {}",
                            f[0],
                            f[1],
                            out.iter().count()
                        ));
                        if let Some(q) = out {
                            got.push(format!(
                                "seq {} ts {} marker {} len {}",
                                q.header.sequence_number,
                                q.header.timestamp,
                                q.header.marker,
                                q.payload.len()
                            ));
                            got.push(format!("wire {}", hex::encode(q.marshal().unwrap())));
                        }
                    }
                }
                assert_eq!(got, want, "case {name}");
                continue;
            }
            let mode = Arc::new(Mutex::new(String::new()));
            let collect = Collect::default();
            // Go's fake binding: SSRC 0x11223344, Opus PT 111.
            let bound = !lines.contains(&"flag unbound");
            let mut w = output(
                collect.clone(),
                bound.then(|| Packetizer::random(0x1122_3344, 111)),
            );
            w.writer.lock().unwrap().encryptor = Some(Box::new(FakeEnc(mode.clone())));
            let mut first: Option<(u16, u32)> = None;
            for l in &lines {
                let Some(rest) = l.strip_prefix("w ") else {
                    if *l == "flag unbound" {
                        got.push(l.to_string());
                    }
                    continue;
                };
                let f: Vec<&str> = rest.splitn(3, ' ').collect();
                let size: usize = f[0].parse().unwrap();
                *mode.lock().unwrap() = f[1].to_string();
                let data: Vec<u8> = (0..size).map(|i| (i * 13 + size) as u8).collect();
                let result = w.write_sample(&data, FRAME);
                w.flush();
                got.push(format!(
                    "w {size} {} {}",
                    f[1],
                    match result {
                        Ok(()) => "ok".to_string(),
                        Err(e) => quote(&e),
                    }
                ));
                let sent = std::mem::take(&mut *collect.0.lock().unwrap());
                for p in sent {
                    let h = &p.header;
                    if first.is_none() {
                        got.push(format!(
                            "firstseq-in-range {}",
                            (1..=32767).contains(&h.sequence_number)
                        ));
                    }
                    let (s0, t0) = *first.get_or_insert((h.sequence_number, h.timestamp));
                    let mut rebased = h.clone();
                    rebased.sequence_number = h.sequence_number.wrapping_sub(s0);
                    rebased.timestamp = h.timestamp.wrapping_sub(t0);
                    got.push(format!(
                        "pkt {} {} {} {} {} {} {} {} {} {} {}",
                        rebased.sequence_number,
                        rebased.timestamp,
                        h.marker,
                        h.version,
                        h.padding,
                        h.extension,
                        h.csrc.len(),
                        p.payload.len(),
                        h.ssrc,
                        h.payload_type,
                        hex::encode(rebased.marshal().unwrap())
                    ));
                }
            }
            assert_eq!(got, want, "case {name}");
        }
    }

    /// The random origins stay in pion's ranges.
    #[test]
    fn random_origins() {
        for _ in 0..2000 {
            let mut p = Packetizer::random(1, 111);
            let q = p.packetize(&[1], 960).unwrap();
            assert!((1..=32767).contains(&q.header.sequence_number));
        }
    }

    /// The sequencer origin is uniform: of the 65536 u16 draws, the two
    /// that `% 32767` would over-weight are drawn again, so every state in
    /// [0, 32767) has exactly two preimages, as Go's `Intn(32767)` is
    /// uniform. Rust-only: Go's draw is random, there is no vector.
    #[test]
    fn random_seq_state_is_uniform() {
        assert_eq!(random_seq_state(0), Some(0));
        assert_eq!(random_seq_state(32766), Some(32766));
        assert_eq!(random_seq_state(32767), Some(0));
        assert_eq!(random_seq_state(65533), Some(32766));
        assert_eq!(random_seq_state(65534), None);
        assert_eq!(random_seq_state(65535), None);
        let mut count = vec![0u8; 32767];
        for d in 0..=u16::MAX {
            if let Some(s) = random_seq_state(d) {
                count[s as usize] += 1;
            }
        }
        assert!(count.iter().all(|&c| c == 2));
    }

    /// A disconnected track builds the packet (the numbers advance) and
    /// drops it, without the size check (LocalTrack.disconnected).
    #[test]
    fn disconnected_track_drops_packets() {
        let collect = Collect::default();
        let mut w = output(
            collect.clone(),
            Some(Packetizer::with_origin(100, 5000, 1, 111)),
        );
        w.writer.lock().unwrap().disconnected = true;
        assert_eq!(w.write_sample(&[1; 1500], FRAME), Ok(()));
        w.flush();
        assert!(collect.0.lock().unwrap().is_empty());
        w.writer.lock().unwrap().disconnected = false;
        assert_eq!(w.write_sample(&[1; 10], FRAME), Ok(()));
        w.flush();
        let sent = collect.0.lock().unwrap().clone();
        assert_eq!(
            (sent[0].header.sequence_number, sent[0].header.timestamp),
            (101, 5960)
        );
    }

    // ------------------------------------------------------------ U13 and the argv

    /// U13: the child-exit texts of os/exec, through the one port
    /// (`ops::backup::exit_text`). Every code Go printed: on Windows as the
    /// real children Go ran, elsewhere as the wait status of that code where
    /// one exists (0..=255). Signals: syscall.Signal.String's Linux table, on
    /// Linux, where signals end children.
    #[test]
    fn exit_texts_match_go() {
        let lines = section("exit");
        let mut codes = 0;
        let mut signals = 0;
        for l in &lines {
            if let Some(rest) = l.strip_prefix("exit ") {
                let (code, text) = rest.split_once(' ').unwrap();
                let code: i64 = code.parse().unwrap();
                let want = (text != "nil").then(|| unquote(text));
                #[cfg(windows)]
                {
                    let status = std::process::Command::new("cmd")
                        .args(["/C", &format!("exit {code}")])
                        .status();
                    assert_eq!(exit_text(status), want, "{l}");
                }
                #[cfg(unix)]
                if (0..=255).contains(&code) {
                    use std::os::unix::process::ExitStatusExt;
                    let status = ExitStatus::from_raw((code as i32) << 8);
                    assert_eq!(exit_text(Ok(status)), want, "{l}");
                }
                codes += 1;
            } else if let Some(rest) = l.strip_prefix("signal ") {
                let (sig, text) = rest.split_once(' ').unwrap();
                let _sig: i32 = sig.parse().unwrap();
                let _want = format!("signal: {}", unquote(text));
                // A wait status carries signals 1..=126 only.
                #[cfg(target_os = "linux")]
                if (1..=126).contains(&_sig) {
                    use std::os::unix::process::ExitStatusExt;
                    assert_eq!(
                        exit_text(Ok(ExitStatus::from_raw(_sig))).as_deref(),
                        Some(_want.as_str()),
                        "{l}"
                    );
                }
                signals += 1;
            }
        }
        assert!(codes >= 10);
        assert!(signals >= 10);
        let failed = std::io::Error::other("wait: no child processes");
        assert_eq!(
            exit_text(Err(failed)).as_deref(),
            Some("wait: no child processes")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signalled_child() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            exit_text(Ok(ExitStatus::from_raw(9))).as_deref(),
            Some("signal: killed")
        );
        assert_eq!(
            exit_text(Ok(ExitStatus::from_raw(11 | 0x80))).as_deref(),
            Some("signal: segmentation fault (core dumped)")
        );
    }

    #[test]
    fn ffmpeg_argv_is_gos() {
        let want: Vec<String> = section("ffmpeg")
            .iter()
            .map(|l| unquote(l.strip_prefix("arg ").unwrap()))
            .collect();
        assert_eq!(FFMPEG_ARGS.to_vec(), want);
    }

    // ------------------------------------------------------------ the real thread

    #[derive(Clone, Default)]
    struct Flag(Arc<std::sync::atomic::AtomicU8>);
    impl Ctx for Flag {
        fn err(&self) -> Option<CtxErr> {
            match self.0.load(Ordering::SeqCst) {
                0 => None,
                _ => Some(CtxErr::Canceled),
            }
        }
    }

    #[derive(Default)]
    struct Bot {
        started: Option<Duration>,
        elapsed: Duration,
        paused: bool,
    }
    impl LockedBot for Bot {
        fn kill_requested(&self) -> bool {
            false
        }
        fn is_paused(&self) -> bool {
            self.paused
        }
        fn started(&self) -> bool {
            self.started.is_some()
        }
        fn mark_started(&mut self, now: Duration) {
            self.started = Some(now);
        }
        fn add_elapsed(&mut self, d: Duration) {
            self.elapsed += d;
        }
    }
    #[derive(Clone, Default)]
    struct Gate(Arc<Mutex<Bot>>);
    impl BotGate for Gate {
        fn lock(&self, f: &mut dyn FnMut(&mut dyn LockedBot)) {
            f(&mut *self.0.lock().unwrap())
        }
    }

    #[derive(Clone, Default)]
    struct Timed(Arc<Mutex<Vec<(Instant, RtpPacket)>>>);
    impl PacketSink for Timed {
        fn send(&mut self, packet: RtpPacket) {
            self.0.lock().unwrap().push((Instant::now(), packet));
        }
    }

    /// Plan step 5's check: the real ffmpeg stream through the pump thread
    /// with the real clock. Every audio page arrives, in order, as one
    /// packet (the payloads Go's pump wrote, by SHA-256), with seq +1 and
    /// ts +960, 20 ms apart.
    #[test]
    fn real_stream_through_the_pump_thread() {
        let want: Vec<String> = vectors::cases()
            .into_iter()
            .find(|c| c.name == "ffmpeg-whole")
            .unwrap()
            .lines
            .into_iter()
            .filter(|l| l.starts_with("write "))
            .collect();
        let timed = Timed::default();
        let sink = output(timed.clone(), Some(Packetizer::random(1, 111)));
        let gate = Gate::default();
        let ready = Arc::new(ReadyGate::default());
        for f in [
            &ready.bound,
            &ready.room_connected,
            &ready.publisher_connected,
        ] {
            f.store(true, Ordering::SeqCst);
        }
        let mut c = SampleController::new(Flag::default(), gate.clone(), ThreadClock::new(), sink);
        let r = ready.clone();
        c.ready = Some(Box::new(move || r.ready()));
        let pages = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p = pages.clone();
        let handle = spawn_pump(vectors::FFMPEG_SAMPLE, c, move || {
            p.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(handle.join().unwrap().0, Ok(()));
        let sent = timed.0.lock().unwrap().clone();
        let got: Vec<String> = sent
            .iter()
            .map(|(_, p)| format!("write {} {}", p.payload.len(), sha(&p.payload)))
            .collect();
        assert_eq!(got, want);
        assert_eq!(pages.load(Ordering::SeqCst), 77);
        for w in sent.windows(2) {
            assert_eq!(
                w[1].1.header.sequence_number,
                w[0].1.header.sequence_number.wrapping_add(1)
            );
            assert_eq!(
                w[1].1.header.timestamp,
                w[0].1.header.timestamp.wrapping_add(960)
            );
        }
        let span = sent.last().unwrap().0 - sent[0].0;
        let ideal = FRAME * (sent.len() as u32 - 1);
        assert!(
            span >= ideal - Duration::from_millis(5) && span <= ideal + Duration::from_millis(60),
            "{span:?} for {ideal:?}"
        );
        let mut gaps: Vec<Duration> = sent.windows(2).map(|w| w[1].0 - w[0].0).collect();
        gaps.sort();
        let median = gaps[gaps.len() / 2];
        assert!(
            median >= Duration::from_millis(18) && median <= Duration::from_millis(22),
            "{median:?}"
        );
        let bot = gate.0.lock().unwrap();
        assert_eq!(bot.elapsed, FRAME * sent.len() as u32);
        assert!(bot.started.is_some());
    }

    /// The pump thread notices a cancel within a frame, even while paused.
    /// A busy machine may run the thread late, so one prompt end of ten
    /// is enough: a pump that looks too seldom is late every time.
    #[test]
    fn cancel_is_seen_within_a_frame_while_paused() {
        let mut took = Vec::new();
        while took.len() < 10 {
            took.push(cancel_while_paused());
            if took[took.len() - 1] < Duration::from_millis(45) {
                return;
            }
        }
        panic!("{took:?}");
    }

    fn cancel_while_paused() -> Duration {
        let gate = Gate::default();
        gate.0.lock().unwrap().paused = true;
        let ctx = Flag::default();
        let c = SampleController::new(
            ctx.clone(),
            gate.clone(),
            ThreadClock::new(),
            output(Timed::default(), None),
        );
        let handle = spawn_pump(vectors::FFMPEG_SAMPLE, c, || {}).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let at = Instant::now();
        ctx.0.store(1, Ordering::SeqCst);
        assert_eq!(handle.join().unwrap().0, Err(PumpError::Canceled));
        at.elapsed()
    }

    /// Go's `waitFor` returns as soon as the context ends. ThreadClock's
    /// wait sees a cancel within a slice, not at the end of the delay; an
    /// ended context returns at once; a live one waits the whole delay.
    /// Rust-only (`music_bot_clock.go:86-95`); the bounds are loose so a
    /// busy machine does not fail it.
    #[test]
    fn thread_clock_wait_ends_on_cancel() {
        let clock = ThreadClock::new();
        let done = Flag::default();
        done.0.store(1, Ordering::SeqCst);
        let at = Instant::now();
        assert_eq!(
            clock.wait(&done, Duration::from_secs(5)),
            Err(CtxErr::Canceled)
        );
        assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());

        let ctx = Flag::default();
        let flag = ctx.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            flag.0.store(1, Ordering::SeqCst);
        });
        let at = Instant::now();
        assert_eq!(
            clock.wait(&ctx, Duration::from_secs(5)),
            Err(CtxErr::Canceled)
        );
        let took = at.elapsed();
        canceller.join().unwrap();
        assert!(
            took >= Duration::from_millis(30) && took < Duration::from_secs(1),
            "{took:?}"
        );

        let at = Instant::now();
        assert_eq!(
            clock.wait(&Flag::default(), Duration::from_millis(25)),
            Ok(())
        );
        assert!(at.elapsed() >= Duration::from_millis(25));
    }

    /// The hand-off after the lock (plan-v2 §10.4 step 6), against Go's
    /// "once Pause returns no further sample can escape"
    /// (`music_bot_clock.go:51-54`): a Pause that takes the bot lock
    /// between the write and the hand-off already sees that sample counted
    /// (elapsed, next), lets exactly that one packet out, and the next
    /// write is held. So at most the one sample committed before Pause
    /// leaves after it returns.
    #[test]
    fn pause_between_write_and_hand_off_lets_one_packet_out() {
        struct PauseOnSend {
            gate: Gate,
            sent: Arc<Mutex<Vec<(u16, bool, Duration)>>>,
        }
        impl PacketSink for PauseOnSend {
            fn send(&mut self, packet: RtpPacket) {
                // Pause lands here, after the controller released the lock.
                let mut bot = self.gate.0.lock().unwrap();
                let first_pause = !bot.paused;
                bot.paused = true;
                self.sent.lock().unwrap().push((
                    packet.header.sequence_number,
                    first_pause,
                    bot.elapsed,
                ));
            }
        }
        let gate = Gate::default();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let writer = output(
            PauseOnSend {
                gate: gate.clone(),
                sent: sent.clone(),
            },
            Some(Packetizer::with_origin(10, 0, 1, 111)),
        );
        let ctx = Flag::default();
        let mut c = SampleController::new(ctx.clone(), gate.clone(), ThreadClock::new(), writer);
        assert_eq!(c.write_sample(&[1; 10], FRAME), Ok(()));
        // The paused controller holds the next sample until the context ends.
        let flag = ctx.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            flag.0.store(1, Ordering::SeqCst);
        });
        assert_eq!(
            c.write_sample(&[2; 10], FRAME),
            Err(WriteError::Ctx(CtxErr::Canceled))
        );
        canceller.join().unwrap();
        assert_eq!(*sent.lock().unwrap(), vec![(10, true, FRAME)]);
        assert_eq!(gate.0.lock().unwrap().elapsed, FRAME);
        assert_eq!(c.next(), None);
    }

    #[test]
    fn ready_gate_needs_all_three() {
        let g = ReadyGate::default();
        assert!(!g.ready());
        g.bound.store(true, Ordering::SeqCst);
        g.room_connected.store(true, Ordering::SeqCst);
        assert!(!g.ready());
        g.publisher_connected.store(true, Ordering::SeqCst);
        assert!(g.ready());
        g.room_connected.store(false, Ordering::SeqCst);
        assert!(!g.ready());
    }
}
