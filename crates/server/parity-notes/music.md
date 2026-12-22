# Music bot (wave 2; audio in wave 7)

Module: `crates/server/src/music/` (`mod.rs`, `handlers.rs`, `service.rs`, `repo.rs`, `metadata.rs`, and for the audio `livekit_media.rs`, `pipeline.rs`, `signal.rs`).
Parity scripts: `contract/parity/music.mjs` (routes and stored state), `contract/parity/music-audio.mjs` (the audio, end to end), `contract/parity/music-join.mjs` (joins that fail).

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

## The media connection (wave 7)

`MusicMedia` / `MediaRoom` (`music/mod.rs`) are implemented by `music/livekit_media.rs`, `music/pipeline.rs` and `music/signal.rs`. `NoMedia` is gone.

**Design.** Go forwards Opus that ffmpeg encoded (yt-dlp, ffmpeg `-c:a libopus -b:a 128k -application audio`, Ogg pages, one E2EE frame per packet, a pion track). The LiveKit Rust SDK (livekit 0.10.0 on a prebuilt libwebrtc) cannot publish encoded Opus, so:

- ffmpeg decodes to PCM (`-ac 2 -ar 48000 -c:a pcm_s16le -f s16le`), 20 ms frames;
- libwebrtc encodes Opus once: stereo, 128 kbit/s maximum, the `audio` application (libwebrtc picks it for two channels), no DTX, no RED, no audio processing (echo cancellation, noise suppression and gain control are off on the source);
- the SDK's frame cryptor encrypts each Opus frame with the room key.

Audio is encoded once in both servers. Nothing decodes and re-encodes Opus.

**The connect steps** are `connectBotToRoom`'s, in its order and with its error texts and log lines: the room key before the instance lookup, the instance, the decrypted credentials, a 24 h token (roomJoin, canPublish, canSubscribe, no data), the access re-check between the steps, one join attempt, the track, "bot stopped while dialing".

**The join** (`livekit_media.rs` `connect`; lksdk is server-sdk-go v2.19.0, `engine.go:288-334`, called from `music_bot_pipeline.go:78`):

