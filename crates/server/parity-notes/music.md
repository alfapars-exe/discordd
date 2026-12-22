# Music bot (wave 2)

Module: `crates/server/src/music/` (`mod.rs`, `handlers.rs`, `service.rs`, `repo.rs`, `metadata.rs`).
Parity script: `contract/parity/music.mjs`.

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

## The boundaries that are not ported

The two parts that need code outside this build sit behind traits in `music/mod.rs`.

- **`MusicMedia` / `MediaRoom`.** In Go this is `connectBotToRoom` and `playTrack`'s audio pipeline: the E2EE key, the LiveKit join, publishing the Opus track, and yt-dlp | ffmpeg | Ogg/Opus frames.
  - In this build it is `NoMedia`: every connect fails. The bot is removed, `get_or_create_bot` returns "livekit connect failed: …", and Play answers 500 "failed to queue track" with code INTERNAL. That is Go's answer when the bot cannot join.
  - `PlaybackCtl::write_sample` holds Go's sample clock (`musicSampleController`): the pause gate, the 20 ms pacing, StartedAt on the first sample (with one state broadcast), and Elapsed. A media implementation calls it for every frame.
  - `metadata::play_args` gives the yt-dlp arguments.
- **`MusicVoice`.** This is the in-memory voice state: `LiveVoice` reads the voice port (`crate::voice::get()`) on every call, so the Speak/voice checks, `broadcast_audience` and `access_context` see the real sessions. `NoMedia::connect` first creates the room key (`Voice::music_room_key`) and looks up the server's LiveKit instance as Go's `connectBotToRoom` does, then fails with "livekit connect: WebRTC publishing is not available in this build". The voice port's music stop hook (`voice::set_music_stop_hook`) stops the channel's bot when its last listener leaves.

## What plays audio end to end

**Rust: nothing.** No bot ever joins LiveKit or publishes a track:

