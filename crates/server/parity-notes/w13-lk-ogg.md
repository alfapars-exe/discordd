# w13-lk-ogg: the Ogg page reader and the paced pump

Branch `server/w13-lk-ogg`, cut from `server/w13-lk-deps` at 64d413e0. Scope:
plan-v2 §9 and §10.1 to §10.3, plus the parts of §10.4 and §10.5 that need no
peer connection. This is step 5 of the plan, with unit tests U2, U8 and U13, and
the non-PC part of U7. Cargo.toml and Cargo.lock are unchanged.

## What is implemented

`crates/server/src/music/lk/`:

- `mod.rs`: `pub mod ogg; pub mod pump;` only.
- `ogg.rs`: a port of pion's `pkg/media/oggreader/oggreader.go` (webrtc v4.2.26),
  limited to what the bot calls, `NewWith` (checksums on) and `ParseNextPage`.
  - `read_full` is Go's `io.ReadFull`:
    - 0 bytes before the end gives `EOF`;
    - some bytes, but not all, gives `unexpected EOF`;
    - an empty buffer reads nothing;
    - any other read error is returned by its text;
    - `Interrupted` is retried, as Go's `os.File` retries EINTR.
  - The CRC table and rule, `validateOpusPageHeader`, `parseBasicHeaderFields`,
    `parseChannelMapping` and `parseExtendedChannelMapping` follow pion in its
    order. Each error has pion's text (`OggError`).
- `pump.rs`:
  - `pump_ogg_to_track` is `pumpOggToTrack` (`music_bot_pipeline.go:886-948`):
    - one page is one 20 ms sample;
    - empty, `OpusTags…` and `OpusHead…` pages are skipped;
    - `on_page` fires once per parsed page after the OpusHead page;
    - the five log records (`PumpLog`, logged by `emit`);
    - the return texts. `PumpError::Canceled` is `context.Canceled` returned as
      is; DeadlineExceeded is wrapped, as `errors.Is(werr, context.Canceled)`
      decides.
  - `SampleController` is `musicSampleController.WriteSample`
    (`music_bot_clock.go`). Its parts:
    - the context check;
    - the kill check under the bot lock;
    - pause and readiness, which reset `next`;
    - the catch-up rule: the deadline is kept if less than one frame late;
    - the write under the lock; on success, `startedAt` (at the clock reading
      that drove the write), `elapsed` and `next`;
    - `on_start` after the lock, on the first successful write only;
    - waits of `min(delay, 20 ms)`, or 20 ms while paused or not ready.

    The injection points:
    - the clock (`Clock`: `now`, `wait`), the bot lock (`BotGate`/`LockedBot`)
      and the context (`Ctx`) are traits;
    - `ThreadClock` is the real clock: `std::thread::sleep` on the pump thread
      towards an absolute deadline, in slices of at most 2 ms
      (`WAIT_SLICE`), with the context checked before each slice (review
      fix, see below);
    - `ready` and `on_start` are boxed closures.
  - `TrackSink` is the write, split at the bot lock: `write_sample` runs under
    it and `flush` after it.
  - `TrackWriter` is server-sdk-go's `LocalTrack.WriteSample` for a sample that
    has only a Duration, plus `LimitSizeInterceptor`. In order:
    1. no packetizer (unbound): Ok;
    2. `frame encryption: <e>`;
    3. pion's packetizer: seq + 1, the current ts, marker, then ts + 960; an
       empty payload only advances ts. The packet is a complete
       `rtc::rtp::Packet` (`RtpPacket` is that type): V=2, P=0, X=0, no CSRC,
       M=1, and the binding's SSRC and PT, which the `Packetizer` is given at
       bind time (review fix, see below);
    4. `disconnected`: drop, Ok;
    5. payload > 1200: `packetization payload size should not greater than 1200
       bytes`, with seq and ts already used.

    The packet is then held and handed to a `PacketSink` in `flush`, outside
    the lock. `PacketSink::send` returns nothing: a closed channel is the
    track going away (§10.4 step 6).
  - `Packetizer::random(ssrc, pt)` takes pion's origins: sequencer state
    uniform in [0, 32767) as `Intn(32767)` (a u16 draw, 65534 and 65535
    drawn again), so the first seq is 1 to 32767, and a random u32 timestamp.
  - `ReadyGate` holds the three atomics of Go's `ready` closure: bound, room
    connected, publisher PC connected.
  - `spawn_pump` runs the loop on an OS thread named `music-pump`.
  - `FFMPEG_ARGS` is `playTrackFFmpegArgs`.
  - `exit_text` / `exit_status_text` / `signal_name` are U13 (see the
    corrections).
