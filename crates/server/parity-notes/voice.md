# Voice and LiveKit (`services/voice_*.go`, `handlers/voice*.go`, `handlers/livekit*.go`, `voice_*.go` wiring)

Branch `server/w2-voice`. Parity: `contract/parity/voice.mjs`, run once per
server and diffed. The music bot is a separate port; this one leaves it the
hooks it needs (`voice::set_music_stop_hook`, `Voice::music_room_key`).

## Ported

| Go | Rust |
| --- | --- |
| `Voice.Token` (with `pkg.TimeVoiceToken`'s Server-Timing: `auth`, `token_lookup`, `issue`) | `voice/handlers.rs::token`, `voice/token.rs` |
| `Voice.ScreenShareToken` | `voice/handlers.rs::screen_share_token` |
| `Voice.VoiceStates` | `voice/handlers.rs::voice_states` |
| `LiveKitWebhook.HandleWebhook` (verification, room authority, event log, join enforcement) | `voice/webhook.rs` |
| `Admin.CreateLiveKitInstance`, `Admin.UpdateLiveKitInstance` | `admin/livekit.rs::create`, `update` |
| `Admin.GetLiveKitQuotaReport`, `Admin.UpdateLiveKitQuotaSettings` | `admin/livekit.rs::quota_report`, `quota_settings` |
| `Admin.GetLiveKitInstanceMetrics`, `...MetricsHistory`, `...MetricsTimeSeries` | `admin/livekit.rs::metrics`, `metrics_history`, `metrics_timeseries` |
| the token inside `GroupDM.CallToken` | `voice/token.rs::group_call_for` (one call from `groups/handlers.rs`) |
| the voice state (join, leave, state updates, screen-share viewers, E2EE room keys and rotation, force-move grants, admin mute/deafen/move/disconnect with their audit rows, sanction and access rechecks, channel deletion) | `voice/state.rs` |
| the WebSocket voice ops and `voice_authorizer.go` | `voice/ops.rs`, routed from `hub/inbound.rs` |
| the voice state fanout (`voice_state_fanout.go`) | `voice/fanout.rs` |
| LiveKit access tokens (livekit protocol `AccessToken`, HS256 with the crate's hmac) and the RoomService Twirp client (protobuf over HTTP) | `voice/livekit.rs` |
| usage credits, LiveKit evictions, server-mute enforcement with retries, orphan sweep, AFK checker | `voice/lifecycle.rs` |
| `EntranceService.OnVoiceJoined` | `voice/entrance.rs` |
| the voice activity writer (`voice_activity_writer.go`) | `voice/ops.rs` |
| `promparse` and the `/metrics` scrape | `voice/metrics.rs` |
| `metricsCollector` | `voice/collector.rs` |
| `ShutdownVoiceSessions` on a graceful stop | `Voice::shutdown` (called from `main.rs`) |
| the hub's voice callbacks (`voice_states_sync`, channel deletion, member sanction, override changes, membership cleanup, forced disconnect, presence's full disconnect) | `hub.rs`, `hub/conn.rs`, `hub/presence.rs`, `hub/inbound.rs` |
| media places waiting for voice: clip recording sessions and consent, soundboard play (`soundboard_play`), game-join stays empty (below) | `media/clips.rs`, `media/soundboard.rs` |
| media HUB TODOs: `media_label_changed`, `user_cosmetics_update`, `soundboard_sound_create/update/delete` | `media/media_label.rs`, `media/cosmetics.rs`, `media/soundboard.rs` |

## Background jobs

- State fanout worker: a queue of 256 that drops when full, batches of 16
  grouped by server and channel, recipients are the online server members
  who can view the channel (5 s lookup timeout).
- Voice activity writer: a queue of 256, each entry stamps
  `users.last_voice_activity` and `servers.last_voice_activity` with a 5 s
  timeout.
- Orphan sweep every 5 s: a session whose user has had no socket for 35 s
  is removed (app log "orphan cleanup: stale voice state removed").
- AFK checker every 30 s, on `servers.afk_timeout_minutes`.
- Metrics collector: once at start, then every 5 minutes; one
  `livekit_metrics_history` row per instance, 30-day purge, and a reachable
  instance sets `/api/health`'s `livekit_reachable`.
- Entrance sound cooldown of 30 s per user; server-mute unmute retries at 1,
  2 and 4 s before the participant is evicted.

## Parity

`contract/parity/voice.mjs` starts a fake LiveKit on a random local port:
it answers every Twirp call with an empty protobuf 200, records each call
(path, content type, decoded token claims with times masked, body bytes
with ids relabeled) and serves a fixed `/metrics`. The servers are
restarted with `LIVEKIT_URL` pointing at it; nothing reaches a real
LiveKit. Tokens are compared by decoded claims (times masked, TTL kept);
random E2EE material by length and alphabet. WebSocket frames are compared
per client and per step as sorted sets.

Covered: token refusals and grants with Server-Timing; screen-share token;
voice states; join, refused joins, mute, stream, viewer watch; entrance
sounds (preset); soundboard play; clip consent, start and every stop
refusal; admin mute, unmute, move (force-move credentials and key
rotation), disconnect and leave with the LiveKit calls and audit rows; the
timed-out refusal; the webhook's refusals (no token, garbage, unknown key,
wrong secret, bad sha256, malformed room, bad body) and events (joins,
screen-share join, leaves with reasons, room_finished, unknown fields);
the group call token; the LiveKit admin routes; metrics history and time
series for every period; the collector's startup row and `livekit_reachable`;
the orphan sweep after a socket closes; the soundboard, cosmetics and media
label broadcasts; the app_logs rows the services write; table counts.

