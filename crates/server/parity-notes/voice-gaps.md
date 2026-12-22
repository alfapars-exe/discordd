# Wave 3: voice gaps

Branch `server/w3-voice-gaps` (from `baff1202`). Commits:

- `8b8103d9` server(rust): voice gaps: stream-start notifications, voice access rechecks, music over voice, strict upload/export limits
- `775b391f` parity: voice gaps (stream start, voice rechecks, music in voice) and config strictness scripts
- `58175227` parity: voice-gaps covers protocol 2 music edits and their voice audience
- (this notes commit)

## What was ported

| Go | Rust |
| --- | --- |
| `handlers/livekit_webhook.go` `notifyScreenShareStart`, `services/stream_start_notifier.go`, `services/voice_stream_verifier.go` (`VerifyCurrentScreenShare`), `repository/sqlite_stream_start_notification.go` (the PG branch) | `voice/stream.rs`, called from `voice/webhook.rs` on `track_published`. A fresh screen-share video track (at most 30 s ahead and 120 s old, the `_ss` identity stripped) is verified against the server's LiveKit instance (`GetParticipant` on the main identity, then `{actor}_ss`; Twirp `not_found` is "authorized screen share not visible yet"). Up to 200 due recipients get a `stream_start_deliveries` row, a `notifications` row (kind `system`, payload `{"action":"stream_start"}`) and `notification_create`. Any failure answers 503 "temporarily unavailable" and logs "failed to process stream start notification". `livekit::Track` now carries the track type. |
| `channel_permission_cache.go` `afterInvalidation` → `recheckVoiceAccess` (`InvalidateUser` / `InvalidateAll`) | `voice::permissions_invalidated(user)` (`""` = everyone), which runs `Voice::recheck_access` synchronously as Go does. Hooks: kick and ban (`servers/moderation.rs`), member-role changes (`servers/member_roles.rs`), role delete and role permission edits (`servers/roles.rs`), join and leave (`servers/lifecycle.rs`), ownership transfer and application removal (`ownership/mod.rs`). Sessions that lost View/Connect get `voice_force_disconnect`, the leave fanout and the LiveKit removals. |
| `MusicVoice` over the voice hub | `music::LiveVoice` (reads `crate::voice::get()`); the voice port's music stop hook is installed. `MusicMedia` is the LiveKit implementation since wave 7 (`parity-notes/music.md`); against this script's fake LiveKit its join fails as Go's does. |
| `config.Load` `UPLOAD_MAX_SIZE`, `DATA_EXPORT_MAX_ARCHIVE_BYTES`, `DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES` | `media/limits.rs`: one parser (strconv.ParseInt rules and texts, Go's order and messages), loaded once in `main.rs` before the database connect; a bad value is fatal ("failed to load config: …", exit 1). Every reader (media, diagnostics, dms, groups, messages, export) now reads `media::limits`. |

No new jobs.

## Parity

| Script | Result |
| --- | --- |
| `contract/parity/voice-gaps.mjs` (new): stream start (fresh, replay, stale, future, camera, audio, no sid, actor not in voice, no track, not visible 503, native `_ss`, main participant missing 503, LiveKit 500 → 503, no consent, notifications off), the recheck after kick, ban, leave, member roles, role delete, role rename (no recheck) and role permission edit, and music with the caller in voice (legacy and protocol 2 commands, search, restore's failed join, adopt, protocol 2 edits and their audience, stop) | identical |
| `contract/parity/config-strict.mjs` (new): 21 limit values, exit code and the setting each error names | identical |
| members, roles, member-roles, overrides, ws, startup, music, media, voice, moderation | identical |

`cargo test --release --offline`: 213 passed. `cargo clippy --release --offline --all-targets -- -D warnings`: clean.

## Known differences

- **The music bot's signal dial**: when the bot's join fails, each
  server's SDK has dialed the instance once and asked its validate route:
  Go's lksdk `/rtc` and `/rtc/validate`, the Rust SDK `/rtc/v1` and
  `/rtc/v1/validate`. The HTTP answers, rows and frames are the same.
- **Play** runs in `contract/parity/music-audio.mjs` (wave 7), against a
  real LiveKit on this machine. Both servers resolve the YouTube host
  before yt-dlp (a DNS lookup outside the machine).
- **Hooks not exercised by a test**: join (`servers/lifecycle.rs`),
  ownership transfer and application removal (`ownership/mod.rs`) need a
  credential proof flow. They call the same seam as the tested hooks.
- **Go's logx sink rows** (item 6, optional) are not ported: Go copies
  every warn/error log record into `app_logs`; Rust writes only explicit
  AppLog rows (the general difference in PARITY.md).

## Not done: WebSocket game activity (item 3)

Done on `server/w3-game`: see `game.md` (this section and the HUB TODO
row below describe the state before it).

`hub/inbound.rs` still accepts and rate-limits `game_activity_update` and
`game_join_offer` and drops them, and `media/game_join.rs` (Targets, Mint,
Consume) still answers Go's empty-state results. Porting it cleanly needs,
all together (a partial service would publish activity without Go's
privacy gating):

- `services/game_activity_service.go` (706 lines): per-connection sources
  with sequences, incarnations and a 90 s lease, selection, grants and
  revisions, Snapshot on connect, Disconnect, the reconcile fanout over
  friends and server members, MembershipAdded/Removed, ServerDeleted,
  RelationshipChanged/PolicyChanged hooks, and the 10 s expiry worker.
- `services/game_activity_privacy.go` (289 lines): CanView / CanPublish
  (preferences, visible presence, blocks, friendship, membership, bans,
  server overrides, the join-time audience snapshot
  `GetMemberGameActivityAudience`).
- `services/game_activity_transition.go`: the live-transition flag.
- `services/game_join_service.go` (482 lines) and `game_join_policy.go`
  (191 lines): offers bound to a physical connection and the selected
  source, revisions, one-use tickets (30 s), `game_join_offer_state`.
- `models` CS2 Steam join recipe decoding (`DecodeCS2SteamJoinRecipe`).
- Hub: physical connection ids, `ValidateGameActivityConnection`,
  `WithGameActivityConnection`, `HasGameActivityConnection`, the presence
  callback queue for `game_join_offer`, and the connect/disconnect/
  snapshot callbacks; the membership and relationship hooks in servers and
  friends (`Hub` methods at `hub.rs:1008` and `:1081` are the seams).

## HUB TODOs

| Where | Event | Audience |
| --- | --- | --- |
| `src/hub/inbound.rs` (`game_activity_update`, `game_join_offer`) and `src/media/game_join.rs:227/297/329` | `game_activity_update`, `game_join_offer_state`; joinable targets, tickets | the game activity service above |

## Left at 501

Nothing.

## Shared files changed

- `src/main.rs`: `media::limits::load()` (fatal) before the database
  connect; the two `max_upload_from_env()` calls lost their error arm.
- `src/uploads/storage.rs`: removed the unused `max_size_from_env`.
- `src/dms/mod.rs`, `src/groups/mod.rs`, `src/messages/mod.rs`,
  `src/export/archive.rs`: read the limits from `media::limits` (the old
  private parsers and defaults are removed).
- `src/servers/{moderation,member_roles,roles,lifecycle}.rs`,
  `src/ownership/mod.rs`: one `crate::voice::permissions_invalidated(..)`
  call each, at Go's invalidation points.
- `contract/parity/wsclient.mjs`: `c.send(frame)` helper on the opened
  clients.