- `crates/server/src/music/mod.rs`: one added line, `mod lk;`, under
  `#[allow(dead_code)]` with a comment. **The allow stays until plan step 8 wires
  the module.** Nothing else in the server sources was touched.

## Vectors made by Go (committed)

Both programs ran with go 1.27.5, `GOFLAGS=-mod=mod GOPROXY=off`, from
`server/`. Nothing was missing from the module cache. Each ran twice with
byte-identical output, and `server/go.mod` and `go.sum` stayed unchanged.

- `tools/lk-ogg-vectors.go` produces `tests/lk_ogg_go_vectors.txt`, 90 streams.
  - Mode `gen <ffmpeg.exe>` made `tests/lk_ogg_ffmpeg_sample.ogg` (35,639
    bytes). The input is a 1.5 s stereo tone (440/880 Hz, WAV on a pipe) fed
    through ffmpeg n8.1 with the bot's exact argv.
  - For every stream, Go's real `oggreader.NewWith` and `ParseNextPage` loop
    records the init result, each page (granule, length, payload SHA-256) and
    the ending error. Then a verbatim copy of `pumpOggToTrack` records each
    written sample, each log record (level, message, attrs), the `onPage`
    count and the returned text.
  - `pumpOggToTrack` is unexported, so it is copied with its logger replaced by
    a recording slog handler.
  - Streams (hand-built bytes, printed as hex):
    - normal; empty; head only; head and tags only;
    - two packets in one page; a packet spanning two pages;
    - lacing runs of 255 (255, 510, 600, 254, 256); 255 segments; lacing
      entries of 0;
    - 0-segment pages in the middle, last, and right after the tags;
    - later OpusHead and OpusTags pages; audio payloads of 1, 7 and 8 bytes;
    - truncations at every point of page 0 (in and after the header, in and
      after the table, in the payload), of page 1 (tags), of page 2 (before
      any sample) and of page 3 (after a sample);
    - bad CRC in pages 0, 1 and 5;
    - bad capture pattern in pages 0 and 5, with and without a recomputed CRC;
    - a bad version in pages 0 and 4;
    - page 0 header types 0, 1, 3, 4 and 6;
    - page 0 payloads: OpusTags; 18 bytes; an unknown signature (`got ` with a
      trailing space); 0 segments; family 0 at 20 bytes;
    - families 1 (correct, short, long, no extra), 2, 255 (also with 0
      channels), 3, 7 and 254;
    - read errors at the start, in a header, at a page boundary and in a
      payload;
    - sink failures: first write, third write, Canceled, DeadlineExceeded.
  - Streams made from the real ffmpeg stream: whole; cut at, in and after the
    header of page 10; cut in the payload of page 10; cut in the tags; a byte
    flipped in a payload, in a granule and in the head.
- `tools/lk-ogg-vectors.go pipe` produces `tests/lk_ogg_pipe_go_vectors.txt`
  (review fix for finding 6): Go's `pumpOggToTrack` over a real child's
  `exec.Cmd.StdoutPipe`, the child being `cmd /C type <cut of the sample>`
  (binary-safe, checked by SHA-256). Five cases where the child exits
  (whole; cut at, in the header of, in the payload of page 10; head only)
  and five where it then blocks on `set /p` and is killed with
  `Process.Kill` once the pump has seen N pages and 300 ms passed (at page
  10, in its header, in its payload, after the tags, inside page 0).