Results (Go on 9220, Rust on 9221): `voice.mjs` identical (three runs).
Also identical after the change: `ws.mjs`, `groups.mjs`, `admin.mjs`,
`media.mjs`, `media-uploads.mjs`, `admin-badges-users.mjs`, `startup.mjs`,
`server-events.mjs`, `members.mjs`, `moderation.mjs`. (One `ws.mjs` run differed
only in `readLimit`, the hub's oversized-frame close racing the socket end;
the rerun was identical. That case does not touch voice.)

What `voice.mjs` leaves out, and why:
- `message_create` frames of the seeded message: the channel delivery worker
  delivers it at its own pace, not part of voice.
- app_logs rows with a `component` key (Go's logx sink, below) and the
  hub's `ws` category rows ("user fully disconnected"), a hub difference.
- `runtime_telemetry` in the table counts: Go's runtime stats logger is not
  ported (outside this scope).

## Known differences

- **Stream-start notifications are not sent.** Go's webhook handles a fresh
  (at most 2 minutes old) screen-share `track_published` event by checking
  the track against LiveKit (`VerifyCurrentScreenShare`), writing up to 200
  `notifications` rows through `stream_start_deliveries`, broadcasting
  `notification_create` and answering 503 "temporarily unavailable" on a
  failure. Rust acknowledges the event with 200 and logs it like any other
  event (`voice/webhook.rs:431`). Everything else in the webhook is ported.
- **Go's logx sink rows**: Go copies every warn and error log record into
  `app_logs` (for example "verification failed: invalid issuer token" or
  "rejected webhook room-instance binding"). Rust writes only the explicit
  AppLog rows. This is the general difference noted in PARITY.md.
- **Hetzner metrics are not read**: `HETZNER_API_TOKEN` is ignored, so CPU
  and bandwidth always come from the `/metrics` counter deltas and the live
  metrics route reports `hetzner_avail: false`.
- **Graceful shutdown is not covered by a test**: the harness stops servers
  with `taskkill /F`. `Voice::shutdown` credits and evicts every remaining
  session on Ctrl-C as Go does.
- **Local time**: the history cutoff and the quota month use Go's
  `time.Local`. On Windows Rust asks the system for the current bias;
  elsewhere it takes UTC (the server containers run in UTC).
- Map iteration in Go is random (states, viewers, recipients); Rust uses
  hash maps too. Every list a client sees is sorted where Go sorts it.

## HUB TODOs

| Where | Event | Audience |
| --- | --- | --- |
| no Rust seam yet; Go: `member_service.go:93`, `server_service_membership.go:111/187` (`InvalidateUser`), `role_service.go:38`, `auth_server_ownership.go:50` (`InvalidateAll`) | `recheckVoiceAccess(user, "")` / `("", "")` after role, member-role or ownership changes: sessions that lost Connect are disconnected (`voice_force_disconnect` and the leave fanout) | the affected users. Rust rechecks only on channel override changes (`servers/overrides.rs:199/279` → `Hub::channel_permissions_changed`). The servers code needs to call a hub seam that runs `Voice::recheck_access`. |
| `src/media/game_join.rs:227`, `:297`, `:329` | game-join targets, offers and tickets | read the in-memory offers of the WebSocket game activity channel, which is not ported; they answer as Go does when empty. |

## Left at 501

Nothing in this scope. The `Music.*` routes belong to the music bot port.

## Shared files changed

- `main.rs`: `mod voice;`, `voice::init(...)`, `voice::collector::start(...)`,
  and `voice::shutdown().await` after `hub::shutdown()`.
- `handlers/mod.rs`: the `map.insert` lines above.
- `state.rs`: one new method, `State::report_livekit_reachable`, for the
  collector (Go's `readinessCache.ReportLiveKitReachable`).
- `groups/handlers.rs`: the call-token branch calls the voice module.
- Visibility widened: `email/resend.rs` (`Target`, `exchange`, reused as the
  HTTP client for LiveKit), `admin/livekit.rs::migrate_one`,
  `media/entrance.rs::validate_preset`, `messages/delivery.rs::go_float` is
  reused as is.
- `hub.rs`: `Frame` gained `voice_epoch` and `voice_revision`; the voice
  seams call the voice module; `publish::disconnect_user` now also
  disconnects the user's voice session, as Go pairs the two.
- `hub/conn.rs`, `hub/inbound.rs`, `hub/presence.rs`: voice only (states
  sync, op routing, streaming cleared on a full disconnect).
- `parity-notes/hub.md` and `parity-notes/media.md`: the lines that said
  voice was not ported.