- Two peer connections on `/rtc`, as lksdk without `WithSinglePeerConnection` (`options.single_peer_connection = false`; the Rust SDK's default is one connection on `/rtc/v1`). LiveKit's log shows `UseSinglePeerConnection: false` for both bots on v1.9.12 and on v1.13.11.
- One bound of 10 s for the signal join and the transports together (`WithConnectTimeout`). The SDK alone bounds only the WebSocket connect, then 5 s for the join response and 15 s for ICE.
- At the bound with the join response received: "could not connect after timeout" (ErrConnectionTimeout), and the join is ended as `cleanupConnection` ends it, a Leave with reason UNKNOWN and the socket closed (`signal::Link::abandon`). Whatever the SDK still produces afterwards is closed.
- The signal join fails, or runs out of time, before a join response: lksdk asks `<url>/rtc/validate?version=2.19.0&protocol=17&&auto_subscribe=1&sdk=go&os=<GOOS>` with the token (3 s, `http.DefaultClient`) and reports that: the request's own error (`Get "<url>": dial tcp ...`), `unauthorized: ` plus the server's text, `not found`, `unavailable: ` plus the text, the text alone, or "could not establish signal connection" when the server accepts the token. Rust sends the same request through the net/http port (`gohttp`) and builds the same texts (`signal_join_failed`; unit tests `validate_url_like_lksdk`, `validate_texts_like_lksdk`).
- The SDK gives up after the join response but before the bound (for reasons of its own): lksdk would still be waiting for the transports, so Rust waits for the bound and reports ErrConnectionTimeout.
- Each failure is logged as "connectBotToRoom: livekit dial failed" with `url` and `err`, and Play answers 500 "failed to queue track", as in Go.

**Leaving** (`Room.Disconnect`, room.go:524-532 and engine.go:355-375): lksdk writes the Leave and returns; its transports close in a goroutine. Rust's `leave` returns once the Leave request has been written on the bot's signalling socket (`signal::Link::left`); the SDK's own `Room::close` runs in a task of its own, bounded by 5 s (a WARN line when it hits the bound), so neither Stop nor StopAll waits on it under the channel's locks. Not run: a close against a LiveKit that has gone away.

**`OnDisconnected`** runs when the server ends the session or a reconnect gives up (room.go:1063-1069, reached from engine.go:922 and 1638), never for the bot's own leave. The Rust SDK reports its own close as `Disconnected { reason: ClientInitiated }`; `watch` ignores that and any Disconnected after `closing` is set. After a publish that fails, Go calls `room.Disconnect()` (no callback) and Rust has not started watching yet (no callback).

**The readiness gate** (playTrack's `ready`, music_bot_pipeline.go:691-699): Go checks for every sample that the track is bound and that the room and the publisher peer connection are connected; a sample is held, and elapsed does not advance, while they are not. The SDK shows neither, so Rust reads the statistics of the track's sender every 50 ms (libwebrtc recomputes them at most every 50 ms): an outbound RTP stream (bound) and a transport whose ICE state is connected or completed and whose DTLS state is connected. An ICE path that is lost is "disconnected" at once while DTLS stays connected. Unit test `the_gate_follows_the_ice_state`; no script cuts a connection.

**The play pipeline** is `playTrack` / `pumpOggToTrack`: ffmpeg is started first and reads yt-dlp's stdout through an OS pipe, both stderr tails are kept (8 KiB, 2 KiB in the log), a cancel kills both, the 45 s stall watchdog (a pause counts as progress), the exit texts (os.ProcessState: the code in decimal, a Windows NTSTATUS in hexadecimal, a signal by its Linux name; unit tests `exit_texts_like_go`, `signal_names_are_linuxs`, `a_real_childs_exit_text`; the `cfg(unix)` half has never been compiled here), the yt-dlp `ERROR:` line in front of the cause, "oggreader init: EOF" for a tool that produced nothing, and the clock of `PlaybackCtl::write_sample` (pause gate, 20 ms pacing, StartedAt on the first frame, Elapsed). A panic inside one track is logged ("playTrack panic recovered") and counted as a failure of reason unknown, as `safePlay` does.

**E2EE.** The key provider is set up as the clients' (PBKDF2, salt `LKFrameEncryptionKey`, ratchet window 0, key ring 256). The room's passphrase goes into slot `epoch % 256`, and the track's frame cryptor is pointed at that slot before every frame, so a rotation (kick, move, leave) takes effect on the next frame as in Go, where the key is read per frame.

**The signalling wrapper** (`music/signal.rs`). The SDK's `AddTrackRequest` for an audio track says mono, and in an encrypted room "no RED"; it has no option for either. Measured with the unchanged SDK: the server's answer carried no `stereo=1`, libwebrtc mixed both channels into one, and the listener heard the same sum in both ears (0 dB separation). The SDK takes its signalling WebSocket from a client the host may provide (`livekit_net::set_ws_client`); ours hands every connection to the SDK's own client and changes what goes out:

- an audio `AddTrackRequest` gets `stereo = true` and `disable_red = false`, which is Go's request;
- an SDP offer loses RED from the audio sections that send, so the bot sends plain Opus as Go's does (with RED the server could not read the encrypted frames);
- the same sections lose the `ssrc-audio-level` header extension. libwebrtc measures the level of what it encodes and writes it into every packet, and LiveKit makes a participant whose level is above its threshold an active speaker. Go's bot writes no level (`WriteSample(sample, nil)`; localtrack.go:358 sets the extension only for `opts.AudioLevel`), so it is never a speaker; otherwise a client that counts speakers (useSpeakingDetection, useVoiceActivityReporter) would keep every listener from going AFK while music plays. An extension the offer does not name is not in the answer, and libwebrtc sends only what was negotiated.

The wrapper also tells the media layer when the bot's Leave has been written and whether the join response arrived. With it the `TrackInfo` the room reports is Go's, field for field, and the room never reports the bot as speaking.

**A request that goes away.** Go passes the request context to the join (`JoinWithContextAndToken(ctx, ...)`, music_bot_pipeline.go:78): a client that leaves while the bot dials cancels it, the bot is abandoned (music_bot_service.go:1298-1299) and leaves the room. Every Rust handler runs to its end in its own task (`web::detached`, web.rs:674; `w6-conn.md`), so the join finishes and the track plays: the state Go reaches when the client leaves a moment later. The former `Dialing` guard, which abandoned the bot when the request future was dropped, is gone, because the future is no longer dropped. The same detach closes the two windows a review found (an enqueue dropped between `loop_running = true` and the launch of the play loop; a Stop dropped during the room's close). This is the accepted difference of `w6-conn.md`.

**Shutdown.** Go stops every bot first when SIGINT or SIGTERM arrives (`svcs.MusicBot.StopAll()`, main.go:496, before the HTTP drain): the playing track and the queue are saved as a paused session, the bot leaves the room, and the last `music_bot_state` goes out. Here Rust calls `stop_all()` only after `axum::serve` has returned (main.rs:501). The shutdown block of main.rs belongs to the shutdown port (another branch); what music needs from it is `music.service.stop_all()` as the first step on either signal, before the HTTP drain.

## libwebrtc: where it comes from, what is in it

`libwebrtc.sha256` holds the tag (webrtc-a545de4, the one webrtc-sys-build 0.3.21 names) and the SHA-256 of the Windows and the Linux archive. `tools/fetch-libwebrtc.mjs` downloads an archive, checks it, unpacks it and prints the directory for `LK_CUSTOM_WEBRTC`; CI runs it and exports the variable, so webrtc-sys' build script never downloads by itself (its own download has no check and is not stopped by `--offline`). `contract/with-rust-server.mjs` refuses to build without the variable. The script was run on Windows only; its CI step has not run.

`LICENSE-MUSIC-AUDIO` says what both archives contain: an LGPL 2.1-or-later FFmpeg with H.264, AAC and MP3 decoders, the OpenH264 encoder, and the permissive rest, all linked statically into the server binary. What that means for the AGPL distribution and for the commercial licence, and which option to take, is the owner's decision; `COMMERCIAL-LICENSE.md` and `LICENSE` are unchanged.

## The audio parity scripts

`contract/parity/music-audio.mjs <server-exe> <port> [real-ffmpeg]` runs one scenario against a server and a LiveKit of your own (it refuses a URL that is not on this machine). The tools it needs are the crate `tools/music-audio` (its own `Cargo.toml` and `Cargo.lock`; the server's build, tests and clippy need neither cmake nor libopus):

| Tool | Source | What it is |
|---|---|---|
| `yt-dlp.exe` | `tools/music-audio/yt-dlp.rs` | Answers the metadata, search and play command lines of both servers. A video id `t<SS>L<FFF>R<FFF>` is a track of SS seconds with one tone left and another right, plus a tone that changes every 100 ms and so tells the position. Ids starting with `fail` have metadata but no audio. |
| `ffmpeg.exe` | `tools/music-audio/ffmpeg.rs` | Paces its input like `-re` and writes what the command line asks: raw PCM (Rust) or Ogg/Opus with libopus at 128 kbit/s, one 20 ms packet per page (Go). |
| `music-subscriber.exe` | `tools/music-audio/subscriber.rs` | A listener on the LiveKit Rust SDK. It joins with the token and passphrase the server gives a client, holds the passphrase only in the key slot the server named (slot 0 gets a wrong key unless it is the named one), and prints the participant, the track, the E2EE state, the room's active speakers and, per 100 ms, the level, the tone and the separation of each channel and the position. On request it publishes a short tone of its own. |

The script seeds a server with a voice channel, joins two users over the WebSocket, starts the listener with alice's voice token, lets the listener speak for 1.5 s (the room must report it as a speaker, or the next check would pass on a room that reports nobody) and then: plays A; queues B and a failing track; pauses at 3 s for 2 s; resumes; compares the position of the state route with the position heard; seeks to 9 s; lets A end (B starts); sets repeat to all; skips B (the failing track fails, the queue is empty, the bot stays); rotates the room key by kicking bob; plays C; rotates again while C plays; lets C repeat; turns repeat off; queues D and skips to it; stops (the bot leaves); plays E (the bot joins again); and has the last listener leave.

What it compares, beyond every HTTP answer, every `music_bot_state` / `music_bot_error` frame, the stored rows and every yt-dlp command line:

- the bot as `RoomService.ListParticipants` and the listener see it: identity `__music_bot__:<channel>`, name `MusicBot`, empty metadata and attributes, kind STANDARD, the permission block, and the track: name `music`, source MICROPHONE, type AUDIO, mime `audio/opus`, stereo true, disable_dtx true, disable_red false, encryption GCM, stream `camera`, audio features TF_STEREO and TF_NO_DTX, backup codec policy SIMULCAST, no simulcast;
- the active speakers over the whole run: the listener while it spoke, never the bot. A Rust build from before the level fix gave `botEverReported: true` here (measured on v1.13.11), Go `false`;
- what was heard, in order: A 0-3 s, A 3-5 s, A 9-12 s, B 0-3 s, C 0-6 s, C again from 0 until the skip reaches the listener (checked as 0.8 to 2.6 s, not rounded: it measures how fast Play and Skip are answered), D 0-2 s, E 0-2 s; 2 s of silence for the pause; the resume within 200 ms of where it paused; the seek on 9 s. A cut at a key rotation counts as one span only when the listener reported a missing key for the bot there and at most 0.3 s of the track is skipped; the decoder's fading concealment after the sender stopped (the position does not move, the level is more than 10 dB below the track) is not counted as sound;
- with tolerances: each channel 30 dB above the other everywhere; every track within 1 dB of the source's -11.4 dBFS and the median window within 0.5 dB (so the two servers are within 1 dB of each other); Play answered within 2 s and first audio within 2 s of the answer; Stop answered within 0.5 s and the bot gone from the room 250 ms after the answer; the bot gone 1 s after the last listener left;
- the app log records with their reason, video id and error text (`error` or `err`, process ids masked): `playTrack failed` for the seek and for the failing track with the `yt-dlp exit:` / `ffmpeg exit:` chain, `music playback failed`, `pumpOggToTrack: oggreader init failed`;
- E2EE: the listener decrypts both bots with the key in slot 0, then 1, then 2; the slots it was told to forget hold a wrong key;
- no packet lost at the receiver, which negotiated `audio/opus 2ch minptime=10;stereo=1;useinbandfec=1`.

`contract/parity/music-join.mjs` runs against a LiveKit whose media ports are not published and which is ICE-lite, so the signalling answers and no transport connects: the first Play answers after lksdk's 10 s with 500 and the record "connectBotToRoom: livekit dial failed" with "could not connect after timeout"; the bot was in the room while it tried and is gone within a second of the answer; a second Play fails the same way. Then the signal join itself fails, once with a wrong API secret (the server's 401 and its text, through the validate request) and once against a port nobody listens on (the validate request's dial error with its URL). A Rust build from before the join bound answered after 15 s with "engine: connection error: wait_pc_connection timed out" (measured); a build whose validate request lacked the path's leading slash (`GET rtc/validate?...`) got LiveKit's "400 Bad Request" (found with a raw listener that printed both servers' requests).

**Result.** Run on 2026-12-22 on the merged branch, Go (port 9800) against Rust (9801), each against our own container `livekit/livekit-server` v1.9.12 (the version `docker-compose.yml` and CI pin) and v1.13.11: `music-audio.mjs` with the stand-in tools and with the real ffmpeg n8.1.4 (yt-dlp stays the stand-in because both servers accept only YouTube URLs), and `music-join.mjs`. All six pairs print the same JSON apart from `knownDifferences` (the ffmpeg command line, and Go's two version runs at startup). One stand-in pair on v1.9.12 differed once in the frame Seek itself sends (Go's frame showed the target, Rust's the old position); the rerun matched, and Go shows either, because Seek's broadcast and the play loop's `prepareSeekReplay` race in Go's code as in the port. The script now leaves that frame's position out of the comparison and prints it to stderr.

**Measured by hand** (stderr of those runs; not compared): Play answered after 0.33 to 0.51 s on both; first audio after the answer about 1.2 s with Go and 0.2 s (stand-in) or 0.8 to 0.9 s (real ffmpeg) with Rust; Stop answered after 14 to 21 ms (Go) and 23 to 103 ms (Rust), the bot gone from the room 2 to 20 ms later; the bot gone 62 to 64 ms after the last listener left on both; level per track with the real ffmpeg -11.4 to -11.8 dBFS on both; least separation inside a track 32 to 58 dB; at the receiver Go's real-ffmpeg stream measured about 230 kbit/s and Rust's about 100 to 130 kbit/s; the failed join answered after 10.08 to 10.19 s on both. A join against a refused port answers after about 0.1 s with Go and about 6 s with Rust on Windows: the Rust process makes three connects there (the SDK's WebSocket attempt, the SDK's own validate request, then Go's validate request through `gohttp`), and each refused connect to 127.0.0.1 takes about 2 s in the Rust process, while Go's takes milliseconds on the same machine. The cause was not measured; Linux was not run.

**Repeatability.** The compared JSON rounds times (`elapsed_seconds` to the second, what was heard to the second), and the scenario keeps its steps a few hundred milliseconds away from the rounding edges. On this machine, shared with other agents, a Go run was sometimes slow to answer (a first Play after 1.0 and 3.6 s once, against about 0.35 s otherwise), which moves rounded values; rerun a pair that differs only in such values.

**Raw numbers** go to stderr: the timeline in 100 ms steps, levels, separation, speaker updates, the receiver's counters, the app log records in full.

**Limits of the measurement.** A position is heard to 100 ms, so "no gap and no repeated frame" across a pause or a seek is shown to 200 ms, plus zero lost packets at the receiver; that each 20 ms frame is written exactly once follows from the code (a frame waits in the pause gate and is written after the resume), as in Go.

**What leaves the machine.** Both servers resolve `www.youtube.com` through the system resolver before a track plays (the URL guard, no override in either server). Nothing connects to YouTube: yt-dlp is the stand-in, and LiveKit is a container on 127.0.0.1.

**The LiveKit container** (`hichat-musictest-livekit`, our own keys, dev mode, 127.0.0.1 only): `LIVEKIT_CONFIG` with `port: 17880`, `rtc: {tcp_port: 17881, udp_port: 17882, node_ip: 127.0.0.1, use_external_ip: false}` and one key pair, published as `-p 127.0.0.1:17880:17880 -p 127.0.0.1:17881:17881 -p 127.0.0.1:17882:17882/udp`; for `music-join.mjs` only 17880 is published and `rtc.use_ice_lite: true` is added.

## What the tests reach, and what they do not

**Exercised:** everything in the scenarios above, on LiveKit v1.9.12 and v1.13.11; the database-only paths of `music.mjs`; the music routes with a caller in voice and a join that fails (`voice-gaps.mjs`); unit tests for the frame reader, the stderr tail, the exit texts, the key slot, the SDP rewrite (RED and the audio level), the track request, the Leave and join-response signals of the wrapper, the abandon of a join, the readiness gate, and the validate request and its texts.

**Not exercised:**

- **A browser client.** The listener is the LiveKit Rust SDK (libwebrtc), not HiChat's client. It uses the same key derivation and frame format as livekit-client's E2EE worker, and it decrypts Go's frames and Rust's frames alike, but no browser was run.
- **Linux.** Built and run on Windows only. The CI change in `.github/workflows/rust-server.yml` (clang 21, pkg-config, glib headers, the verified libwebrtc fetch) has not run.
- **Reconnect and an ICE drop.** The code paths exist (the SDK resumes or rejoins; a lost room runs Go's `OnDisconnected` recovery; the key slot is applied again to a new sender; the gate holds frames while ICE is down), but no test cuts the connection.
- **A room close against a LiveKit that has gone away**, the stall watchdog, the idle leave after 5 minutes, StopAll at shutdown with a live bot, three failures in a row. By reading only; the scenario has one failing track.
- **wss:// and LiveKit Cloud.** All runs used ws:// on 127.0.0.1.
- **Real yt-dlp.** Both servers accept only YouTube URLs and the tests may not reach YouTube.
- **Volume.** Neither server has a server-side volume; it is a client setting.

## Parity result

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
- **Remote yt-dlp executor.** The executor in `music_worker_bridge.go` and `musicworker/` is used only when `HICHAT_MUSIC_WORKER_TOKEN` is set, through the WS routes `/api/internal/music-worker/control` and `/job`, with the `hichat-media-exec` helper. It is not ported. When the token is set, Rust logs a warning and runs yt-dlp locally. With no token set, neither server routes those paths; the script compares both answers. The executor only moves yt-dlp and never touches LiveKit, so keeping its protocol would not add audio to the Rust build.
- **Network probe.** The HF-Space diagnostics in `music_network_probe.go` are not ported. They are log-only.
- **`AnonymizeMusicRequester`.** Called now on account deletion and on application removal, with Go's two five-second limits on the publication (`w8-admin.md`). One detail is left: when the audience broadcast of a channel is cut off by its limit after it already reached a listener, Go still counts the state as published and Rust does not (`published_active`, which only matters for a live bot). The live-bot branch is covered by a unit test; no parity script deletes an account while a bot plays.
- **`started_at`.** Written with the local offset, as Go's `time.Now()` marshals (the audio script compares its form).
- **Opus bytes.** Go forwards ffmpeg's libopus packets (unconstrained VBR around 128 kbit/s); Rust encodes in libwebrtc (128 kbit/s maximum). Same codec, channels, frame length and nominal bitrate; a listener gets Opus in the same E2EE frame format. With the real ffmpeg and the test tones Go's stream measured about 210 to 230 kbit/s and Rust's about 100 to 130 kbit/s at the receiver; with the stand-in encoder both measured about 130 kbit/s.
- **Bitrate under congestion.** libwebrtc may lower the Opus bitrate when its bandwidth estimate drops; Go's bot always sends what ffmpeg produced. Not measured.
- **First audio after a join.** Go's publisher connection takes about 1 s after the track is published before the first frame goes out; the SDK's connection is already up, so the first frame of the first track is heard about 0.2 s (stand-in tools) or 0.8 to 0.9 s (real ffmpeg) after Play answers (Go: 1.2 s). Later tracks start alike.
- **The bot's signalling.** Go's SDK reports itself as `GO 2.19.0`, protocol 17, auto-subscribe on; the Rust SDK as `RUST 0.10.0`, protocol 18, auto-subscribe off (Go subscribes and drops every packet; libwebrtc would decode them). Both use two peer connections on `/rtc`. Visible to the LiveKit server's log, not to clients.
- **A join whose signalling fails.** Before Rust's validate request, which is Go's, the Rust SDK makes its own WebSocket attempt and its own validate request (query `sdk=rust&...&protocol=18...`); Go makes one WebSocket attempt and one validate request. The texts and the log record are Go's. On Windows each refused connect costs the Rust process about 2 s (cause not measured; Go's cost milliseconds), so Play answers after about 6 s where Go answers after 0.1 s; a server that answers (401 and the like) costs nothing extra.
- **LiveKit Cloud regions.** Both SDKs ask a `*.livekit.cloud` host for its regions; not run.
- **A request that goes away while the bot joins.** Go cancels the join; Rust finishes it and plays (see "A request that goes away" above; the accepted difference of `w6-conn.md`).
- **Shutdown order.** Go stops every bot before the HTTP drain on SIGINT and SIGTERM; here `stop_all()` runs after the drain (see "Shutdown" above). It is the shutdown port's to change.
- **Tool check at startup.** Go runs `yt-dlp --version` and `ffmpeg -version`; Rust looks both up on PATH. Log only.
- **Permission cache.** Permissions are read uncached (`servers::overrides::resolve_channel`). Go's `requirePerm` reads through the 30 s cache, which every permission write through the API invalidates. The results are the same, except that a change made outside the API (raw SQL) shows at once in Rust and within 30 s in Go.
- **Logs.** The stderr lines are not in slog's format. The `service.musicbot` records reach `app_logs` with Go's messages and keys (`logging.md`).

## HUB / VOICE spots

The music audience is voice participants only (`broadcastMusicAudience`). The frames `music_bot_state` and `music_bot_error` go out through `crate::hub::publish::to_users` to each participant who is still a member with View rights. Before the voice port the list was always empty. Now `music::LiveVoice` reads the voice module, and `voice-gaps.mjs` compares the frames the voice audience receives. The three former `// VOICE:` spots are wired:

- `src/music/service.rs`, `broadcast_audience`: GetChannelParticipants.
- `src/music/handlers.rs`, `require_perm`: GetUserVoiceChannelID.
- `src/music/handlers.rs`, `access_context`: GetUserVoiceState (the voice binding of the re-check).

## What stays 501

Nothing: all 14 music routes are registered. The only music paths without a Rust route are the music-worker WS paths, and Go does not register them either unless the worker token is set.