- `tools/lk-pump-vectors.go` produces `tests/lk_pump_go_vectors.txt`:
  - **clock**: 26 scripts drive a verbatim copy of `musicSampleController`
    (`WriteSample`, `clockNow`, `waitFor`) and `killRequestedLocked`, on a
    stand-in `botInstance` that holds only the fields they use.
    - The harness is a fake clock, scripted events, a recording sink and a
      fake context. It prints every `ready()` call, wait, write and `onStart`,
      and each call's result, `next`, `elapsed` and `startedAt`. The Rust test
      mirrors the harness line for line.
    - Scripts: steady; burst; early arrivals; late by 19.999999 ms (kept);
      late by exactly 20 ms (reset); late by 1 ns; very late; partial waits;
      write cost 3 ms and 25 ms; pause during a wait; paused at start; a 1 s
      pause; a not-ready window; not ready at start; paused and not ready
      overlapping; kill while waiting; stopping while paused; cancel while
      waiting and while paused; deadline; cancel and kill together; a failing
      write (next and elapsed unchanged, the next call writes at once); a
      failing first write; already started (no `onStart`); `ready == nil`.
  - **rtp**:
    - server-sdk-go's real `LocalTrack` (`NewLocalTrack` with
      `WithFrameEncryptor`) is bound to a fake `TrackLocalContext`. Its write
      stream is the real `LimitSizeInterceptor`'s `BindLocalStream` writer.
      Writes of 1, 160, 320, 1200, 1201, 900, 1500 and 200 bytes; with +30
      encryption 1170 (passes) and 1171 (fails); encryption failures; empty
      samples; an unbound track. The script records the results and each
      packet's seq/ts deltas, marker, version, padding, extension, CSRC
      count, length, SSRC and PT, and the header as the write stream got it,
      marshalled by pion with seq and ts rebased to the first packet.
    - pion's packetizer with `NewFixedSequencer(65534)`,
      `WithTimestamp(0xFFFFF000)`, `WithSSRC(7)`, PT 111 across both wraps,
      each packet also printed whole as `Marshal()` hex (`wire`).
  - **exit**:
    - `exec.Command("cmd", "/C", "exit N").Run()`'s error text for 0, 1, 3,
      101, 255, 256, 65535, 65536, -1073741819 (0xc0000005), -1 and
      2147483647;
    - `syscall.Signal.String` for -1 to 66 on linux/amd64. The table is parsed
      from `GOROOT/src/syscall/zerrors_linux_amd64.go` because the tool runs on
      Windows; the rule is copied from `syscall_unix.go`.
  - **ffmpeg**: `playTrackFFmpegArgs`, copied.

## Tests and what each proves

All are in `cargo test --release --offline` with no network. 18 tests are new
(14 in the first round, 4 from the review); the suite has 474 passed, 0 failed
and 1 ignored. The Go vector programs were rerun twice after the review with
byte-identical output and `server/go.mod`, `go.sum` unchanged.

