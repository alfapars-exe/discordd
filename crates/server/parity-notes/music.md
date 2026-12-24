# Music bot (wave 2; audio in wave 7)

Module: `crates/server/src/music/` (`mod.rs`, `handlers.rs`, `service.rs`, `repo.rs`, `metadata.rs`, and for the audio `media.rs`, `pipeline.rs` and `lk/`).
Parity scripts: `contract/parity/music.mjs` (routes and stored state), `contract/parity/music-audio.mjs` (the audio, end to end), `contract/parity/music-join.mjs` (joins that fail), `contract/parity/music-failures.mjs` (everything else that fails).

## What is ported

All 14 `Music.*` routes, each with Go's check order:

- Search, Play, Pause, Resume, Stop, Skip, Seek, State, Restore, AdoptControl
- RemoveQueueItem, ReorderQueue, ShuffleQueue, SetRepeatMode

The parts behind them:

- **Commands.** The protocol 2 guard (`guardedCommand`) and the legacy paths.
- **Access checks.** `requirePerm` and `musicAccessContext`. The re-check runs on every later step: the session, membership, the channel and fresh permissions.
- **Limiter.** The play/search limiter is shared: 5 per minute, then a 30 s cooldown with Retry-After.
- **Error mapping.** pkg.Error, ErrorCtx and ErrorCtxCode, plus `musicFailure` (504/502 with the `MUSIC_*` codes) and `musicControlError` (428/429).
- **Durable state.** These run with Go's SQL and transactions:
  - `music_sessions`, `music_control_heads` and `music_operation_receipts`;
  - the identity advisory lock;
  - receipts and replays, including "request id was already used with another payload";
  - the head CAS and session rotation on Stop;
  - the equal-revision confirmation;
  - `require_live_actor`.
- **Startup restore.** The paused queues load at startup, and a channel with an empty queue is skipped.
- **Privacy.** Requesters with `deleted_at` set show as "Deleted User" in every state that is read or published.
- **yt-dlp.**
  - Metadata extraction and search run with Go's arguments and bounds: 30 s and 20 s timeouts, a 4 MiB stdout cap, an 8 KiB stderr tail and 4 concurrent extractions.
  - The output is parsed and the failures are classified as in Go.
  - The URL guard runs at both stages: the syntax and host allow-list, then DNS with private addresses refused.
- **The in-memory bot state machine.** It is the Go service's control flow:
  - the lifecycle stripes, the session and state locks;
  - enqueue with rollback, queue edits, repeat, seek replay, skip, pause and resume;
  - the 5-minute idle leave and the cap of 3 failures in a row;
  - the transition retry backoff, Stop and StopAll at shutdown (paused queues are kept);
  - reconnect after a disconnect, publisher ownership and the per-request cleanup of a bot that an attempt created.

## The media connection (w13: webrtc-rs)

`MusicMedia` / `MediaRoom` (`music/mod.rs`) are implemented by `music/media.rs` (the connect), `music/pipeline.rs` (yt-dlp | ffmpeg for one track) and `music/lk/` (the pure-Rust LiveKit client of plan-v2: signalling, E2EE, the Ogg pump). The wave-7 publisher on the LiveKit Rust SDK and libwebrtc (`livekit_media.rs`, `signal.rs`, commit 83104715) is gone, and with it the `livekit`, `livekit-net`, `livekit-protocol` and `prost` crates, `.cargo/config.toml` (`crt-static`), `LICENSE-MUSIC-AUDIO`, `libwebrtc.sha256`, `tools/fetch-libwebrtc.mjs`, the CI steps that fetched libwebrtc and the `LK_CUSTOM_WEBRTC` guard of `contract/with-rust-server.mjs`. `Cargo.lock` is phase A's (309 packages); phase2-contracts added none. `cargo tree -i` finds no `aws-lc-sys`, `openssl-sys`, `webrtc-sys` or `livekit`.

**Design.** Go forwards what ffmpeg encoded: ffmpeg `-c:a libopus -b:a 128k -application audio -f ogg -page_duration 20000`, one Opus packet per Ogg page, one E2EE frame per packet, a pion track (playTrackFFmpegArgs music_bot_pipeline.go:803-810, pumpOggToTrack music_bot_pipeline.go:904-948). The Rust pipeline now runs Go's argv (`lk::pump::FFMPEG_ARGS`, unit test `ffmpeg_argv_is_gos`) and reads the same Ogg pages on its own OS thread (`lk::pump::spawn_pump`, `pump_ogg_to_track`, unit tests `ogg_loop_matches_go_pump`, `ogg_loop_over_a_child_pipe_matches_go`). Nothing decodes or re-encodes Opus.

**The sample clock** is Go's `musicSampleController` (music_bot_clock.go:25-76) as `lk::pump::SampleController`, synchronous on the pump thread, with Go's lock contract: `ready` and the track write run while the bot lock is held and never take it (music_bot_clock.go:25-76, controller built at music_bot_pipeline.go:689-702). `service::PlaybackCtl::controller` builds it from the service's bot: `BotLock` implements `lk::pump::BotGate` over `Bot::st` (kill request, pause, `startedAt`, `elapsed`), the track context is the track's `CancelToken`, and `onStart` is `broadcastState(bot)` driven through the runtime handle from the pump thread, as Go runs it on the pump goroutine (music_bot_pipeline.go:689-702). The async `PlaybackCtl::write_sample` of wave 7 is retired. Unit tests: `clock_matches_go_controller` (pump, Go vectors) and `sample_clock_like_go` (service: the first write stamps `startedAt`, each write adds 20 ms, a failed write keeps the clock, a paused bot waits until Skip ends the wait as `context canceled`) and `on_start_broadcasts_from_the_pump_thread` (onStart runs a real service's broadcastState from a non-runtime thread after the bot lock is released, music_bot_clock.go:25-76).

**Exit texts.** One implementation, `ops::backup::exit_text` (os.ProcessState.String); `pipeline` and `lk::pump` call it. Unit tests `exit_texts_match_go` (pump, Go vectors: exit codes 0-255 and signals -1..66 on Linux) and `exit_texts_like_go`, `a_real_childs_exit_text` (pipeline).

**The connect** (`media.rs`, connectBotToRoom music_bot_pipeline.go:39-140) runs Go's steps in Go's order: prepareMusicFrameEncryptor (music_bot_connection_setup.go:16-29) before the instance lookup, the instance and its log lines, the decrypted credentials, the 24 h token (roomJoin, canPublish, canSubscribe, no data; identity `__music_bot__:<channel>`, name `MusicBot`), "dialing livekit", the access re-check, the join, "livekit connected", then the track and its publication with a re-check before, between and after. See "The publication" below. With no voice service the first step returns Go's bare `music room E2EE key source is unavailable` (music_bot_connection_setup.go:18), which getOrCreateBot wraps as `livekit connect failed: ...` (music_bot_service.go:1298; unit test `a_connect_without_voice_is_gos_text`).

**The caller's context** (`service::CallerCtx`). Go passes ctx to the join (`JoinWithContextAndToken(ctx, ...)`, music_bot_pipeline.go:78), and waitReady returns `ctx.Err()` when ctx ends first (music_bot_service.go:179-195). getOrCreateBot runs under beginMusicWork's context, cancelled also when the music lifetime ends (music_worker_lifecycle.go:20-21, `CallerCtx::child_of`). Reconnect recovery uses `context.WithTimeout(context.Background(), 12*time.Second)` (music_bot_service.go:1060). Wave 7 wrapped `restore()` in `tokio::time::timeout(12 s)`, which dropped restore half-way through a join and could leave a bot in the map that nobody would ever mark ready (the w12 review's major defect). Now:

- recovery passes a 12 s `CallerCtx` down to the join; restore always runs to its end;
- the instance lookup, the join and all three re-checks observe the context; PublishTrack does not (music_bot_pipeline.go:45, 78, 107). `recheckMusicAccessContext` starts with `ctx.Err()` and runs its queries under the context and a limit of its own of 5 s (music_access_scope.go:25-51; called at music_bot_pipeline.go:73, 85, 102, 119), so a context that ends during the publication makes the re-check behind it fail and the bot leaves the room;
- a join that the context ends answers what the SDK answers: a context that was over before, its own error (`livekit connect: context deadline exceeded` / `context canceled`, engine.go:263-268); one that ends in the dial, validate's text, or `could not establish signal connection` where validate has none (engine.go:283-309); a deadline in the wait for the connection, `could not connect after timeout`, while a cancel is not seen in that wait at all (engine.go:1674-1696). The engine has left the room by then; getOrCreateBot wraps the error, abandons the bot (music_bot_service.go:1298-1299) and so releases every waiter on `ready`;
- a refused re-check marks the bot as stopping before the room is left (music_bot_pipeline.go:73-77, 84-88), so that the server's answer to our Leave starts no recovery;
- a panic in the connect abandons the bot with `livekit connect panic: <value>` (music_bot_service.go:1318-1323).

Unit tests: `a_join_ends_with_the_context`, `a_context_that_ends_in_the_publication_leaves_the_room`, `a_recheck_ends_with_the_context`, `a_recovery_ends_with_its_context_when_the_database_hangs`, `a_head_read_reports_the_context`, `recovery_tries_again_until_it_joins`, and for the engine `a_join_reports_the_context_like_go` and `a_dial_that_the_context_ends_is_validates_error` (its text from tools/lk-join-ref.go `fail` with a 300 ms deadline), `a_refused_recheck_marks_the_bot_before_the_leave`, `the_music_lifetime_cancels_the_join`, `wait_ready_ends_with_the_context`.

**Room keys after voice shutdown.** Go's clearFinalVoiceMetadata sets `sessionsFinalized` (voice_shutdown.go:78-81) and MusicRoomKey then returns `context.Canceled` (voice_e2ee.go:18-19), so a music connect after the voice shutdown fails with `prepare music room E2EE key: music room key: context canceled`. Rust's `Voice::shutdown` sets the same flag and `Voice::music_room_key` returns `context canceled` (unit test `voice_source_fails_after_shutdown_like_go`). In Go only MusicRoomKey reads the flag (`grep sessionsFinalized server/services/*.go`), so the voice token path is unchanged in both.

**`tools/music-audio`** (the listener and the stand-in yt-dlp and ffmpeg of the audio scripts) is a crate of its own and test-only; see "The listener" below.

**Binary size**: 51,464,704 bytes with libwebrtc (83104715), 31,414,784 bytes now; see "Binary size" below.

## The join (w13 step 7: lk/pc.rs, lk/xr.rs, lk/engine.rs)

SDK paths are server-sdk-go v2.19.0; pion is webrtc v4.2.26, ice v4.4.8, dtls v3.1.15, interceptor v0.1.51.

| Piece | Go |
| --- | --- |
| Connection manager: states, attempts, regions, back-off | manager.go:101-572 |
| Join: 10 s connect timeout, region attempts, validate's text, wait for the primary connection | engine.go:207-345, services/music_bot_pipeline.go:78 |
| OnJoinResponse; the two connections; offer / answer / trickle handling | engine.go:1466-1585, 424-562 |
| First publisher offer 20 ms after the join response (fast_publish); `hasPublish` is set when an offer goes out, not when a track is published | engine.go:510-519 |
| PCTransport: debounce, deferred offers, ICE restart, queued candidates | transport.go:147-503 |
| RTT from XR, the receiver-reference answers | rttfromxr.go |
| Codec preferences of the audio track | localparticipant.go:100-126 |
| Leave, Disconnect, Close | engine.go:355-389, 1626-1648, room.go:522-532 |

There is **no ping timer**: the SDK sends no ping and reads neither the ping interval nor the timeout. There is **no ICE-TCP**: pion's default network types are UDP4 and UDP6 (webrtc networktype.go:12-19) and it dials a passive TCP candidate only when a TCP type is set (ice agent.go:1314-1322). Checked with a listener on a routable address of the machine: the SDK's transport does not dial it, pion told to use TCP does (`tcp-passive` vectors), and ours does not.

Settings that differ from webrtc-rs' defaults on purpose: SRTP profiles AEAD_AES_128_GCM then AES128_CM_SHA1_80 with the server's preference; pion's own codec table (webrtc-rs' video payload types are others); DTLS flights repeat without a limit; every candidate line carries the bundle section's mid and ends with `ufrag <u> generation <n>` (webrtc peerconnection.go:1212-1215, ice agent.go:1468-1484).

**Dialing.** Go turns SYN retries off for loopback destinations on Windows (net/fd_windows.go:131-165); a refused port then fails at once, where a plain connect takes about 2 s. gohttp and lk/ws.rs do the same. Of several addresses the first one's error is reported (net/dial.go dialSerial, dialParallel); gohttp used to report the last.

**The signal socket** (`lk/ws.rs`) ends its writes as gorilla/websocket does. Close closes the socket under a write that is stuck, which then fails with `use of closed network connection` (conn.go:343-345). A control frame waits for a running write at most until its deadline of 1 s and then gives up with `websocket: write timeout`, and the connection stays good; one whose own write was cut makes every later write fail with `i/o timeout` (conn.go:415-481). Vectors: `tools/lk-stuck-write-vectors.go`, test `stuck_writes_end_like_gorillas`. The dialled connection has Go's default keep-alive, 15 s idle, 15 s apart, 9 probes (net.Dialer's zero value, client.go:436; test `the_connection_is_kept_alive_like_gos`, whose times can be read back on unix only).