- A caller in the voice channel passes the voice check (`contract/parity/voice-gaps.mjs`: state, the legacy and protocol 2 commands, AdoptControl, Search, Restore and Stop; the protocol 2 edits broadcast `music_bot_state` to the voice audience only). A caller outside it gets 403 as in Go.
- Restore of a stored queue reaches the bot join and fails there with 500 INTERNAL, as Go does when its join fails against the fake LiveKit. Go's lksdk dials the fake's `/rtc` and `/rtc/validate` first; Rust fails without dialing (no WebRTC stack).
- Play is not run by a test: both servers resolve the YouTube host (`validate_url_network`, Go's `validateMusicURLNetwork`) before yt-dlp, which is a DNS lookup outside the machine. With the lookup passing, Play reaches the same failed join as Restore and answers 500 "failed to queue track" / INTERNAL.

**Go:** the full chain plays: yt-dlp, then ffmpeg, then Ogg/Opus, then E2EE frames, then a pion track published to LiveKit.

**What a Rust media implementation needs.** In the offline cache:

| Crate | .crate size |
|---|---|
| livekit-0.10.0 (with livekit-api, -protocol, -common, -net, -signaling and the others) | 246 KB |
| libwebrtc-0.3.55 | 84 KB |
| webrtc-sys-0.3.52 | 690 KB |
| webrtc-sys-build-0.3.21 | 18 KB |
| opus2-0.4.0 | 28 KB |
| libopus_sys-0.3.3 | 4.1 MB |

- They cannot be built offline. The build script of `webrtc-sys-build` downloads a prebuilt libwebrtc unless `LK_CUSTOM_WEBRTC` points to a local copy. On Windows x86_64 that is `https://github.com/livekit/rust-sdks/releases/download/webrtc-a545de4/webrtc-win-x64-release.zip` (`download_url()`: `target_os()` maps windows to `win`, `target_arch()` maps x86_64 to `x64`). The size was not measured: no download was made. Prebuilt libwebrtc archives are typically 100 to 250 MB, but that is an estimate.
- No local libwebrtc was found, and the cache has no pure-Rust WebRTC crate (webrtc-rs).
- No crate was added.

## What the tests reach, and what they do not

**Exercised** by parity and the unit tests:

- the database-only paths;
- the order of the validation, the protocol 2 guard and the permission checks;
- the sample clock.

**Not exercised.** Since the voice port a caller in voice passes the voice gate, and `voice-gaps.mjs` runs the commands, the protocol 2 edits and Restore's failed join. No bot ever joins, so these paths are compiled and were checked against Go by reading only:

- enqueue past the yt-dlp extraction;
- Play's `NoMedia` connect failure. By reading, Play answers 500 "failed to queue track" with code INTERNAL, which is Go's answer when the bot cannot join. No test runs it.
- live-bot queue edits, Restore with a live bot, the play loop, repeat and seek replay;
- the idle leave, reconnect after a disconnect, and the StopAll drain with a live bot.

A media implementation will run these paths for the first time.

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

**Other scripts run** against both servers:

- `account.mjs`, `lifecycle.mjs`, `startup.mjs`, `admin.mjs`, `groups.mjs`, `messages.mjs` and `messages-extras.mjs`: identical.
- `path-ids.mjs`: all 84 music entries are identical. Four entries differ, none of them music: three group-DM message routes and one feedback reply. In two, Go answers 429 "too many messages" and Rust answers 500. The other two are the Windows 31/30-second cooldown. This change touches neither route nor their limiters.
- `dms.mjs`: one difference at the time, the multipart DM send that then answered 501. It is ported (`multipart-sends.md`).
- `export.mjs`: one difference at the time, the `attachments_status` of an export with attachments. The archive worker is ported (`w2-misc.md`).

None of these differences came from this change.

## Differences

- **Write timeout.** Go raises the per-response write deadline to 45 s for Play and 25 s for Search, over its global 15 s WriteTimeout. The Rust server has no write timeout, so there is nothing to raise and the behavior is the same.
- **Remote yt-dlp executor.** The executor in `music_worker_bridge.go` and `musicworker/` is used only when `HICHAT_MUSIC_WORKER_TOKEN` is set, through the WS routes `/api/internal/music-worker/control` and `/job`, with the `hichat-media-exec` helper. It is not ported. When the token is set, Rust logs a warning and runs yt-dlp locally. With no token set, neither server routes those paths; the script compares both answers. The executor only moves yt-dlp and never touches LiveKit, so keeping its protocol would not add audio to the Rust build.
- **Network probe.** The HF-Space diagnostics in `music_network_probe.go` are not ported. They are log-only.
- **`AnonymizeMusicRequester`.** Called now on account deletion and on application removal, with Go's two five-second limits on the publication (`w8-admin.md`). One detail is left: when the audience broadcast of a channel is cut off by its limit after it already reached a listener, Go still counts the state as published and Rust does not (`published_active`, which only matters for a live bot). The live-bot branch is covered by a unit test only, because no bot goes live in this build.
- **`started_at`.** It is written in UTC; Go marshals `time.Now()` with the local offset. It only appears while a track plays, which never happens in Rust.
- **Permission cache.** Permissions are read uncached (`servers::overrides::resolve_channel`). Go's `requirePerm` reads through the 30 s cache, which every permission write through the API invalidates. The results are the same, except that a change made outside the API (raw SQL) shows at once in Rust and within 30 s in Go.
- **Logs.** The stderr lines are not in slog's format. The `service.musicbot` records reach `app_logs` with Go's messages and keys (`logging.md`).

## HUB / VOICE spots

The music audience is voice participants only (`broadcastMusicAudience`). The frames `music_bot_state` and `music_bot_error` go out through `crate::hub::publish::to_users` to each participant who is still a member with View rights. Before the voice port the list was always empty. Now `music::LiveVoice` reads the voice module, and `voice-gaps.mjs` compares the frames the voice audience receives. The three former `// VOICE:` spots are wired:

- `src/music/service.rs`, `broadcast_audience`: GetChannelParticipants.
- `src/music/handlers.rs`, `require_perm`: GetUserVoiceChannelID.
- `src/music/handlers.rs`, `access_context`: GetUserVoiceState (the voice binding of the re-check).

## What stays 501

Nothing: all 14 music routes are registered. The only music paths without a Rust route are the music-worker WS paths, and Go does not register them either unless the worker token is set.