| test | proves | against |
|---|---|---|
| `ogg::pages_and_errors_match_pions_oggreader` | U2 reader: same init result, pages (granule, len, SHA-256) and final error, text and variant, for all 90 streams | pion `oggreader.NewWith` + `ParseNextPage` |
| `ogg::error_texts` | every `OggError` text was printed by Go, including the trailing space | same |
| `ogg::opus_head_fields` | OpusHead fields; the family 2 mapping bytes; 47 bytes read | none, Rust-only: hand-checked from pion `parseBasicHeaderFields` and `parseExtendedChannelMapping`, no vector |
| `ogg::short_reads_and_interrupts` | 1-byte reads with interrupts give the same pages | none, Rust-only: hand-checked from `io.ReadFull`, no vector |
| `pump::ogg_loop_matches_go_pump` | U2 loop: same samples written (SHA-256), log records, `onPage` count and returned text, for all 90 streams | copy of `pumpOggToTrack` |
| `pump::clock_matches_go_controller` | U8: the same trace for all 26 scripts | copy of `musicSampleController.WriteSample` |
| `pump::rtp_write_matches_go_local_track` | the non-PC half of U7: the limit text, results, seq/ts deltas, marker, version, padding, extension, CSRC count, payload length, SSRC and PT, all read from the Rust packet; its header marshalled by `rtc`'s `Marshal` equals pion's bytes; the wraps, and each wrap packet's whole wire bytes equal pion's `Marshal()` | `LocalTrack.WriteSample` + `LimitSizeInterceptor` + `writeRTP`'s SSRC/PT; pion `Packetize` + `Packet.Marshal` |
| `pump::random_origins` | the first seq is in 1..=32767 | none, Rust-only: hand-checked from `rtp.NewRandomSequencer`, no vector |
| `pump::random_seq_state_is_uniform` | every sequencer state in [0, 32767) has exactly two of the 65536 draws; 65534 and 65535 are drawn again | none, Rust-only: Go's draw is random (`Intn(1<<15-1)`, rtp `sequencer.go`) |
| `pump::ogg_loop_over_a_child_pipe_matches_go` (Windows) | the Ogg loop over a real `ChildStdout` gives Go's writes, logs, page count and texts when the child exits or is killed mid-header, mid-payload or at a page boundary | Go's `pumpOggToTrack` over `exec.Cmd.StdoutPipe` |
| `pump::thread_clock_wait_ends_on_cancel` | the real clock returns `Canceled` at once for an ended context and within slices of a cancel during a 5 s wait; a live context waits the whole delay | none, Rust-only (`waitFor`, `music_bot_clock.go:86-95`) |
| `pump::pause_between_write_and_hand_off_lets_one_packet_out` | a Pause that lands after the lock and before the hand-off already sees the sample counted (elapsed 20 ms), exactly that one packet goes out, and the next sample is held | none, Rust-only: bounds the accepted difference of finding 3 |
| `pump::disconnected_track_drops_packets` | `disconnected`: the numbers advance, nothing is sent, no size check | none, Rust-only: hand-checked from `localtrack.go:544`, no vector |
| `pump::exit_texts_match_go` | U13: the exit-code rule for every code; on Windows, real children equal Go's texts; signal names -1 to 66 | os/exec `ProcessState.String`, `Signal.String` |
| `pump::signalled_child` (unix only) | a real signalled status gives `signal: killed` / `(core dumped)` | the same rule; **does not run on Windows** |
| `pump::ffmpeg_argv_is_gos` | the argv | `playTrackFFmpegArgs` |
| `pump::real_stream_through_the_pump_thread` | step 5's check. The real ffmpeg stream goes through `spawn_pump` + `SampleController` + `ThreadClock` + `TrackWriter`. All 76 packets arrive in Go's order with Go's payloads, seq +1, ts +960, 77 progress calls, a median gap of 18–22 ms, a span within −5/+60 ms of 75 × 20 ms, and `elapsed` = 76 × 20 ms | the Go pump's `write` lines for `ffmpeg-whole` |
| `pump::cancel_is_seen_within_a_frame_while_paused` | U8: the blocking driver returns `Canceled` within 45 ms of a cancel while paused | none, Rust-only (`waitFor`); timing-sensitive, so it may be flaky on a loaded runner. The fake-clock vectors prove the logic |
| `pump::ready_gate_needs_all_three` | the three-condition gate | none, Rust-only: hand-checked from `music_bot_pipeline.go:689-700`, no vector |

A mutation check was run and then reverted. Changing the catch-up `<` to `<=`
fails the clock test, and making a partial read `EOF` fails both Ogg tests.

## Where the plan was corrected (Go source wins)

1. **§10.2 step 1.** Go checks `ctx.Err()` **before** taking the bot lock. Only
   the kill check runs under it. Implemented as Go does.
2. **§10.2 step 3.**
   - `first` is computed after the write, whatever its result, but `startedAt`
     and `onStart` follow only a successful one.
   - `startedAt` is the **same clock reading** that drove the decision, not a
     fresh `SystemTime::now()`. The branch's `PlaybackCtl` stamps a fresh one.
   - `LockedBot::mark_started(now)` receives that reading. `ThreadClock::wall`
     converts it to wall time.