**Tracks nobody reads.** The bot subscribes to the room (AutoSubscribe) and has no OnTrackSubscribed, so nobody reads the tracks. pion reads one packet of each, to learn its payload type (peerconnection.go:1666-1705, track_remote.go:214), and its interceptors count what is read. LiveKit therefore gets receiver reports whose highest sequence number never moves and which show no loss and no jitter. webrtc-rs counts what arrives. `lk/unread.rs`, behind the counting interceptors, lets the first packet of each SSRC through and drops the others; RTCP passes. Vectors: `tools/lk-unread-vectors.go` (pion's interceptor itself), tests `reports_of_an_unread_track_are_pions` and `the_interceptors_answer_a_received_track` (every other packet lost). The Go reference used to read the tracks, which hid this; it no longer does.

**Depth of JSON.** Text frames and every JSON body end at encoding/json's 10000 open containers without recursion (`gojson.rs`, `proto::scan_json`; `gojson-depth-vectors.go`, `contract/parity/json-depth.mjs`). What is done with a parsed value uses no stack per level either, in any build: `json-depth.md`.

**Leave.** LiveKit answers our Leave with its own. Go has no wait for it, but its connections take 2.5-4 ms to close before the socket does, the answer comes in about 2 ms, and the room then reports OnDisconnected ("bot disconnected"). Our connections close faster, so the engine keeps the socket for the answer until 4 ms after Close. Live, both versions together: reported 24 of 24 times in Rust, 22 of 24 in Go.

### Checks

Unit tests on vectors from the SDK itself (`tools/lk-engine-vectors.go`, `tests/lk_engine_go_vectors.txt`): 280 connection-manager lines (U9), 12 XR lines (U10), the offer rules (U11), three SDPs, the ClientHello gaps (the 30 s past webrtc-rs' own limit included).

The wiring, each against a peer in the test's own process and each seen to fail with the line it checks taken out:

- the engine against a scripted signal server with two real connections: the gate opens in Go's three steps and shuts on leave, PublishTrack sends the offer, frames arrive (`a_publication_opens_the_gate_step_by_step`); a refused section binds nothing (`a_refused_track_is_not_bound`); `a_refreshed_token_is_kept`; the 4 ms for the answer to our Leave (`the_answer_to_our_leave_is_read`);
- two connections: TWCC feedback, XR both ways and the RTT (`the_interceptors_answer_a_received_track`), both SRTP profiles and the server's preference (`srtp_profiles_are_gos`), ICE Disconnected and Failed at 10 and 15 s (`ice_gives_up_like_gos`), the candidate filter (`tcp_candidates_are_not_sent`), AddTrack on a closed connection, `InvalidStateError: connection closed` (`a_closed_connection_takes_no_track`, peerconnection.go:2482-2484), the cipher suites of the ClientHello (`dtls_flights_repeat_like_gos`).

Live, on livekit-server v1.9.12 and v1.13.11, `examples/lk-join.rs` (feature `dev-examples`, never shipped) against `tools/lk-join-ref.go`; the results are the same on both versions:

- Join returns once the subscriber is connected and before the publisher is, in both.
- First offer, answer and audio offer: codecs, their order, feedback, extmap ids and mids are equal. What differs is listed below.
- LiveKit's own record of the join (client info: sdk, version, protocol, os; options; grants) and ListParticipants, alone (27 fields) and with the track (57 fields): equal but for ids and times. The same signal requests in the same numbers; the same candidates.
- SRTP_AEAD_AES_128_GCM selected on both connections, from the DTLS handshake on the wire and from get_stats.
- RTCP on the wire: SR and RR 1 s apart, XR both ways 1 s apart, each with Go's sizes and counts.
- Receiver reports about a second participant's track, 16 s, one run per server and version: 17 reports in Go, 16 in Rust, in all four runs with one unchanging sequence number, fraction lost 0, lost 0, jitter 0.
- ClientHellos nobody answers: 100, 200, 400 ... 12800 ms apart in Go, within 35 ms of that in Rust (in-process, through a relay that drops DTLS).
- Signalling but no media path (all UDP of the LiveKit container dropped): `could not connect after timeout` after 10.0 s in both, after 2.0 s when the caller's context ends first; the same requests, and a Leave with UNKNOWN_REASON. Neither bot sent a TCP SYN to LiveKit's passive port.
- Failed joins, texts equal: refused port, `localhost`, reset, bad URL, no host, 500 / 404 / 503 with validate's answer, a server silent before the 101 (13.0 s in both), silent during validate (3.0 s), wrong secret, unknown key and garbage token (401). A server silent after the 101 leaves both waiting. A refused port takes 6-8 ms in Go and 7-27 ms in Rust.

Not run: several LiveKit regions. TURN and the live runs on Linux came with steps 13 to 15 ("The ways to LiveKit", "Linux" below). At that time the unit tests of `lk/`, `pipeline` and `gojson` were built and run in a Linux container without a network (rust:1.99.1-bookworm): 98 passed; `passive_tcp_is_not_dialled_like_go` needs a routable address and failed there for want of one. All targets compile there without a warning; clippy was not at hand.

### Differences for plan section 20

- Twice the STUN binding requests on the subscriber connection. The controlled rtc-ice agent answers every binding request of LiveKit with a request of its own (rtc-ice agent_selector.rs:630-633), besides its keep-alive every 2 s; pion does so only until a pair is selected (ice selection.go:507-515). The review counted 63 against Go's 32 in 53 s on v1.13.11, and 37 against 30 on the publisher connection. Each is a small packet that LiveKit answers; no setting turns them off.
- The ClientHello. The cipher suites have pion's order, but c02c and c030, its last two, are missing in rtc-dtls; so are four of pion's ten signature algorithms. The curves are P-256, X25519, P-384 where pion begins with X25519, and there is an SNI, `localhost`, where pion sends none. rtc-dtls has no settings for these. The handshake selects the same suite (c02b) and SRTP profile.
- `a=max-message-size` is 262144, pion's 1073741823. webrtc-rs clamps its setting to 262144 (rtc setting_engine.rs:319-325). The bot sends nothing on the data channels.
- `a=msid-semantic:WMS *` is missing while no track is there, and `a=cryptex` is missing from audio offers.
- The order of `a=extmap` and `a=msid` lines. pion's extmap order is a Go map's and changes from run to run.
- The session version in `o=` is random; pion's is the Unix time.
- The SR, RR and XR timers start with the first packet; pion's start with the connection. The interval is the same, the phase is not: up to one report fewer in ten seconds, and no empty receiver reports before the first packet.
- No RTT input for the NACK generator, and no RTT interceptor (webrtc-rs has neither). The bot's subscriber side only.
- The wait for the Leave answer is a fixed 4 ms where Go's window is however long its connections take to close (2.5-4 ms measured). It matters where `stopping` is not set before Disconnect (a failed join or track, music_bot_pipeline.go:60-81): there OnDisconnected starts StopAllForChannel and recoverDisconnectedBot. Both servers race the answer; the odds are close, not equal.
- A join takes 43-72 ms in Rust and 420-510 ms in Go, on this machine; more than half of Go's lies between the server's offer and its own answer.


## The publication (w13 step 8: lk/track.rs, lk/engine.rs, media.rs)

| Piece | Go |
| --- | --- |
| The track: codec `{audio/opus, 48000, 2}`, ids `TR_` / `ST_` and 12 characters, the encryptor | music_bot_pipeline.go:91-95, localtrack.go:112-160 |
| PublishTrack: sender, codec preferences, listener, AddTrackRequest (GCM, MICROPHONE, `music`, stereo, DTX off, RED on), the offer, 10 s for TrackPublishedResponse (`timed out publishing track`; no publisher: `peer connection not established`) | localparticipant.go:59-222 |
| Binding: when the applied answer accepts the track's own section | peerconnection.go:1399-1407, 1923-1934; rtpsender.go:301-375; localtrack.go:210-269 |
| New random sequence and timestamp for each binding; SSRC and payload type in every packet | localtrack.go:241-242, 446-447; track_local_static.go:202-203 |
| Unbound: a sample is no error and nothing goes out | before the first binding localtrack.go:404-409; after an unbind track_local_static.go:195-218 (no binding to write to) |
| Readiness: bound, room connected, publisher connected | music_bot_pipeline.go:689-700 |
| Leave: Leave request, Close, tracks closed | room.go:522-532, 784-786 |
| Play's answer to a failed connect | handlers/music.go:59-78, 212-236 |

webrtc-rs reports no binding, so the engine reads the applied answer: the section with the track's mid must be there, with a port and a receiving direction. An answer to the first offer, which has no track yet, binds nothing (unit test `the_tracks_section_of_an_answer_decides`).

The pump thread encrypts and packetizes under the bot lock, as Go does, and hands the packet over after the lock, through 8 slots to one writer task. A full channel blocks the pump thread, never the lock; leaving the room releases it (`leaving_releases_a_blocked_pump`).

**Vectors.** `tools/lk-bind-vectors.go` drives the SDK's own LocalTrack through unbound, bound, unbound, bound again (`bindings_match_go_local_track`). `tools/lk-connect-http-vectors.go` runs the real `MusicHandler.Play` on 14 connect errors (`connect_failures_answer_like_go`): a deadline is 504 `MUSIC_NETWORK`, access errors keep their status, everything else is 500 `failed to queue track`.

**Live**, livekit-server v1.9.12 and v1.13.11, the Go server and the Rust release build in turn, the real ffmpeg n8.1.4, five pairs on each version:

- *Payload.* A webrtc-rs listener records every packet; decrypted, they equal the packets of ffmpeg's own Ogg output for the same source, in order, to the last one, in all 20 runs. The listener subscribes to a track that is already running, so it starts at packet 0, 1 or 2 of 251, with either server.
- *On the wire*, between bot and LiveKit (2 pairs on v1.9.12, 5 on v1.13.11): 251 packets each, one SSRC, payload type 111, marker set, sequence +1, timestamp +960, no header extension; SRTP_AEAD_AES_128_GCM on both connections.
- *ListParticipants.* 55 fields on v1.9.12, 57 on v1.13.11, five pairs each: only ids, times and the participant's `version` differ. `version` counts LiveKit's updates and depends on how it batches them: 4 in most runs, 3 in one Go run, 5 in the slow Rust run below.
- *From Play to the first audio packet at the listener:*

| | v1.9.12 | v1.13.11 |
| --- | --- | --- |
| Go, answer to Play | 440-567 ms | 424-518 ms |
| Rust, answer to Play | 282-349 ms | 279-384 ms |
| Go, first packet | 1454-1565 ms, mean 1489 | 1445-1537 ms, mean 1487 |
| Rust, first packet | 1282-1333 ms, mean 1315 | 1276-1380 ms, mean 1337 |

About a second of it is, in both, the publisher's ICE: 1.03-1.04 s in Go and 1.02-1.03 s in Rust from checking to connected, by LiveKit's log of three pairs on v1.9.12. One earlier Rust run, outside the five, took 2816 ms: its Play was answered after 1691 ms, and every stage of it was slow, those before LiveKit was contacted too.

- `music-audio.mjs` with the stand-in ffmpeg: once on v1.9.12 and twice on v1.13.11, 1063 values each, equal but for Go's version runs at startup. An earlier pair on v1.9.12 differed in two rounded `elapsed_seconds` and one heard span, all from a slow Go run.
- `music-join.mjs` on both versions and `music.mjs`: identical.

- *LiveKit removes the bot in the middle of a song* (RoomService RemoveParticipant, one pair on each version): "bot disconnected", a new participant after 108-124 ms and its track again after 1.2 s (Rust) or 1.4 s (Go); the same five `music_bot_state` frames; the song starts over from the stored queue, in both.

LiveKit sends silence frames of its own to a subscriber while a published track carries nothing. Seen in two cases: a bot whose server was killed is still in the room (after either server), and once, in the slow Rust run, for 0.6 s between the publication and the first packet. Go was not seen in the second state.

### Differences for plan section 20

- A write error of the connection does not fail the track. Go's WriteSample returns it (`io: read/write on closed pipe` in the bind vectors) and the track ends with the Error record `pumpOggToTrack: WriteSample failed`, which reaches app_logs; here the packet is dropped and nothing is logged there. Go's side was shown with a fake writer only: with a real connection that was closed in five ways it never came (74,086 writes, "Write errors on the track" below).
- Up to 8 packets wait between the pump and the socket. A pause that falls between the write and the hand-over lets one packet out after Pause was answered (`pause_between_write_and_hand_off_lets_one_packet_out`).
- On Windows, the thread that copies a child's stderr stays while a grandchild holds the pipe. Go closes the pipe 5 s after the exit (WaitDelay, music_bot_pipeline.go:587-588), and so do we on unix (`a_held_stderr_pipe_is_given_up`). The error text and its time are Go's on both.
- The SSRC is drawn with the publication's sending half, not with the sender. Each publication has one sender, so nothing shows.

## The listener (w13 step 9: tools/music-audio)

The LiveKit Rust SDK listener on libwebrtc is gone. `subscriber.rs` now runs on webrtc-rs with the server's own files `src/music/lk/*`, compiled in by path (`lib.rs`), so signalling, join, key derivation and the frame format are those of this note and not a second copy. What `lk` names of its siblings is a real file too (`gohttp`, `gojson`, `msgextras/gourl.rs`, `music/ctx.rs`, `voice/wire.rs`; the last two were split out of `service.rs` and `livekit.rs` for this, unchanged) or a few lines of stand-in (logging, `%q`, the voice service).

- **It reads every packet.** The bot's `Unread` interceptor passes one packet of a track (lk/unread.rs); the listener puts a pass-through in the same slot, through the hook `connParams.Interceptors` stands for.
- **It never stretches.** Packets are decoded one after another in sequence order into 100 ms windows. A lost or undecryptable packet is concealed for its 20 ms; 250 ms without a packet is a stop, and from then on the windows are silent ones by the clock.
- **It writes the audio level itself** (`ssrc-audio-level`, RFC 6464) when it speaks: with the extension left out once, the server reported no speaker and `listenerReportedWhileItSpoke` was false.
- **A record per packet**: sequence and timestamp with their steps, marker, header extension ids, time of the socket read, the trailer (kid, the 12, IV not seen before), and the SHA-256 of the decrypted Opus packet. A packet that came before its key is recorded once the key is there. Frames LiveKit injects (`sif_trailer`; 0 to 4 a run were seen) are recorded as such and neither numbered nor heard.
- **Tests**: `tests/listener.rs`, on Go's own sealed frames (`tests/music_e2ee_go_vectors.txt`): the key slot by kid, a cleared slot, injected frames, the trailer, steps over the wraps, a repeated IV, the audio level's byte, reordering, a hole's length, a pause. Each was seen to fail with the line it guards broken.

**Old listener against new, Go server.** `music-audio.mjs` unchanged, stand-in ffmpeg. Old listener on v1.9.12, seven runs: six are byte-identical (39,054 bytes). One, taken while the server crate was being compiled, answered the first Play after 2,146 ms instead of 440 to 514, which turns `firstPlayAnswersWithinTwoSeconds` to false and two `elapsed_seconds` (1 to 2, 1 to 3). New listener on v1.9.12, four runs, byte-identical to each other; one more pair on v1.13.11. Against the old listener's output one field differs, on both versions:

| Field | Old | New | Why |
|---|---|---|---|
| `received.codec` | `minptime=10;stereo=1;useinbandfec=1` | `minptime=10;sprop-stereo=1;useinbandfec=1` | The old SDK joined with a single peer connection and wrote `stereo=1` into its own offer (livekit 0.10.0 rtc_engine/peer_transport.rs:385-428), so the field showed what the listener had asked for, whatever the bot sent. The new one has two connections, where the server offers, and shows the server's line for the bot's track: `sprop-stereo=1` is there because the bot published stereo. |

**What is left in the crate.** 236 locked crates, all but `opus2` 0.4.0 (MIT/Apache-2.0), `libopus_sys` 0.3.3 (MIT; it bundles libopus, BSD-3-Clause), `cmake` 0.1.58 and `pkg-config` 0.3.34 (both MIT/Apache-2.0) the server's own at the server's versions; every licence is permissive but the crate's own AGPL. C is compiled for libopus and for `ring`, which the server has too. No webrtc-sys, livekit, aws-lc-sys or openssl-sys (`cargo tree` for linux-gnu and windows-msvc). The licence gate's rules run on it refuse exactly one crate, `opus2`, which is on its list of names the server must not have.

## The packets (w13 step 9: contract/parity/music-packets.mjs)

`music-audio.mjs` now compares what a listener receives packet by packet with what ffmpeg wrote, for either server. The test's `ffmpeg.exe` logs every Ogg page before it passes it on (`tools/music-audio/pagelog.rs`); with `real-ffmpeg` it runs the real one behind it and passes its bytes on unchanged. Go hands each page to the track as one sample (music_bot_player.go, pumpOggToTrack; lk/ogg.rs and lk/pump.rs here).

| Check | What must hold | Go and Rust |
|---|---|---|
| P1 | The decrypted packets are the pages, in order, none missing, twice or changed; every run begins at its first page, a run nobody cut ends at its last. The run a join begins with may start at page 1 (the listener subscribes to a track that is running). Asked once in the first second of track A and once at the end; a failure stops the script. | both |
| P2 | A from 9 s: 150 packets, C: 300 (the real ffmpeg adds one more to each). None arrives between the pause's answer (+40 ms) and the resume. | equal |
| P3 | Sequence +1 and timestamp +960 over pause, seek, track change and rotation; one SSRC a publication; payload type 111; no header extension; marker clear. (LiveKit clears it for its subscribers; the bot's own packets carry it, see below.) | equal |
| P4 | Key index 0, 1, 2 as the epochs say (epoch % 256); frame = packet + 30; the 12; first byte in the clear and unchanged; no IV twice. | equal |
| P5 | Mean gap 20 ms +- 0.5 over the run, +- 1 in each track; at most 7 packets in 100 ms; the first packet within 40 ms of the resume's answer. | both |
| P6 | Payload bytes of the two uncut runs, with either ffmpeg. | equal |
| P7 | The track's `mid`, and of its codec entry mime type, mid, cid and layers, besides the fields compared before. | equal |

The plan's bounds for P5 were 6 packets in 100 ms and a mean within 0.5 ms in every track. Both were widened after runs failed them, Go's first. Six is what the schedule itself gives (a packet late by less than a frame, then five on time; music_bot_clock.go:43-48): at the bot's write neither server went above it, at the listener jitter adds one. Of 147 tracks heard from Go (21 runs) 8 had 7 packets and 2 a mean off by more than 0.5 ms; of 133 from Rust (19 runs) 2 had 7 and one 10, and one mean was off. Those were made while the machine was building. The Rust track with 10 (real ffmpeg, v1.9.12) had seven gaps over 40 ms in a row, and the one off the mean was 28 ms because the script was changed under that run; such a stall fails the check as it stands now, too. The pairs made last, with the script as committed, hold every bound of the table. `codecs[].fmtp` of P7 does not exist: LiveKit's SimulcastCodecInfo has no such field. The offer's fmtp is in `received`.

**Seen to fail**, with a Rust bot broken for the purpose and v1.9.12: one page not sent (P1: "packet 499 ... is page 93 of run 2"); a timestamp step of 961, and a packet written over by the next (P3: steps [961] and [960, 1920]); no pause gate (P2: `nonePaused` false, last packet 2,025 ms after the answer). `music-packets.test.mjs` has the rest.

**Read again by Go.** `tools/lk-packets-ref.go decrypt` opens the raw frames of a recorded run with the SDK's DecryptGCMAudioSample: in five runs (Go and Rust bot, stand-in and real ffmpeg, both LiveKit versions) all 5,481 hashes are the listener's, and the 12 frames it took for injected ones are. `ogghash` gives the pages of a stand-in stream (300) and of one of the real ffmpeg (301) with pion's oggreader: the hashes are those of the page log, in order.

**After the last listener left.** The voice service then drops the room's key (voice_e2ee.go:74-95), and until StopAllForChannel, a goroutine of its own, has the bot leave, a bot that still sends makes a new one with index 0 (voice_e2ee.go:45-53, music_bot_e2ee.go:31-48). One Rust run sent two such packets; Go's code has the same window, but the runs did not show one. What arrives after that moment is not compared.

**The 26.5 dB window.** After B1, one run of Rust on v1.13.11 had a 100 ms window of track D with 26.5 dB between the channels where the script asks 30. The listener did that, not the bot. libwebrtc's jitter buffer stretches time: that run inserted 12,134 samples and removed 1,737 with no packet lost. A splice takes one lag for both channels, and a whole number of periods of the left channel's 660 Hz is not one of the right's 880 Hz.

- The old listener again on v1.13.11, 20 whole runs a server (a 21st of Rust stopped on a failed DNS lookup, see below): the least of track D was 28.3 to 39.2 dB for Go (one run of 20 below 30) and 33.3 to 56.3 for Rust (none; one of its other tracks was below 30 once).
- The new listener, which plays the packets as they are: 51.7 to 62.2 dB for track D in every run of either server, with P1 saying that the packets are ffmpeg's.
- Offline (`tools/music-audio/tests/stretch.rs`): D's packets decoded after C's, at all five positions of the window among the packets, never below 51.7 dB; with one splice of 2, 4, 5, 7 or 8 periods of 660 Hz 33.7 to 35.5 dB, with 3, 6 or 9 (whole periods of 880 Hz too) above 53. Values below 30 were only seen live; they take more than the one clean splice modelled there.

**The pace.** Three runs a server and system, in turn, on a machine that was busy with other work, v1.9.12, stand-in ffmpeg. "Written" is the time right before the sample write (music_bot_clock.go:53; pump.rs), from a build of each server with that one line added; "at LiveKit" is the sniffer in LiveKit's network namespace; "received" is the listener's socket. Gaps inside a run of a track, without the pause, about 3,250 each:

| | mean | standard deviation | worst gap | gaps over 40 ms |
|---|---|---|---|---|
| Windows, written: Go / Rust | 20.00 / 20.03 ms | 1.03 / 1.06 ms | 34.4 / 57.2 ms | 0 / 2 |
| Windows, at LiveKit | 19.99 / 20.02 | 1.94 / 1.79 | 40.5 / 86.7 | 1 / 2 |
| Windows, received | 19.99 / 20.02 | 2.53 / 1.88 | 52.9 / 90.8 | 8 / 2 |
| Linux, written | 20.00 / 20.00 | 0.35 / 0.47 | 27.5 / 31.9 | 0 / 0 |
| Linux, at LiveKit | 19.99 / 19.99 | 0.84 / 0.68 | 37.3 / 30.3 | 0 / 0 |
| Linux, received | 19.99 / 19.99 | 0.87 / 0.74 | 37.4 / 31.8 | 0 / 0 |

On Linux the server, LiveKit and the listener share one network namespace, so "at LiveKit" is the bot's own socket. On Windows Docker's UDP proxy lies between. The two long gaps of Rust on Windows are one stall of 0.15 s in one run. A key rotation costs neither bot a late packet (19.5 to 20.7 ms around the first packet under the new key).

**On the wire to LiveKit**, both bots, both systems: marker set, payload type 111, no extension, sequence +1, timestamp +960 over a whole publication.

**Linux.** `MUSIC_AUDIO_CONTAINER` runs the server, the tools and the listener in a container (`harness.mjs`, `opts.container`). Built offline in rust:1.99.1-bookworm; that image has no cmake, so libopus was built from the crate's own sources with its Makefile.unix and given with `OPUS_LIB_DIR`. Three pairs on v1.9.12 and one on v1.13.11 with the stand-in ffmpeg: every check above holds and the output is equal, but for one value. That is the `elapsed_seconds` of the second queue frame, 1.40 to 1.42 with Go and 1.48 to 1.60 with Rust, which rounds to 1 or 2: a queued Play takes Rust 20 to 40 ms longer on Windows (100-120 ms against 80) and 40 to 100 ms longer on Linux. Part of it was that `metadata.rs` looked every 20 ms whether yt-dlp had ended; since step 15 it sees the end at once, as Go's Wait does. The rest was not looked for.

**Tools.** `sniff.py` (RTP headers, DTLS profiles, ICE-TCP; ports and interface are arguments) and `blackhole.py` (drops LiveKit's UDP) come from the gates; `music-packets.mjs <lines> <pages> [sniff [writes]]` does what their `compare.py` did, on a recorded run, and `lk-packets-ref.go` has their Go modes `decrypt` and `ogghash`.

### Differences for plan section 20

- On Windows a lookup that fails for the moment (GetAddrInfoW, WSATRY_AGAIN) is asked once more, as Go does (net/lookup_windows.go:127-133, dnsconfig_windows.go:16-17), since step 15: the URL guard, `gohttp`, Klipy and the LiveKit socket (`gohttp::resolve`; test `a_lookup_that_failed_for_the_moment_is_asked_once_more_on_windows`). Before that one of about 45 Rust runs lost a track to "DNS lookup failed" and none of about 55 of Go; that its error was WSATRY_AGAIN is likely, not shown. The database's lookups (`db.rs`, `pgconn.rs`) still ask once.
- A yt-dlp metadata run whose child process outlives it and holds its outputs: both servers give the pipes up 5 s after the exit or the kill (WaitDelay, music_bot_metadata.go:185, 354), in the search too, and go on with what was read (`outputs_held_after_the_exit_are_given_up`, `outputs_held_after_the_kill_are_given_up`). On Windows Rust's reading thread stays until the pipe closes.
- A queued Play is answered later in Rust, see "Linux" above.
- On Windows ffmpeg runs further ahead of the bot. Its pipe takes less in Go than in Rust: when A was cut by the seek the test's ffmpeg was 13 to 14 pages ahead of the bot with Go (about 5 KB) and 147 with Rust, which is as far as its own pace lets it. On Linux both are at 148. Nothing outside shows it: a seek, skip or stop throws the pages away.

## The key rotation (w13 step 10)

Go reads the key index for every frame (`EncryptFrame`: CurrentKeyIndex, then GetKey when it changed), under `bot.mu`, right before the packet is built. So:

- a frame carries the index the voice service has at that moment. The last frame under the old key and the first under the new are neighbours, 20 ms apart; there is no overlap and no frame is sent twice;
- a frame between the two reads of a rotation (the index says 2, GetKey already sees 3) fails: `write sample: frame encryption: get key for index 2: music room key index 2 is stale (current 3)`. It ends the song, with that text in `playTrack failed`. The cached key stays, and the next frame works;
- a frame that fails so uses neither a sequence number nor a timestamp, because Go encrypts before it packetizes (localtrack.go:405-560).

| Check | What it compares | Without the code |
| --- | --- | --- |
| `scripts_match_go`, script `encrypt-rotation`; `stale_race_text` | the stale race, from `tools/music-e2ee-vectors_test.go` | without the stale check, or without the new key, both fail |
| `rtp_write_matches_go_local_track`, case `encrypted` | the numbers after a failed encryption, from `tools/lk-pump-vectors.go` | packetizing first fails it |
| `music-audio.mjs`, P4 | live, below | a server that keeps its first key fails at the first rotation |

`music-audio.mjs` rotates twice, once while C plays. It has the listener clear the old slot, and asserts for every packet that its key index is its epoch, that the order is 0, 1, 2 without a return, that all decrypt and none is missing (P1), and now that no packet arrives under a cleared key (`underAClearedKey`; 40 ms are allowed for two packets already on their way). Go and Rust agree on v1.9.12 and v1.13.11: 0 in all four runs. The listener learns the new key by asking the server and sets it 12 to 24 ms after the first packet under it; the last packet under the old key arrives 28 to 35 ms before that one. The stale race itself did not happen live; it needs a rotation between two reads of one frame.

## The failure paths (w13 step 11)

`contract/parity/music-failures.mjs <server-exe> <port> <proxy port> tools connect room` runs 83 steps through a real server and a real LiveKit. The bot reaches LiveKit's signalling through `contract/parity/signal-proxy.mjs`, which logs the messages both ways and can hold, drop or add one; the media goes directly. Each step gives the HTTP answer, the WebSocket frames of a client, the app_logs records with all their metadata, and what the bot asked LiveKit for. LiveKit needs `room.enable_remote_unmute: true`; without it an unmute is answered 412.

### The tools (group `tools`)

`tools/music-audio/broken.rs` describes the video ids: `x`, who breaks (`y` yt-dlp, `f` ffmpeg), how, after how many seconds, and with which exit code. ffmpeg gets its instruction in the size field of the WAV header.

- Broken Ogg, on the first page and after 2 s: nothing at all, checksum, signature, version, type, the end inside the header, after the header, after the segment table, inside the payload. Two of these are no parse error in Go: an end after the header or after the segment table is EOF, a clean end of the song. The song fails only by the tools' exit codes (`yt-dlp exit: exit status 1`, broken pipe).
- The largest packet: 1170 bytes and the 30 of the encryption make the 1200 that pass; 1171 ends the song with `write sample: packetization payload size should not greater than 1200 bytes`.
- Exit codes 1, 2, 187, 255 and, on Windows, four NTSTATUS codes and -1; on Linux the signals KILL, SEGV, ABRT, TERM and PIPE, KILL with a child left behind that holds stderr, so that the 5 s of WaitDelay pass.
- Every kind of yt-dlp error line, 400 lines of stderr with bytes that are no UTF-8, no output for 45 s from either tool, three failures in a row (the bot gives up at the third and leaves).

### The connect (group `connect`, and `music-join.mjs`)

| Step (music_bot_pipeline.go) | Answer | Go | Rust |
| --- | --- | --- | --- |
| no LiveKit instance (:45) | 404 `livekit connect failed: livekit instance lookup: not found` | 0.11-0.13 s | 0.13-0.18 s |
| credentials that do not decrypt (:53) | 500; `api key decrypt: base64 decode: illegal base64 data at input byte 3` | 0.07-0.11 s | 0.09-0.10 s |
| access lost at check 1 (:73) | 403 `livekit connect failed: forbidden`; LiveKit is not dialled | 0.11-0.13 s | 0.10-0.11 s |
| refused port, wrong secret (:78) | 500 | 0.10-0.14 s | 0.09-0.13 s |
| a server that accepts and is silent (:78) | 504 `MUSIC_NETWORK` | 13.08-13.11 s | 13.13-13.14 s |
| media ports out of reach (:78) | 500 `could not connect after timeout` | 10.09-10.15 s | 10.08-10.15 s |
| access lost at check 2, 3 or 4 (:85, :102, :119) | 403; Leave is sent, no bot stays | 0.28-0.33 s | 0.15-0.17 s |
| the room closed between join and publication (:107) | 500 `publish track: InvalidStateError: connection closed` | 3.46-3.50 s, 3 of them the test's own | 3.47-3.54 s |
| the room closed while the publication waits (:107) | 500 `timed out publishing track` | 10.32-10.37 s | 10.15-10.16 s |
| the publication is never confirmed (:107) | 500 `timed out publishing track` | 10.36-10.37 s | 10.14-10.17 s |

The times are of one pair on each version. Nothing can happen on the wire between the instance's lookup and check 1, nor between checks 2 and 3. The script therefore counts in the database: views stand for `server_members` and `livekit_instances`, and the caller's membership is gone from the n-th read after the lookup on. Both servers make exactly one read for each check.

### The server's word on the bot's track (group `room`)

- *Mute.* LiveKit mutes or unmutes the bot's track: the SDK keeps the flag and tells nobody, and samples go on (room.go:1298-1307 looks for the publication and sets it). The bot asks for nothing in return.
- *The resync.* An update of the bot's own participant whose track flag differs from ours is answered with our flag, both ways (localparticipant.go, updateInfo).
- *TrackUnpublished* (room.go:1309-1314, localparticipant.go:675-705), provoked by taking `can_publish` from the bot while it plays. The track is taken from its sender and one offer follows (`recvonly`, no msid, no ssrc), 20 to 35 ms after the message. The bot stays in the room, active and without a track. Its gate is shut (`IsBound` is false), so the song stops where it is and fails as `stalled` 46 to 47 s later, with the queue going on to the next song, which stalls too, after another 49 s. Clients see `music_bot_error` with reason `stalled`. After Stop, Play makes a new bot that is heard again. The same in both servers.

Engine tests: `the_servers_word_on_our_track_matches_go` replays 21 steps the SDK went through against a fake signalling server (`tools/lk-room-vectors.go`); ten mutations of the engine fail it. The Rust build from before this step fails the group at the resync and plays on without a track after the revocation.

### Write errors on the track

`tools/lk-write-errors.go` writes with Go's LocalTrack while the connection goes away under it: our own Disconnect, the publisher closed under the room, UnpublishTrack, RemoveParticipant, DeleteRoom; with the bot's `ready` in front of every write and without it; a write every 20 ms and every 1 ms; ten rounds of each on both LiveKit versions. 74,086 writes, no error. pion takes the binding away before it closes the transport, and a track without a binding accepts a sample silently (localtrack.go:405-409). So "every error of the write itself is no error" (plan 10.4) is what Go's bot shows in these cases. The text `io: read/write on closed pipe` exists only for a transport that is closed while the track is still bound; the bind vectors reach it with a fake. The two errors a write can give, the encryption's and the size limit's, are errors in both servers.

In Rust a track without a sender and a closed track swallow their packets and release a waiting pump (`a_track_without_a_sender_swallows_packets`, `leaving_releases_a_blocked_pump`).

### What the runs found, fixed in this step

- The stall watchdog slept 5 s after every poll, so its polls drifted; a song that nobody could hear ended at the ninth poll (45 s) or the tenth (50 s) by chance. Go's ticker keeps its schedule: 50.1 s from the start. Now both (`the_stall_watchdog_polls_on_schedule`).
- A server without a LiveKit instance was a 500 `failed to queue track`; Go's chain holds ErrNotFound and answers 404 with the text.
- `crypto.Decrypt`'s texts had neither the offset of a base64 error nor `cipher: message authentication failed`. They reach app_logs from the music bot and from the LiveKit webhook. 1,356 refused inputs from Go (`tools/gocrypto-vectors.go`).
- stderr that is no UTF-8 was replaced before it was quoted; Go quotes the byte (`\xff`). The error line too (`tools/yt-error-line-vectors.go`).
- The reaper waited for both tools at once. Go waits for yt-dlp, with its stderr, and then for ffmpeg (music_bot_pipeline.go:655-658). When yt-dlp takes longer than the 3 s of grace, the grace's end cancels the context while ffmpeg, long finished, is not collected yet, and Go reports it as `ffmpeg exit: context canceled` (on Windows `exec: canceling Cmd: TerminateProcess: <access denied>`), with the pipes' 5 s counted from the cancel. The same for a tool that ended by itself before the watchdog fired. Now ported; `the_reaper_matches_go` replays 13 Linux and 4 Windows cases from `tools/reap-vectors.go`, texts and seconds.

### Results

2026-12-23, on the merged branch, Go against Rust: `tools` (59 steps, 145 app_logs records), `connect` (14 steps, 11 records) and `room` (10 steps, 6 records) on Windows against LiveKit v1.9.12 and v1.13.11, and `tools` in a Debian container against v1.13.11: no difference in any of the seven pairs. Not compared, and a difference (below): whether the bot's first offer falls before, after or together with the track's request. `tools` on Linux was not run against v1.9.12.

### Differences for plan section 20

The bot's first offer leaves 20 ms after the subscriber's answer. A track that is published before that offer is made is in it (inferred from the offers; the times were not measured without the proxy): the track's section is mid 0, the data channels' mid 1. In the `music-audio.mjs` runs of 2026-12-23 that was so in 4 of 7 Rust runs and in none of 7 of Go, whose track had an offer of its own and mid 1 every time. LiveKit takes both, and Go's own merged offer (after a full reconnect) has the same mids. The script reports the mid among its known differences.

Beyond that none new that shows. An offer falls 20 ms after what asks for it, and a refused bot leaves at about that time: before the offer or after it, in either server, so the script does not compare offers there.

## The recovery (w13 step 12: lk/engine.rs, lk/remotes.rs, lk/logs.rs)

What is ported, with its place in server-sdk-go v2.19.0:

- *The worker* (engine.go:841-924, constants :94-96). Ten tries, the n-th after 300 ms times n squared, 60 s at most. A failed resume becomes a full reconnect. Go's `reconnectCount = 0; continue` still runs the loop's increment, so what follows an escalation starts at 1: OnRestarting is not called then, and one try less is left. The sleep does not end with Close.
- *Resume* (engine.go:926-1029, signaltransport_websocket.go:111-161). The new socket is dialled with `reconnect=1&sid=` and the current token before the old one is closed; a first message that is no ReconnectResponse counts as resumed and is handled by the reader, a Leave fails the resume. Then an ICE restart of the publisher, the wait until connected, and SyncState (room.go:707-782): the subscriber's descriptions, the publication, the four data channels with their stream ids, the tracks without media (`lk/remotes.rs`). The connections still count as connected when the socket alone was lost, so a resume takes a few milliseconds.
- *Full reconnect* (engine.go:1031-1043). Leave, both connections closed, a new join with the current token. OnRestarted (room.go:1085-1108) publishes the track again while the join response is handled (localparticipant.go:562-593): same cid and encryptor, a new sid and a new SSRC.
- *Giving up* (engine.go:919-922) reports OnDisconnected(SIGNAL_CLOSE). A Leave with DISCONNECT during a recovery reports twice: once for the Leave, once when the worker ends. The bot is marked as stopping by then, so the second is only a log line.
- *Above the SDK* (music_bot_service.go, recoverDisconnectedBot): the bot comes back paused, and Resume plays the song from its start.

webrtc-rs alone:

- The task that drives a connection can end by itself, and nothing says so. The end of a data channel's events is taken for it, and a full reconnect is asked for. pion has no such task.
- A track belongs to one connection and carries its SSRC. `MusicTrack` therefore has a sending half for each publication; packets built for the one before are dropped.
- webrtc-rs' `log` records go where pion's go: the SDK's default logger is stdr on the standard logger, which pkg/logx writes to stderr as INFO with `via_stdlog=true`. Info, Warn and Error are written, Debug and Trace are not.

### Checks

| Check | What it compares |
| --- | --- |
| `the_recovery_worker_matches_go` | the worker's loop against 16 scripts run through the SDK's own (`tools/lk-engine-vectors.go recovery`), and one from the source alone (engine.go:878-884, where the SDK has no hook): every dial, the time before it, every callback |
| `connection_manager_matches_go` | the state machine, 280 cases |
| `a_dead_connection_is_replaced_and_the_track_published_again` | the driver's end while a song plays |
| `tracks_without_media_are_listed` | what SyncState says of the others' tracks |
| `music-failures.mjs`, group `recovery` | P11, below |
| `music-failures.mjs`, group `cycles` | thirty faults in one process |

Group `recovery` breaks the connection while a song plays and follows the packets a listener receives along ffmpeg's pages: none twice, none out of order, and the missing ones counted. The bot's UDP passes `signal-proxy.mjs`, which can drop it.

**Result**, 2026-12-23, Windows, Go against Rust on LiveKit v1.9.12 and v1.13.11, each server alone on its LiveKit (both use one room and one bot identity, so two servers on one LiveKit throw each other out). Fourteen steps, no difference on either version. Same dials, tokens, SyncState, media sections and mids, callbacks and frames.

The times are of the pair before the last one:

| Fault | Go: longest silence, ms | Rust |
| --- | --- | --- |
| socket cut, Leave RESUME, new token (resume) | 120-1061 | 60-263 |
| Leave RECONNECT, resume refused (full reconnect) | 1225-2258 | 1052-1112 |
| media cut for 3 s / 8 s | 3021-3040 / 8020-8040 | 3020-3040 / 8020 |
| media cut for 40 s | 47648, 47740 | 47627, 47457 |
| every dial refused: gives up after | 61249, 61327 | 61347, 61316 |
| LiveKit paused for 21 s: resumes from | 14.9 s, both back at 22 s | the same |

The redial schedule (ms after the cut, Go): 2, 7, 309, 1513, 4218, 9022, 16526, 27330, 42034, 61239.

Thirty faults in one process, resumes and full reconnects in turn (threads, handles, private MB):

| Server, LiveKit | Before | After 30, 20 s later | Bot gone |
| --- | --- | --- | --- |
| Go, v1.9.12 | 22, 335, 72.7 | 26, 399, 77.1 | 26, 370, 77.1 |
| Go, v1.13.11 | 22, 329, 72.6 | 27, 397, 78.3 | 27, 368, 78.3 |
| Rust, v1.9.12 | 43, 291, 12.1 | 41, 304, 13.0 | 37, 273, 11.7 |
| Rust, v1.13.11 | 43, 291, 11.8 | 41, 301, 13.0 | 37, 270, 10.8 |

No page was lost in these four runs, nor in 120 more faults of the Rust server and 60 of Go with a release build running beside them. Two earlier Rust runs, also beside builds, each missed one 20 ms page: one between the publications of `leaveAfterTheResume`, one inside a publication of `cycles`. Neither came back, and no Go run missed one. The one in `cycles` was the 52nd packet of its publication, which is about where the script starts the next fault, a resume. An ICE restart takes the selected pair away; until the gate has heard of it, a packet is dropped (rtc handler/ice.rs, `write`; pion returns ErrNoCandidatePairs, ice transport.go:175). The review measured it: with a server that keeps its connections, all of 40 resumes opened the gate for a moment (0.65 ms in the median, up to 11 ms) while the publisher had no path, and packets written then were lost (59 and 54 in two runs). The gate now shuts with the restart itself (`PcEvents::on_ice_restart`; test `an_ice_restart_shuts_the_gate_at_once`), and `cycles` compares the count of pages lost inside a publication. That the two lost pages went this way is still an inference: those runs did not record the sequence numbers.

### Differences for plan section 20

- The gate shuts up to 2 s sooner when the media is cut: 9.0 s after the cut, Go 11.0 s. Both ask every 2 s whether the peer was silent for 10 s. pion counts every packet (ice candidate_base.go:337); rtc 0.21.5 hands only STUN to its agent (rtc handler/ice.rs:182-233), and LiveKit's answers to it come every 2 s, its RTCP reports every second. The resume starts at 15 s in both.
- The recovery's own log lines are ours, not the SDK's (`INFO service.musicbot resuming connection... reconnect_count=0`). They are on stderr only, as Go's are.
- A song that waits behind a shut gate has 188 pages in ffmpeg's pipe on Windows, 13 in Go: the size of the pipe. Nothing is heard of it.
- A page can still be lost between two publications: one that waits in the writer's channel when the old publisher is closed is dropped (`lk/track.rs`, `start`), Go writes it to the socket under the bot's lock. It takes a writer or driver task that is held up for longer than the Leave and the socket's end. From reading, not reproduced.
- A subscriber whose driver task ends before the server has opened its data channels is noticed by nothing (`keep_channel` watches the channels). pion has no such task. A publisher or subscriber that stops during a join is replaced at the join's end.
- The end of the driver task, above.

## The ways to LiveKit (w13 step 13: contract/parity/music-ice.mjs, tools/ice-lab.sh)

`tools/ice-lab.sh` puts the bot's server and the listener into two Docker networks, with a LiveKit of its own in both. In the layouts `far` and `far-tcp` LiveKit's media address is one the bot cannot reach, so audio at the listener came through LiveKit's embedded TURN server; without a TURN server both bots fail to join (`noServers`), and LiveKit logs `"connectionType": "turn"` for the bot. Each way plays a song, resumes, joins again and stops, and counts 300 packets after each step. Where LiveKit's configuration cannot name a server, `signal-proxy.mjs` writes the join and reconnect answers.

Result, 2026-12-23, server and bot on Linux, LiveKit v1.13.11 with `use_ice_lite: true` as in `deploy/livekit.yaml` (`near` and `tcp` without), Go against Rust, one pair each on commit 7c2a92d9: no difference.

| Way | Go and Rust | Play answered, ms: Go / Rust |
| --- | --- | --- |
| LiveKit's own answer (`turn:<node ip>` UDP, out of reach, and `turns:<domain>:443`) | heard, by the relay | 2260 / 2329 |
| TURN over UDP | heard, by the relay | 2231 / 2330 |
| TURN over TCP | heard, by the relay | 2252 / 2305 |
| TURN over TLS, certificate of a CA that only the server process is given (`SSL_CERT_FILE`) | heard, by the relay | 2270 / 2322 |
| the same, only another CA trusted | refused (Rust logs `UnknownIssuer`): Play is 500 `could not connect after timeout` | 10111 / 10120 |
| the right CA, a name the certificate has not | refused (`certificate not valid for name`), the same 500 | 10095 / 10127 |
| no trust anchor at all | the server is not usable (Rust makes no attempt), the same 500 | 10111 / 10142 |
| no TURN server | 500, the same text | 10119 / 10155 |
| `force_relay`, media address in reach | heard, by the relay | 2238 / 2344 |
| `turns:...?transport=udp` beside a `turn:` that works | heard, by the other one | 2249 / 2313 |
| LiveKit with `rtc.force_tcp` | 500 `could not connect after timeout` | 10094 / 10141 |
| 5 % of the datagrams lost and 5 % overtaken, both ways, by a seeded generator, for 40 s | 95.1 / 95.2 % of the packets heard, all decrypted, no reconnect | |

After a resume the audio came back within 21 ms in these runs; in an earlier round it took up to 2.1 s over a relay, in both servers. After a full reconnect over a relay it came about 1.5 s after the publication in both.

Before that commit's lab changes, with the same server code: twelve minutes over the UDP relay, longer than an allocation (10 min) and a permission (5 min) live: 35,976 packets heard from Go and 35,975 from Rust, longest gap 67 and 86 ms, no reconnect; resume and full reconnect after it as above.

On LiveKit v1.9.12, one pair each: its own answer, TURN over UDP and TCP, no trust anchor, `force_relay` and the lossy path; no difference. (v1.13 relays to a private address only with `turn.allow_restricted_peer_cidrs`. The lab sets it; a LiveKit on private addresses behind its own TURN needs it for either bot.)

- **ICE-TCP.** The SDK leaves pion its default network types (transport.go:219), which are UDP4 and UDP6 (webrtc networktype.go:12-19), so pion dials no TCP candidate. Neither bot reaches a LiveKit that offers TCP alone. That is Go's limit, and it stays.
- **TLS** is checked against the system's roots, and nothing switches the check off. Without any root `turns:` is unavailable and said so on stderr ("the TLS root store holds no trust anchors"); the other servers are used. `Dockerfile.rust` installs `ca-certificates`.
- **`::` as a candidate.** In a container without IPv6 webrtc-rs offered LiveKit the address `::`. It is dropped now (`tcp_candidates_are_not_sent`). The engine tests need a network interface besides loopback since then: in a container with `--network none` nine of them fail, on an internal Docker network none.

### Differences for plan section 20

- **`turns:` over UDP (TURN over DTLS).** pion can, webrtc-rs cannot: it reports `UnsupportedServerUrl` for that server and goes on with the others. No LiveKit configuration names such a server: the embedded TURN gives `turn:...?transport=udp` and `turns:...:443?transport=tcp`, and `rtc.turn_servers` gives `turns` for the protocol `tls` over TCP (the format strings of the v1.13.11 binary; the config code itself was not at hand). A deployment would lose the bot's way in only with a LiveKit that answers with `turns:...?transport=udp` as its one reachable server. Not ported: the gathering is webrtc-rs' own (webrtc-0.21.5 peer_connection/driver.rs:3816), so it would take a patched crate.
- A resume that changes only the TURN credentials keeps the relay allocations in webrtc-rs; pion gathers anew with each ICE restart. From reading; nothing showed in the runs.
- webrtc-rs asks for one relay address per local UDP address, pion for one per server. A second allocation for the bot at the TURN server.

## The shutdown (w13 step 14: contract/parity/music-shutdown.mjs)

The script stops the server while a bot plays (Windows: Ctrl+Break and Ctrl+C by `ctrlrun.mjs`; Linux: SIGTERM and SIGINT) and a client is connected, and looks at the exit code, LiveKit's messages, the tools, the client's frames, the saved queue and what a new start restores.

| | Go | Rust |
| --- | --- | --- |
| exit code, time to the exit | 0; Windows 67-246 ms, Linux 240-309 ms | 0; Windows 74-84 ms, Linux 269-313 ms |
| Leave to LiveKit | one a bot, reason CLIENT_INITIATED, before the client's socket ends | the same |
| yt-dlp and ffmpeg at the exit (Linux) | none left | none left |
| frames | `music_bot_state` with the song back at the head of the queue, twice; nothing after it | the same |
| saved queue, state after the next start | the interrupted song first, `repeat` kept | the same |
| stopped while paused | the same as above | the same |
| stopped while the join waits for LiveKit's answer | 0, after 60 s: when LiveKit gives the participant up (JOIN_TIMEOUT) and closes the socket | the same |
| stopped while yt-dlp fetches the metadata | 0; Windows 55 ms, Linux 367 ms; yt-dlp killed, the Play answered 500 ("music extraction interrupted: context canceled" in the log) | the same; 62 ms, 307 ms |

**O1, a difference that was real and is fixed.** `stopAll` ends the context of every song at once and then stops the bots one after another. In Go a song whose bot's turn has not come has *failed* (`context canceled`): `playTrack failed`, `music playback failed`, one `music_bot_error` with reason `unknown`, and the play loop goes on to the next song. The Rust server took the end of the lifetime for the end of the song. It dropped the pipeline without waiting for the tools, logged nothing, and with `repeat all` put the interrupted song at the end of the saved queue as if it had been played. Now the song's token is a child of the lifetime's (`CancelToken::child`), and the pipeline is awaited (`the_end_of_the_music_lifetime_fails_the_song`).

With two bots Go's own queue moves on: the second bot can lose the interrupted song from its saved queue (`repeat off`, Go: 5 of 6 rounds on Windows, 6 of 6 on Linux; Rust: 2 and 6 of 6). How far it gets is a race in both servers; the script checks that every outcome is one that main.go's order allows. The first bot kept its queue in all rounds.

**A Go defect that is kept.** A LiveKit whose join answer does not come holds the stop of either server until the socket closes: 60 s in the runs, where LiveKit itself gave up. A server that neither answers nor closes would hold it without end (from reading). The context and its 10 s cover the dial; the first message is then read without either (server-sdk-go signaltransport_websocket.go:213, 237, 286).

Differences: `music playback failed` is on stderr too in Rust, in app_logs only in Go; a failed Play writes a second stderr line there (`ERROR handler.music ...`), as other music errors do, next to the one `server error` record that both have; on Windows one tool was still seen for a moment when the server had gone, in either server (the console event reaches the tools by themselves).

## Linux (w13 step 15)

Server, tools and listener built in rust:1.99.1-bookworm, offline, and run in a Debian container that shares LiveKit's network (`MUSIC_AUDIO_CONTAINER`; `signal-proxy.mjs` runs beside them, `MUSIC_PROXY_CONTROL`). LiveKit v1.13.11, stand-in ffmpeg, Go against Rust:

| Script | Result |
| --- | --- |
| `music-failures.mjs`, `tools` and `connect` | no difference |
| the same, `room` | no difference in three pairs with the script as it is now. In one Rust run before that, the `music_bot_state` frame of the next song was not seen in the step after the `stalled` error; the script could not tell late from lost, and the cause is not known. The other Rust runs had it |
| the same, `recovery` | no difference |
| the same, `cycles` | no difference |
| `music-audio.mjs` | two pairs, one line of 1,578 each: a rounded `elapsed_seconds` of a queue frame, 1 or 2 (1.74 and 1.42 s with Go, 1.46 and 1.66 with Rust), the known one |
| `music-shutdown.mjs` | no difference |

Three differences of the first runs on Linux were the scripts': equal app_logs records of one second are one row with a count, so `logs` counts by `occurrence_count` now; and `signal-proxy.mjs` held small messages back (Nagle, 40 ms), which delayed the answer to Go's offers and not to Rust's; and a step queued its second song without waiting for the first to start.

On Windows, `roomClosedBeforeThePublication` once took Go 10.1 s (`could not connect after timeout`) and Rust 3.8 s (`connection closed`). The script closed the room 1.2 s after the join, which is less than ICE's second round needs, so Go's transport was probably not up yet (from the times). It waits 2.2 s now, and two pairs of `connect` are equal.

First audio after the first Play's answer was 0.12 s twice with Go, 0.14 and 1.09 s with Rust. Both servers show both times elsewhere (a resume in an earlier round of the `near` layout: 1078, 60, 1020 ms with Go, 11, 1024, 1024 with Rust): whether the first ICE checks meet or the next round a second later does is chance (from the times, not from a trace).

Thirty faults in one process (threads, descriptors, anonymous MB): Go 20, 53, 18.4 before, 22, 51, 24.0 at 20 s after, 22, 29, 24.0 with the bot gone; Rust 38, 40, 7.7, then 36, 42, 11.8, then 34, 30, 11.8. No page was lost in either.

The unit tests at 7c2a92d9: 798 passed, none failed, in a container on an internal network (no way out).

## Binary size

Windows, `cargo build --release --offline`, `hichat-server.exe`:

| Build | Bytes |
|---|---|
| server/w7-music-audio 83104715 (LiveKit Rust SDK, libwebrtc webrtc-a545de4 linked statically, `crt-static`) | 51,464,704 |
| phase A, webrtc-rs crates in the lock but unused (reviews/music-phase-a) | 24,342,528 |
| phase2-contracts + phase A, libwebrtc removed, stub publisher | 24,672,256 |
| this branch, the webrtc-rs publisher wired (step 8) | 31,414,784 |

The 83104715 figure was built here from `git archive 83104715` with `LK_CUSTOM_WEBRTC` naming the local webrtc-a545de4 win-x64-release directory. With the publisher wired the binary is 20.0 MB (39 %) smaller than with libwebrtc; webrtc-rs adds 6.7 MB to the stub.

## The audio parity scripts

The results and measurements in this section and in "What the tests reach" are of the wave-7 publisher (LiveKit Rust SDK on libwebrtc, commit 83104715), except where they say w13. What the scripts do and compare is current; the results of the webrtc-rs publisher are in "The publication" above. The ffmpeg command line is compared now.


`contract/parity/music-audio.mjs <server-exe> <port> [real-ffmpeg]` runs one scenario against a server and a LiveKit of your own (it refuses a URL that is not on this machine). The tools it needs are the crate `tools/music-audio` (its own `Cargo.toml` and `Cargo.lock`; the server's build, tests and clippy need neither cmake nor libopus):

| Tool | Source | What it is |
|---|---|---|
| `yt-dlp.exe` | `tools/music-audio/yt-dlp.rs` | Answers the metadata, search and play command lines of both servers. A video id `t<SS>L<FFF>R<FFF>` is a track of SS seconds with one tone left and another right, plus a tone that changes every 100 ms and so tells the position. Ids starting with `fail` have metadata but no audio. |
| `ffmpeg.exe` | `tools/music-audio/ffmpeg.rs` | Logs every page it writes, and with `real-ffmpeg` is only that: the real one runs behind it. By itself it paces its input like `-re` and writes what the command line asks: raw PCM (Rust) or Ogg/Opus with libopus at 128 kbit/s, one 20 ms packet per page (Go). |
| `music-subscriber.exe` | `tools/music-audio/subscriber.rs` | A listener on webrtc-rs and the server's own signalling ("The listener" below). It joins with the token and passphrase the server gives a client, holds the passphrase only in the key slot the server named (slot 0 gets a wrong key unless it is the named one), and prints the participant, the track, the E2EE state, the room's active speakers, a record of every RTP packet and, per 100 ms, the level, the tone and the separation of each channel and the position. On request it publishes a short tone of its own. |

The script seeds a server with a voice channel, joins two users over the WebSocket, starts the listener with alice's voice token, lets the listener speak for 1.5 s (the room must report it as a speaker, or the next check would pass on a room that reports nobody) and then: plays A; queues B and a failing track; pauses at 3 s for 2 s; resumes; compares the position of the state route with the position heard; seeks to 9 s; lets A end (B starts); sets repeat to all; skips B (the failing track fails, the queue is empty, the bot stays); rotates the room key by kicking bob; plays C; rotates again while C plays; lets C repeat; turns repeat off; queues D and skips to it; stops (the bot leaves); plays E (the bot joins again); and has the last listener leave.

What it compares, beyond every HTTP answer, every `music_bot_state` / `music_bot_error` frame, the stored rows and every yt-dlp command line:

- the bot as `RoomService.ListParticipants` and the listener see it: identity `__music_bot__:<channel>`, name `MusicBot`, empty metadata and attributes, kind STANDARD, the permission block, and the track: name `music`, source MICROPHONE, type AUDIO, mime `audio/opus`, stereo true, disable_dtx true, disable_red false, encryption GCM, stream `camera`, audio features TF_STEREO and TF_NO_DTX, backup codec policy SIMULCAST, no simulcast;
- the active speakers over the whole run: the listener while it spoke, never the bot. A Rust build from before the level fix gave `botEverReported: true` here (measured on v1.13.11), Go `false`;
- what was heard, in order: A 0-3 s, A 3-5 s, A 9-12 s, B 0-3 s, C 0-6 s, C again from 0 until the skip reaches the listener (checked as 0.8 to 2.6 s, not rounded: it measures how fast Play and Skip are answered), D 0-2 s, E 0-2 s; 2 s of silence for the pause; the resume within 200 ms of where it paused; the seek on 9 s. A cut at a key rotation counts as one span only when the listener reported a missing key for the bot there and at most 0.3 s of the track is skipped; the decoder's fading concealment after the sender stopped (the position does not move, the level is more than 10 dB below the track) is not counted as sound;
- with tolerances: each channel 30 dB above the other everywhere; every track within 1 dB of the source's -11.4 dBFS and the median window within 0.5 dB (so the two servers are within 1 dB of each other); Play answered within 2 s and first audio within 2 s of the answer; Stop answered within 0.5 s and the bot gone from the room 250 ms after the answer; the bot gone 1 s after the last listener left;
- the app log records with their reason, video id and error text (`error` or `err`, process ids masked): `playTrack failed` for the seek and for the failing track with the `yt-dlp exit:` / `ffmpeg exit:` chain, `music playback failed`, `pumpOggToTrack: oggreader init failed`;
- E2EE: the listener decrypts both bots with the key in slot 0, then 1, then 2; the slots it was told to forget hold a wrong key;
- no packet lost at the receiver, which was offered `audio/opus 2ch minptime=10;sprop-stereo=1;useinbandfec=1`.

`contract/parity/music-join.mjs` runs against a LiveKit whose media ports are not published and which is ICE-lite, so the signalling answers and no transport connects: the first Play answers after lksdk's 10 s with 500 and the record "connectBotToRoom: livekit dial failed" with "could not connect after timeout"; the bot was in the room while it tried and is gone within a second of the answer; a second Play fails the same way. Then the signal join itself fails, once with a wrong API secret (the server's 401 and its text, through the validate request) and once against a port nobody listens on (the validate request's dial error with its URL). A Rust build from before the join bound answered after 15 s with "engine: connection error: wait_pc_connection timed out" (measured); a build whose validate request lacked the path's leading slash (`GET rtc/validate?...`) got LiveKit's "400 Bad Request" (found with a raw listener that printed both servers' requests).

**Result.** Run on 2026-12-22 on the merged branch, Go (port 9800) against Rust (9801), each against our own container `livekit/livekit-server` v1.9.12 (the version `docker-compose.yml` and CI pin) and v1.13.11: `music-audio.mjs` with the stand-in tools and with the real ffmpeg n8.1.4 (yt-dlp stays the stand-in because both servers accept only YouTube URLs), and `music-join.mjs`. All six pairs print the same JSON apart from `knownDifferences` (the ffmpeg command line, and Go's two version runs at startup). One stand-in pair on v1.9.12 differed once in the frame Seek itself sends (Go's frame showed the target, Rust's the old position); the rerun matched, and Go shows either, because Seek's broadcast and the play loop's `prepareSeekReplay` race in Go's code as in the port. The script now leaves that frame's position out of the comparison and prints it to stderr.

**Measured by hand** (stderr of those runs; not compared): Play answered after 0.33 to 0.51 s on both; first audio after the answer about 1.2 s with Go and 0.2 s (stand-in) or 0.8 to 0.9 s (real ffmpeg) with Rust; Stop answered after 14 to 21 ms (Go) and 23 to 103 ms (Rust), the bot gone from the room 2 to 20 ms later; the bot gone 62 to 64 ms after the last listener left on both; level per track with the real ffmpeg -11.4 to -11.8 dBFS on both; least separation inside a track 32 to 58 dB; at the receiver Go's real-ffmpeg stream measured about 230 kbit/s and Rust's about 100 to 130 kbit/s; the failed join answered after 10.08 to 10.19 s on both. A join against a refused port answers after about 0.1 s with Go and about 6 s with Rust on Windows: the Rust process makes three connects there (the SDK's WebSocket attempt, the SDK's own validate request, then Go's validate request through `gohttp`), and each refused connect to 127.0.0.1 takes about 2 s in the Rust process, while Go's takes milliseconds on the same machine. The cause was not measured; Linux was not run.

**Repeatability.** The compared JSON rounds times (`elapsed_seconds` to the second, what was heard to the second), and the scenario keeps its steps a few hundred milliseconds away from the rounding edges. On this machine, shared with other agents, a Go run was sometimes slow to answer (a first Play after 1.0 and 3.6 s once, against about 0.35 s otherwise), which moves rounded values; rerun a pair that differs only in such values.

**Raw numbers** go to stderr: the timeline in 100 ms steps, levels, separation, speaker updates, the receiver's counters, the app log records in full.

**Limits of the measurement.** A position is heard to 100 ms, so "no gap and no repeated frame" across a pause or a seek is shown to 200 ms, plus zero lost packets at the receiver; that each 20 ms frame is written exactly once follows from the code (a frame waits in the pause gate and is written after the resume), as in Go.

**What leaves the machine.** Both servers resolve `www.youtube.com` through the system resolver before a track plays (the URL guard, no override in either server). Nothing connects to YouTube: yt-dlp is the stand-in, and LiveKit is a container on 127.0.0.1. Without TURN or `rtc.stun_servers` in its configuration LiveKit names public STUN servers (Google's, Twilio's) and both bots ask them, which the runs before step 15's review did; the scripts now refuse such a LiveKit (`livekit-local.mjs`).

**The LiveKit container** (`hichat-musictest-livekit`, our own keys, dev mode, 127.0.0.1 only): `LIVEKIT_CONFIG` with `port: 17880`, `rtc: {tcp_port: 17881, udp_port: 17882, node_ip: 127.0.0.1, use_external_ip: false, stun_servers: ["127.0.0.1:17889"]}` (nobody listens there) and one key pair, published as `-p 127.0.0.1:17880:17880 -p 127.0.0.1:17881:17881 -p 127.0.0.1:17882:17882/udp`; for `music-join.mjs` only 17880 is published and `rtc.use_ice_lite: true` is added.

## What the tests reach, and what they do not

**Exercised:** everything in the scenarios above, on LiveKit v1.9.12 and v1.13.11; the database-only paths of `music.mjs`; the music routes with a caller in voice and a join that fails (`voice-gaps.mjs`); unit tests for the frame reader, the stderr tail, the exit texts, the key slot, the SDP rewrite (RED and the audio level), the track request, the Leave and join-response signals of the wrapper, the abandon of a join, the readiness gate, and the validate request and its texts.

**Not exercised:**

- **A browser client.** The listener is webrtc-rs (the LiveKit Rust SDK on libwebrtc until w13 step 9), not HiChat's client. It uses the same key derivation and frame format as livekit-client's E2EE worker, and it decrypts Go's frames and Rust's frames alike, but no browser was run.
- **Linux with the real ffmpeg**, and `music-join.mjs` there.
- **A room close against a LiveKit that has gone away**, the idle leave after 5 minutes. By reading only.
- **wss:// and LiveKit Cloud.** All runs used ws:// on this machine or in Docker networks on it. A relay between two real networks, with its delay and its NAT, was not at hand either.
- **Real yt-dlp.** Both servers accept only YouTube URLs and the tests may not reach YouTube.
- **Volume.** Neither server has a server-side volume; it is a client setting.

## Parity result

**w13 (this branch, 2026-12-22).** `music.mjs` (Go 18180, Rust 18181): identical, 14,604 bytes. `music-join.mjs`: identical on v1.9.12 (1,417 bytes) and v1.13.11 (1,418). `music-audio.mjs`: see "The publication". `startup.mjs` and `shutdown.mjs`: identical, 5,931 and 10,879 bytes.

**After the review of the join and the publication (2026-12-22).** `music.mjs` (14,604 bytes), `music-join.mjs` on both versions and `json-depth.mjs`: identical. `music-audio.mjs` on v1.9.12 and v1.13.11, with the stand-in and with the real ffmpeg n8.1.4: equal but for Go's version runs at startup, except that the first stand-in run of Rust on v1.13.11 reported `everyTrackInStereo: false`: the lowest 100 ms window of track D had 26.5 dB between the channels where the script asks 30 (no packet lost; the lowest of that track was 34.8 to 39.6 dB in the other stand-in runs looked at, of either server). Five further pairs there were equal. The cause is the old listener's time stretch: see "The packets".

**`git grep -i 'libwebrtc\|webrtc-sys\|LK_CUSTOM_WEBRTC\|crt-static'`** still finds:

- parity notes: this file (the wave-7 history), `w12-linux.md`, `w13-lk-deps.md`;
- the licence gate's forbidden names (`tools/licence-gate.mjs`), and the comment of its CI step and the README text about it;
- `migration/` (the Flutter client's libwebrtc.dll evidence; not the server).

**Wave 2.**

`music.mjs` on Go (9230) and Rust (9231) gives identical output.

**Setup.**

- Stub `yt-dlp`, `ffmpeg` and `deno` that exit 1 come first on PATH. `LIVEKIT_URL` is empty. No real network is used, and 127.0.0.1:7880 is never contacted.
- The database is seeded with paused sessions, heads and a retired requester. Then the server restarts.

**Checks.**

- State:
  - null before the restart;
  - the restored queue with the "Deleted User" tombstone;
  - a head-only channel;
  - a head plus a queue;
  - a `null` queue row;
  - a text channel, a missing channel, a channel in another server, an outsider and the owner.
- Play validation (including a `null` body), then the limiter. Search's and Play's 429 texts are both compared, and so is Retry-After.
- Search refusals.
- Every protocol 2 metadata rule:
  - partial metadata gives 428;
  - syntax and type errors, a trailing value, an array, a negative or fractional revision, and a body over 64 KiB each give 400;
  - DELETE with a query revision.
- The legacy validation messages of every route, followed by the voice 403.
- An adopted channel refuses legacy calls with 428.
- Legacy Stop: without ManageChannels, on a stored session, on a `null` row, and a second time.
- Protocol 2 Stop:
  - bad UUIDs and `expected_revision` at MaxInt64 give 400;
  - a wrong session, a wrong revision or a stale session gives 409;
  - no head gives 428;
  - without ManageChannels gives 403;
  - the success rotates the session;
  - an exact replay (also with other whitespace and key order) returns the stored result;
  - the same request id with another payload gives 409;
  - a different actor gets 409.
- The stored receipts (the request hash is checked against sha256 of Go's canonical JSON), the heads and the sessions.
- State after a second restart, every table count, and the music-worker socket paths when no token is set.

**Other scripts run** against both servers (wave 2):

- `account.mjs`, `lifecycle.mjs`, `startup.mjs`, `admin.mjs`, `groups.mjs`, `messages.mjs` and `messages-extras.mjs`: identical.
- `path-ids.mjs`: all 84 music entries are identical. Four entries differ, none of them music: three group-DM message routes and one feedback reply. In two, Go answers 429 "too many messages" and Rust answers 500. The other two are the Windows 31/30-second cooldown. This change touches neither route nor their limiters.
- `dms.mjs`: one difference at the time, the multipart DM send that then answered 501. It is ported (`multipart-sends.md`).
- `export.mjs`: one difference at the time, the `attachments_status` of an export with attachments. The archive worker is ported (`w2-misc.md`).

None of these differences came from this change.

## Differences

- **Write timeout.** Go raises the per-response write deadline to 45 s for Play and 25 s for Search, over its global 15 s WriteTimeout. The Rust server has no write timeout, so there is nothing to raise and the behavior is the same.
- **Remote yt-dlp executor.** The differences that remain are listed under "Remote yt-dlp executor and network probe".
- **`AnonymizeMusicRequester`.** Called now on account deletion and on application removal, with Go's two five-second limits on the publication (`w8-admin.md`). The limit of the audience broadcast is inside `broadcast_audience`, as in Go, so it holds for every caller, and a broadcast cut off after it reached a listener counts as published. The live-bot branch is covered by a unit test; no parity script deletes an account while a bot plays.
- **`started_at`.** Written with the local offset, as Go's `time.Now()` marshals (the audio script compares its form).
- **LiveKit Cloud regions.** Both SDKs ask a `*.livekit.cloud` host for its regions; not run.
- **Music audio.** Listed under "Differences for plan section 20" of the join and of the publication.
- **A request that goes away while the bot joins.** Go cancels the join; Rust finishes it (every handler runs to its end, `web::detached`, web.rs:674; the accepted difference of `w6-conn.md`). HTTP calls carry a context with no deadline (`CallerCtx::default()`); only StopAll and reconnect recovery's 12 s end a join early, as in Go.
- **Reconnect recovery's 12 s.** Go's context bounds every step of restore, the database calls too (music_bot_service.go:1060-1084, 1201-1206, music_control_repository.go:110-120). Rust's reaches the join, waitReady, the re-checks and the read of the control head, with Go's texts (`read music control head: context deadline exceeded`, or `...: timeout: context deadline exceeded` when the query was running). The database cuts a running query through Postgres' cancel request, as pgx does.
- **A panic inside the connect.** Go abandons the bot and re-panics into the HTTP recover middleware (music_bot_service.go:1316-1328); Rust abandons the bot the same way and returns `livekit connect failed: livekit connect panic: <value>` as an internal error.
- **Tool check at startup.** Go runs `yt-dlp --version` and `ffmpeg -version`; Rust looks both up on PATH. Log only.
- **Permission cache.** Permissions are read uncached (`servers::overrides::resolve_channel`). Go's `requirePerm` reads through the 30 s cache, which every permission write through the API invalidates. The results are the same, except that a change made outside the API (raw SQL) shows at once in Rust and within 30 s in Go.
- **Logs.** The stderr lines are not in slog's format. The `service.musicbot` records reach `app_logs` with Go's messages and keys (`logging.md`).

## Remote yt-dlp executor and network probe

**Who runs what.** With `HICHAT_MUSIC_WORKER_TOKEN` the server spawns `hichat-media-exec` where it otherwise spawns yt-dlp. That helper sends the job over a private Unix socket to the server's broker, and the broker passes it to `music-worker` over the worker's own outbound WebSockets.

| Go | Rust |
|---|---|
| `music_worker_bridge.go`, `musicworker/broker.go`, `api.go` | in the server: `src/music/worker/{mod,broker,private}.rs`; the WebSocket framing is `lk/ws.rs` in the server's role |
| `services/music_worker_lifecycle.go` | in the server: ported before (`src/music/{ctx,service}.rs`) |
| `music_network_probe.go` and its `.py` | in the server: `src/music/probe.rs`, with the same script (a test holds the two equal) |
| `cmd/hichat-media-exec` (`music_worker_executor.go`, `musicworker/client.go`) | stays the Go program, as `Dockerfile.rust` ships it |
| `cmd/music-worker` (`music_worker_{runner,cookies,process_*}.go`, `musicworker/worker.go`) | stays the Go program; it runs on another host, and the cookies never reach the server |

**Compared.** `contract/parity/music-worker.mjs` runs both servers with the real Go helpers and a stand-in yt-dlp: refusals of both routes, frames as they are cut, results and codes, limits, close codes, both slots, a lost caller, a lost control connection, the 10 s without a collector, the 15 s keepalive and ping, a search over HTTP through all four programs, shutdown, the four startup errors, no token, the log records, and that neither token nor cookie shows anywhere. The outputs are identical. The rules of Go's `musicworker` tests are in `src/music/worker/tests.rs`.

**On Linux, by hand** (2026-12-24, Debian 12 containers on an internal network, LiveKit v1.13.11; not a committed script): the real `music-worker` and `hichat-media-exec` with a stand-in yt-dlp, ffmpeg and python3, Go against Rust. Audio from the start and from 30 s, metadata, and a whole Play over HTTP until 1,000,000 bytes had reached ffmpeg unchanged; the yt-dlp command lines; the modes of the socket and its directory (0600, 0700); SIGTERM; the log lines of the probe for a fixed report. The outputs are identical but for the socket variable, which ffmpeg inherits from Go only (below). In both servers ffmpeg and python3 inherit `HICHAT_MUSIC_WORKER_TOKEN`: Go never removes it. The probe script itself asks the network and was not run.

**Differences.**

- The private socket has one client, `hichat-media-exec`, which sends one request with a Content-Length on each connection. The Rust side therefore closes after every answer, refuses a chunked request body with 400 and sends no Date header.
- A job cancelled before its first byte answers 502 `network`; Go's write deadline often breaks that connection instead. The helper reports `network` for both.
- gorilla refuses a client that sends frames before it has the 101; here they are read afterwards. A result message whose `request` field has the wrong type is taken as a result. The Go worker does neither.
- The socket's path is given to the two yt-dlp spawns only. Go puts it in its own environment, so ffmpeg inherits it too.
- The probe's script asks the network, so no test runs it: its runs are tested with a shell in Python's place.

## HUB / VOICE spots

The music audience is voice participants only (`broadcastMusicAudience`). The frames `music_bot_state` and `music_bot_error` go out through `crate::hub::publish::to_users` to each participant who is still a member with View rights. Before the voice port the list was always empty. Now `music::LiveVoice` reads the voice module, and `voice-gaps.mjs` compares the frames the voice audience receives. The three former `// VOICE:` spots are wired:

- `src/music/service.rs`, `broadcast_audience`: GetChannelParticipants.
- `src/music/handlers.rs`, `require_perm`: GetUserVoiceChannelID.
- `src/music/handlers.rs`, `access_context`: GetUserVoiceState (the voice binding of the re-check).

## What stays 501

Nothing: all 14 music routes are registered. The two music-worker WS paths are routed, as in Go, only when the worker token is set.