3. **§10.1 and §10.2: "unchanged from the branch's `PlaybackCtl`" and "shares
   `step()` with the async driver".** `PlaybackCtl` lives in `service.rs` (on
   `server/w7-music-audio`, not on this base). It is async and reads the private
   `BotState`. This task may not touch the service, so `pump.rs` has its own
   synchronous controller behind traits. Step 8 must implement `BotGate` on
   `Bot` and retire `PlaybackCtl::write_sample` or make it delegate. The two
   must not both exist.
4. **§9.**
   - The plan does not say that **the version byte is never checked**. A bad
     version on page 0 or a later page is accepted (vectors `bad-version-*`).
   - Page 0's header type must be exactly 0x02, so BOS|EOS (6) fails.
   - Header-only and head-plus-tags streams end with `audio stream ended
     without any Opus samples`, not `oggreader init: EOF`. That confirms REQ
     §6.3.
   - A truncation inside page 0 gives `oggreader init: …`. The same truncation
     later gives a clean end when samples were written, and `audio stream ended
     without any Opus samples` when none were.
   - `on_page` does not count the OpusHead page.
5. **§10.4, not in the plan.**
   - `LocalTrack.disconnected` returns nil after `Packetize`, before the
     interceptors. The numbers advance, nothing is sent and the size is not
     checked. This is implemented as `TrackWriter::disconnected`.
   - An empty (encrypted) payload makes `Packetize` advance only the timestamp.
     The pump never writes one; it is implemented anyway.
6. **§10.4 step 4, the origins.** `NewRandomSequencer` draws the state from
   `[0, 32767)`, so the first seq is 1 to 32767, not any u16. The timestamp is
   any u32.
7. **U13.** `exit_text` lives in `pipeline.rs` on `server/w7-music-audio`, which
   is not on this base. It is ported here in `pump.rs` with Go vectors. **When
   the branches meet, keep one copy.** This one is checked against Go; w7's was
   checked by hand.
   - `signal_name` and the signal formatting are pure functions here, so the
     Linux table is checked on Windows too.
   - The real signalled-child test is `cfg(unix)` and was **not run** here.

## What is not done

- **Review findings left on purpose** (finding numbers as in the review):
  - 2, `PacketSink::send` returns nothing. Go hands SRTP, interceptor and
    `io.ErrClosedPipe` errors back from `WriteSample` synchronously
    (`localtrack.go:548-556`, `track_local_static.go:209-214`,
    `srtp_writer_future.go:124-134`). webrtc-rs's driver only logs them
    (`driver.rs` `SenderRtp`, `error!("Failed to send RTP")`), so nothing
    could be returned. Plan §20.1 accepts this. Only frame encryption and the
    size limit fail a write synchronously, in both.
  - 3, the hand-off runs after the lock. Go writes under `bot.mu`
    (`music_bot_clock.go:51-54`): once Pause returns, no sample leaves. Here
    the sample is committed under the lock (seq, ts, elapsed, next), so Pause
    sees the same state as in Go, but the packet is handed off after it. A
    Pause that lands in between lets that one committed packet out after it
    returns, and more only if the 8-slot channel is full. The test
    `pause_between_write_and_hand_off_lets_one_packet_out` bounds it. This is
    a named part of §20.4 for `parity-notes/music.md`. A `try_send` under
    the lock would not restore Go's guarantee, because the packet still has
    to pass the writer task and the driver's channel. Blocking under the std
    mutex could stall every task that takes it.
  - 4, partly. `ThreadClock::wait` now sees a cancel within one 2 ms slice,
    where Go's `waitFor` sees it at once. The remaining difference is this
    latency of at most one slice plus the sleep's overshoot, and the return
    value is the same. `Condvar::wait_timeout` and `park_timeout` would wake
    at once but, on Windows, wait in whole milliseconds on the system tick
    (std `sys/sync/condvar/futex.rs`, `thread_parking`, via `dur2timeout`).
    `thread::sleep` uses the high-resolution waitable timer
    (`sys/thread/windows.rs`). Only the last slice decides when a wait
    ends, so the frame timing is the single sleep's, as measured by gates-a.
    The extra wake-ups (10 per frame) have to be measured again in step 9.
  - 6, other read errors. The case that happens (the pipe's end, on exit or
    on kill) is proved equal above. Any other OS read error would still
    differ in text. Rust gives `<message> (os error N)`, while Go gives
    `read |0: <message>`. Go's `file already closed` needs a read after
    `Close`. Rust's ownership rules that out, and Go's bot reaps only after
    the pump returns (`music_bot_pipeline.go:701-711`). A unix run of the
    pipe test is not done; on Linux both read EOF from a closed pipe.
- Wiring (step 8):
  - `BotGate` on the service's `Bot`;
  - the `ready` closure from `ReadyGate`, with the atomics set by
    `track.rs`/`engine.rs`/`pc.rs` callbacks;
  - `PacketSink` as the 8-slot `tokio::sync::mpsc` `blocking_send` to the
    track's writer task, which calls `TrackLocalStaticRTP::write_rtp`;
  - the frame encryptor from `e2ee.rs`;
  - `PumpLog::emit` and `on_page` to the stall watchdog;
  - `ffmpeg_args` in `pipeline.rs`;
  - the `#[allow(dead_code)]` on `mod lk;`.
- **Lock contract for step 8.** The `ready` closure and `TrackSink::write_sample`
  run while the bot lock is held (as in Go). Neither may take `st`:
  `std::sync::Mutex` is not reentrant, so that would deadlock.
- Step 8 creates the `Packetizer` at bind time with the sender's SSRC and the
  negotiated Opus PT (`Packetizer::random(ssrc, pt)`). webrtc-rs does not
  stamp them: `TrackLocalStaticRTP::send_rtp` forwards the packet as is,
  the driver only adds negotiated extensions (`driver.rs` `SenderRtp`), and
  `RTCRtpSender::write_rtp` checks `header.ssrc` against its own.
- U7's remaining parts need a peer connection or `e2ee.rs`. These are:
  - "not binding" and a closed channel mapping to Ok;
  - a new bind generation giving new origins;
  - the real 1170/1171 sizes through the GCM encryptor.

  The packetizer and limit halves are covered here with a +30 fake encryptor.
- Pacing on Linux (plan step 9) was not measured; only the Windows test above
  ran.
- Info records (`clean EOF`, `first sample written successfully`) go to stderr
  as `INFO service.musicbot …`, following the w7 branch's convention. They do
  not go through `logx::Rec`, whose printer labels anything that is not an
  error as WARN.

## Review fixes (branch `server/w13-lk-ogg-fix`)

Each finding was checked against the Go source first.

1. **The packet now carries the full header.** `RtpPacket` had no version,
   padding, extension, SSRC or payload-type fields, and the test printed Go's
   values for these as constants. Go sets the SSRC and PT per binding
   (`track_local_static.go:202-203`), and the packetizer sets V=2, P=0, X=0.
   webrtc-rs sets none of them for us (see "What is not done"). Fixed:
   - `RtpPacket` is now `rtc::rtp::Packet`, and the `Packetizer` holds the
     SSRC and PT.
   - The Go tool prints each packet's marshalled header and each fixed
     packetizer packet's whole wire bytes.
   - The Rust test reads every column from the packet and compares the
     `rtc` marshalled bytes with pion's.
2. **Left as is: write errors do not come back.** This is plan §20.1 (see
   "What is not done").
3. **Left as is: the hand-off runs after the lock.** It is now named and
   bounded by a test (see "What is not done").
4. **Fixed: the real clock's wait is now interruptible.** It sees a cancel
   within 2 ms. A new test covers it, and the remaining difference is
   recorded.
5. **Fixed: the random sequence origin is unbiased.** The two over-weighted
   draws are now rejected, which gives the same uniform `[0, 32767)` as
   Go's `Intn`. A new test covers it.
6. **Proved for the case that occurs.**
   - The new Go vectors run the bot's loop over a real child pipe that exits
     or is killed. The Rust test reads a real `ChildStdout` and gets the same
     result.
   - Both stacks read a broken pipe as EOF (Go `internal/poll/fd_windows.go`
     kindPipe; Rust std `sys/pal/windows/handle.rs`).
   - Other OS error texts are left for step 8 (see "What is not done").
