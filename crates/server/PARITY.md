# Rust server parity with the Go server

## Open differences (as of 2026-12-22)

This is the one list of what still differs from Go at commit 95968634.
Every route in the route table has a Rust handler (350 registrations, 350
handlers in `src/handlers/mod.rs`). Each line names the file that explains
it; a bare file name is in `parity-notes/`.

### Requests that answer 501

- Feedback with a multipart body (`Feedback.CreateTicket`, `AddReply`,
  `AdminReply`). JSON bodies work. (`admin.md`)
- `Report.CreateReport` with a multipart body, and a report whose source
  kind is `dm` or `group`. (`admin.md`)
- `Gif.Trending` and `Gif.Search` when `KLIPY_API_KEY` is set. (`uploads.md`)
- `/api/uploads/...` read with an `hb_` bot token in `Authorization`.
  (`uploads.md`)
- `POST /api/auth/logout-all` with a bot token (review finding 2, below).

### Go features with no Rust counterpart

- **Music audio.** The bot never joins LiveKit and never publishes a track.
  Play and Restore answer Go's failed-join 500. (`music.md`)
- **The remote yt-dlp executor** (`HICHAT_MUSIC_WORKER_TOKEN`, the two
  music-worker WebSocket routes) and the music network probe. (`music.md`)
- **P2P calls.** The `p2p_call_*` and `p2p_signal` ops are accepted,
  rate-limited and dropped. (`hub.md`)
- **The online-friend notifier** (inbox notification when a friend comes
  online). (`hub.md`)
- **The runtime stats logger and its `runtime_telemetry` rollup.**
  (`admin.md`)
- **The backup service.** (`admin.md`)
- **The embedded web client** (`serveFrontend`), the invite page for
  crawlers (`serveInviteOG`) and the `/debug/` pprof routes
  (`HICHAT_PPROF=1`). (`files.md`)
- **Hetzner metrics.** `HETZNER_API_TOKEN` is ignored. (`voice.md`)
- **The platform-ban notice e-mail** is not sent. (`admin.md`)
- **Admin user and server lists** do not raise `last_activity` to "now" for
  users and servers in a voice call. (`admin.md`)
- **`AnonymizeMusicRequester`** is not called on account deletion or
  application removal. Stored names are rewritten and reads show "Deleted
  User" for a deleted account. (`music.md`)

### Same request, different result

HTTP and JSON:

- A body past a handler's size limit: Go adds `Connection: close`, Rust
  does not. (this file, "Known differences")
- A message edit's `edited_at` in the response is in UTC; Go prints local
  time. (this file)
- `%q` in "user … not found" keeps unassigned code points; Go escapes
  them. (this file)
- An audit snapshot reads fewer user columns than Go. (this file)
- `POSTGRES_MAX_IDLE_CONNS` is validated but not applied. (this file)
- A path id that is invalid UTF-8 reaches PostgreSQL as NUL bytes. The
  answers match; the logged error text does not. (`logging.md`)

Caches, pool and speed:

- sqlx pings a connection each time it returns to the pool. (`perf.md`)
- Voice and music permission reads skip the 30-second cache that Go uses
  for some of them. (`perf.md`, `music.md`)
- When the channel permission resolver gives up after three superseded
  reads, Go can answer 403 and Rust answers 500. (`perf.md`)
- Rust clones the cached user; Go shares one pointer. (`perf.md`)
- Under load Rust serves fewer HTTP requests per second than Go: 835–956
  against 1185–1229 in the runs after w5-perf. WebSocket fan-out matched
  Go in the undisturbed runs. (`w4-gate.md`, `perf.md`,
  `implementation/verification/phase2-load-2026-12-21.md`)

Uploads and files:

- Re-encoded image bytes differ; format, size and frames match.
  (`uploads.md`)
- The cleanup status times and an expression's `created_at` print in UTC;
  Go uses local time. (`uploads.md`)
- A cleanup pass that hits its 30 s bound reports an empty `last_result`.
  (`uploads.md`)
- The soundboard and entrance multipart reader buffers the whole body,
  does not join RFC 2231 continuations, and simplifies header and
  quoted-printable reading. (`media.md`)
- A landing file name that is invalid UTF-8 is decoded lossily, and
  `ParseMediaType` is reduced. (`w3-bots.md`)
- Export archives have no zip64 (4 GiB limit), and the archive worker is
  not stopped on shutdown. (`w2-misc.md`)

Outbound requests:

- Link preview fetch: no gzip, the webpki root set, no punycode, its own
  HTTP/1.1 client. `PREVIEW_STOPPING` cannot be reached, and a panic
  answers 502. (`messages-extras.md`)
- E-mail (Resend) client: HTTP/1.1 with `Connection: close`, no redirects,
  only plain `http://` proxies. (`email-notify-export.md`)
- Diagnostics e-mail: a timeout's error text differs. (`w2-misc.md`)
- The music bot does not dial LiveKit's `/rtc` before its join fails.
  (`voice-gaps.md`)

WebSocket:

- A notification frame is the row read back, not Go's in-memory struct.
  (`hub-rest.md`)
- Group notifications are published after the commit; Go publishes just
  before it. (`multipart-sends.md`)
- Game activity revision numbers follow sorted order; Go's follow map
  order. (`game.md`)

Logs and operations:

- `app_logs`: some `err` texts differ, Go's info rows are not written, and
  some records are not routed. (`logging.md`)
- Metadata trim ties: Go drops a random longest value, Rust the first by
  key order. (`admin.md`)
- Voice history cutoff and quota month use UTC outside Windows; Go uses
  local time. (`voice.md`)
- Backend ownership: Rust exits later on a lost lock, and the mid-query
  deadline text differs. (`w4-gate.md`)

### Confirmed by the 2026-12-22 review, open at 95968634

No note describes these yet. Remove a line when its fix is merged.

1. `create_server` reads the platform-admin flag from the 30 s identity
   cache; Go re-reads the user row.
2. `logout-all` with a bot token answers 501; Go runs `LogoutAllDevices`.
3. Callers of `voice::permissions_invalidated` hold a pooled connection
   while the voice recheck takes another.
4. The voice and music "fresh" permission reads lack Go's in-flight
   invalidation fence (three retries, then forbidden).
5. The E2EE recipient roster resolves each member alone; Go makes one bulk
   read.
6. Rust never echoes the client's Close frame, so a client-side close ends
   as 1006.
7. A kicked or slow connection keeps its socket and hub membership until
   the 10 s write deadline; Go retires it at once.
8. A malformed frame: Go answers Close 1002 with a reason, Rust drops the
   socket. Invalid UTF-8 text ends the Rust connection but not the Go one.
9. Badge icon upload and DM staging report success when the file write
   fails.
10. A client disconnect during an upload's disk write leaves an orphan
    file; Go removes it.
11. A client disconnect can cancel a handler between a committed delete
    and its WebSocket event, audit row or cache invalidation.
12. The export `list_dir` stops at the first entry error and returns a
    short list as success.
13. Every pool checkout costs one hidden round trip, and a gated request
    checks out two or three times.
14. No HTTP read or idle timeout and no TCP keep-alive on accepted
    connections.
15. sqlx hands out the longest-idle connection, so a lightly loaded server
    pings on most checkouts and never shrinks its pool.
16. Accepted sockets keep Nagle on; Go sets `TCP_NODELAY`.
17. `channel_readers` swallows the lookup error, so pins and channel
    delivery lose Go's error records.
18. Typing: a failed sender permission lookup is silent; Go logs it.
19. A client disconnect can cancel the tail of a message or channel delete
    (the moderator audit row, the `channel_delete` broadcast).

### Stale text this pass did not fix

- `parity-notes/hub.md` and `parity-notes/perf.md` were not part of this
  pass. At 95968634 `hub.md` still says that `audit_event` and
  `profile_audience_invalidated` are not sent and that game activity is
  not ported, and it lists hub TODOs that are done.
- Some module comments in `src/` still say "not ported" for things that
  are (for example `audit.rs`, `auth/mod.rs`, `groups/mod.rs`,
  `admin/users.rs`). The code is right; the comments are old.

## How the contract suites run

The contract suites in `contract/` are recorded from the Go server and replayed
against this crate:

```
HICHAT_E2E_POSTGRES_DSN=... node contract/with-rust-server.mjs --suites surface
HICHAT_E2E_POSTGRES_DSN=... node contract/with-rust-server.mjs --suites auth
```

The runner builds with `--release`: unoptimised bcrypt at cost 12 is slow
enough to move the rate-limit windows the auth suite measures.

## Ported and matching

- **Every one of the 346 golden routes is registered,** through the table
  generated from the Go registrations (`tools/gen-routes.mjs`; the `--check`
  runs in `.github/workflows/rust-server.yml`).
- **Routing matches Go's `net/http.ServeMux`:**
  - literal segments win over wildcards;
  - HEAD falls back to GET;
  - 405 responses carry a sorted `Allow`;
  - 307 redirects to the clean path or the trailing-slash subtree;
  - 404 uses the `text/plain` body.
- **The middleware chain matches Go:**
  - `X-Request-Id` (echoed if safe, generated otherwise, absent on WebSocket paths);
  - the security headers and the CSP, including the loopback LiveKit `connect-src` rule;
  - rs/cors 1.11.1: preflight 204, the sorted header list check, `Vary` ordering, credentials and exposed headers;
  - panic recovery to the Go 500 body.
- **The auth gate (`middleware.AuthMiddleware.Require`) on all authenticated
  routes**, in Go's order and with Go's messages:
  - the header checks and the JWT check;
  - a scoped token (media) is refused;
  - `ValidateSession`, including the `last_active_at` touch after a minute;
  - the user row (through the 30-second identity cache,
    `parity-notes/perf.md`), `token_version` and the platform ban.
  
  A bot token (`hb_…`) takes Go's bot path instead (`src/admin/bots.rs`).
  Routes with the platform-admin gate then pass
  `PlatformAdminMiddleware.Require`: 401 "user not found in context"
  without a user, 403 "platform admin access required" for a non-admin
  (`parity-notes/admin.md`).
- **The server gates** (`src/web.rs`, `src/servers/perm.rs`):
  `ServerMembershipMiddleware` (`{serverId}`, 403 for a non-member, 500
  "failed to check server membership") and `PermissionMiddleware.Require`
  (the OR of the member's role bits through the 5-second permission cache,
  admin passing every check, 403 "insufficient permissions", 500 "failed to
  get user roles" when a role row does not scan). Every route has a handler
  now, so no gated route answers 501 for a missing handler.
- **These endpoints are ported:**
  - `GET /api/health`, with `checks.account_asset_cleanup`
    (`parity-notes/uploads.md`);
  - `GET /api/ready`;
  - `GET /api/version` (`Cache-Control: no-store`, a per-start id);
  - `POST /api/auth/register`, `/login`, `/refresh`, `/logout`, `/logout-all`
    and `GET /api/users/me`;
  - the session list and revocation (`/api/users/me/sessions`, one session or
    `others`), password and e-mail change, `forgot-password` (with a
    provider configured it sends the reset e-mail,
    `parity-notes/email-notify-export.md`) and
    `reset-password`, MFA status and the setup, confirm, cancel, recovery-code
    and disable actions;
  - servers (`src/servers/`): my servers, one server, the role and category
    lists, and the channel list grouped by category with the member's
    effective channel permissions (role overrides, admin bypass, empty
    categories for admins only), with database/sql's scan rules for bad
    rows; category create, rename, reorder and delete, including the reorder
    body's slice decoding (`src/servers/positions.rs`, 61 vectors from Go,
    `tools/positions-vectors.go`); channel create, update, delete and
    reorder (`src/servers/channels.rs`), with the audit rows they leave
    (`src/audit.rs`: the queued writer, user snapshots, the five-second
    drain on shutdown), the redaction Go applies to validation text
    (`src/redact.rs`, 53 vectors from Go, `tools/redact-vectors.go`) and the
    removal of a deleted channel's upload files (`src/uploads.rs`,
    pkg.SafeJoin); role create, update, delete and reorder
    (`src/servers/roles.rs`), the update inside the server's ACL fence with
    Go's NOWAIT row lock and wait-and-retry; the member roster, one member
    and nickname changes (`src/servers/members.rs`), with the server-scoped
    profile audience (CanViewInServer, CanViewInServerMany) that redacts
    profile-card fields; kick, ban, unban, the ban list and timeouts
    (`src/servers/moderation.rs`), expiries stored in whole seconds as Go
    binds them; role assignment (`src/servers/member_roles.rs`) inside the
    ACL fence, replaying whichever row lock (user, role or assignment) was
    found held; channel permission overrides (`src/servers/overrides.rs`)
    with the hierarchy and channel-scoped escalation checks, a thread
    resolved through its parent; invites (`src/servers/invites.rs`): list,
    create, delete and the public preview with its cache header; server
    and channel mutes (`src/servers/mutes.rs`); reordering the server list,
    leaving, deleting (Go's cascade statement by statement under the same
    advisory locks, then the LiveKit release: a managed instance's count
    goes down, an unshared private one is removed), the LiveKit settings
    read, the server update with its LiveKit credentials and server create
    (`src/servers/lifecycle.rs`): the managed-server limit, the LiveKit
    instance (Go's least-loaded query kept whole, see below), the owner's
    new-server activity audience read from preferences
    (`users::prefs::game_activity_audience`) and every default row in one
    transaction; and joining by invite: the invite checks, membership and
    ban refusals, the default role and activity snapshot in one transaction
    under the server row lock, and the invite's use counted only after the
    join lands; server events (`src/servers/events.rs`): list, get, create,
    update, cancel and RSVP, with Go's time parsing and formats
    (`gotime::parse_rfc3339`), the compare-and-swap version, the linked
    channel hidden from a viewer who cannot read it, and the membership
    re-checked under a key-share lock in the RSVP write;
  - e-mail verification: the status, the link request (every refusal, and
    the e-mail itself when a provider is configured,
    `parity-notes/email-notify-export.md`), the single-use link with its
    per-IP limit, and `POST /api/auth/ws-ticket` (the ticket store is in
    `auth/ws_ticket.rs`; `/ws` consumes it, `parity-notes/hub.md`);
  - account status, deletion status, disable (with `reactivate` on login)
    and account deletion, which anonymizes the identity in one transaction
    as Go does, including the music-queue requester names;
  - friends and blocks (`src/social/`): the friend list, incoming and
    outgoing requests, send (with the mutual auto-accept), accept, decline
    or cancel, remove, block, unblock and the blocked list. Every database
    write Go makes is made in the same order: the friendship rows with
    `accepted_at` and `anniversary_day`, the `friend_request` inbox row and
    its read marks, the friendship e-mail jobs (with the recipient's
    verified address and `email_preferences` checks), the pending-DM
    acceptance with its `dm_request` read marks, and the block transaction
    under the same advisory lock key. The friend-request privacy rules read
    the stored preferences as Go's struct decoding does (vectors from
    `tools/social-policy-vectors.go`). The shared SocialAction limiter (20 a
    minute, 30 s cooldown) runs inside the handlers, after the account
    check, as in Go;
  - user notes (`/api/users/{userId}/note`), the download-prompt and
    welcome flags, and preferences (`/api/users/me/preferences`, in
    `src/users/`). Preferences follow Go's JSON byte for byte: the patch is
    validated as `map[string]any`, the stored document is filtered and
    re-marshalled at the top level and in `voice_settings` only on reads,
    and fully (sorted keys, number literals kept, HTML escapes) on writes,
    under the same `FOR UPDATE` transaction and the 64 KiB patch and
    256 KiB stored limits. The two decoder reads over the MaxBytesReader
    answer 413 or 400 where Go does (vectors from
    `tools/preferences-vectors.go`).
  - the profile (`src/users/profile.rs`, `showcase.rs`): the showcase
    document (`/api/users/me/profile-showcase`, its scoped copies and the
    public one), `PATCH /api/users/me/profile` and the public profile
    (`/api/users/{userId}/profile`), both behind the profile-audience rule
    (blocks, friends, shared servers and the 200-member small-server bound).
    The showcase follows Go's struct decoding (strict fields, case-folded
    keys, slices reused element by element), its encoding and Validate, with
    net/url's parser as Go 1.27.5 runs it (strict host colons); vectors from
    `tools/showcase-vectors.go`. A profile change writes the same
    `profile_update` notifications to the friends who want them, and a
    failure there is ignored as Go only logs it.
- **The auth service behind them** (`src/auth/`):
  - registration in one transaction (user, logical session, refresh row), the
    e-mail ban check, the unique-index messages;
  - login with the timing-equalizer hash, the ban and disabled-account rules,
    and the MFA login check (TOTP or recovery code, five attempts per five
    minutes);
  - refresh rotation with the expected account/session checks, the 5-second
    `REFRESH_SUPERSEDED` window and token-reuse revocation;
  - logout of the bound session, and logout-all with password and MFA
    verification;
  - the session metadata rules (`web`/`electron` else `unknown`; the user
    agent without control characters, cut to 256 bytes on a character
    boundary);
  - the login (5/2 min), registration (3/10 min), refresh (30/min) and
    device-enumeration (30/min) limiters, with `ExtractIP` and
    `TRUSTED_PROXIES`.
- **Request bodies are decoded like `encoding/json`** (`gojson.rs`, vectors
  from Go 1.26): first value only, case-insensitive keys with
  `strings.EqualFold` folding, last duplicate wins, type errors that still fill
  the other fields, invalid UTF-8 and lone surrogates as U+FFFD.
- **Database rows match Go:** the same register, login, refresh, me and wrong
  password logout-all scenario run against both servers on fresh databases
  leaves identical rows in `users`, `sessions`, `auth_sessions` and
  `account_mfa` (id lengths, the hashed refresh token in both columns,
  whole-second expiry, client type, the cut user agent, the MFA attempt row).
- **MFA, logout-all and reuse revocation, end to end** (2026-12-17, a scratch
  script run once with Go and once with Rust as the server under test; Go
  enabled MFA on both databases): identical status, message, code,
  correlation id and `Retry-After` for login without a code, a wrong code, a
  fresh TOTP (Rust decrypts the secret Go encrypted), its replay, a recovery
  code and its reuse, the 429 after five attempts, logout-all without, with a
  wrong and with a valid code, `/me` with the revoked token, and a refresh
  token reused after the 5-second window; the same `last_step`, remaining
  recovery codes, `token_version` and session counts afterwards.
- **Account security, end to end** (2026-12-17, the same scratch scenario of
  79 steps on fresh databases against each server): identical status,
  message, code, correlation id, `Retry-After` and `Cache-Control` for the
  session list (including `url.ParseQuery` edge cases in `expected_user_id`),
  revocation of one, an unknown and the other sessions, every e-mail and
  password change refusal and the MFA attempt limit they share, the
  forgot-password and reset-password limiters, expired, unknown, used and
  valid reset tokens, and the full MFA setup, cancel, confirm, recovery-code
  regeneration and disable sequence; identical rows afterwards (`users`,
  `sessions`, `auth_sessions`, `password_reset_tokens`, `account_mfa`). The
  only difference seen was the order of sessions active in the same second,
  which is by random id in both servers.
- **Account lifecycle, end to end** (2026-12-18, `contract/parity/lifecycle.mjs`,
  52 steps): identical responses and rows for account status with 56
  restrictions over two pages and the `offset` parsing edge cases, deletion
  status over 55 owned servers, disable with every body refusal (trailing
  data, a second value, over 8 KiB, type errors), login while disabled and
  with `reactivate`, deletion with unknown and case-folded fields, the
  owner, admin and application refusals, and the rows a deletion leaves
  (identity, sessions, memberships, friendships, kept bans, the asset
  cleanup queue and the rewritten music queue).
- **Friends and blocks, end to end** (2026-12-18, `contract/parity/friends.mjs`,
  79 steps): identical responses and rows for bad bodies, quoted unknown
  names, self requests, duplicates, the mutual accept, accept and decline by
  the wrong user, sender cancel, removal, every block and unblock refusal,
  the privacy rules (none, a bad type, a broken document, mixed-case keys,
  mutual friends, shared servers with overrides and a default), the
  pending-DM acceptance, the e-mail queue and the limiter. One difference is
  normalized in the script: on Windows, Go's coarse clock can report a fresh
  30-second cooldown as 31 seconds.
- **Notes, preferences and the prompt flags, end to end** (2026-12-18,
  `contract/parity/users.mjs`, 80 steps): identical responses (the raw
  preference bytes included), stored documents and per-table row counts for
  bad bodies, trailing data, oversized bodies and patches, every account
  check, note normalization and its error order, duplicate and case-folded
  keys, number literals, device-local filtering, stored documents written
  behind the server's back (unsorted, unknown namespaces, a non-object
  `voice_settings`, trailing data, `null`, invalid JSON, an array) and the
  stored-size limit.
- **The profile, end to end** (2026-12-18, `contract/parity/profile.mjs`,
  130 steps): identical responses, stored documents, notification rows and
  per-table row counts for the showcase (versions and conflicts, scopes,
  strict and case-folded decoding, trailing data, the 64 KiB limits, every
  Validate rule tried, documents written behind the server's back), the
  audience of the public showcase and profile under all three audiences, an
  unknown one and `null` preferences, blocks, scopes, missing users and bot
  viewers, and the profile PATCH (every validation error, clearing, the
  discarded `avatar_url`, taken and case-only username changes) with the
  friends' notifications as the actor and the friend opt out, and the
  member's `last_seen_at`, hidden in invisible mode.
- **E-mail verification and WebSocket tickets, end to end** (2026-12-18,
  `contract/parity/verification.mjs`, 52 recorded results, no e-mail provider):
  identical responses (with `Cache-Control: no-store`), token rows, user
  columns and per-table row counts for the status (verified, a missing
  address with a stale verification time, the cooldown, query parsing), the
  link request's body rules (4 KiB limit, trailing data, `null`, fractional
  and string generations, folded keys) and refusals, links written behind
  the server's back (unknown, expired, stale generation, changed address,
  upper-case hex, reuse), the verify limit, and ws-ticket issuing with the
  bot refusal and the limit that runs before it. The body rules are also
  checked against 82 vectors from Go (`tools/verification-vectors.go`).
  `verification-provider.mjs` repeats the link request with a dummy provider
  configured (and outbound HTTPS pointed at a closed local port): the status
  with `delivery_available`, stale generations, an address already verified,
  no address and the cooldown answer identically, and no e-mail job is
  queued. Nothing there passes every refusal, so nothing is sent.
- **Servers, roles, categories and channels, end to end** (2026-12-18,
  `contract/parity/servers.mjs`, 33 recorded results): identical responses
  for the server list (order, game-activity audience, none is `null`), one
  server (HTML escapes, optional LiveKit instance), roles and categories
  (empty lists are `null`), the channel list for an owner, a moderator, a
  plain member, a member granted view on one channel and one whose override
  both allows and denies, orphaned channels and threads left out, rows Go
  cannot scan (a BIGINT bool of 2, a NULL `user_limit`), and both gates'
  refusals. On those routes the script compares only the gate's answer;
  their handlers were ported later and have their own scripts.
- **Category writes, end to end** (2026-12-18,
  `contract/parity/categories.mjs`, 58 recorded results): identical
  responses and rows for create (the next position, a position that wraps
  past the int64 maximum, trimmed names, length and steering-character
  refusals, bodies Go rejects or reads past), update (a `null` name, other
  servers' and missing categories, rows with a NULL server or time), reorder
  (empty, foreign, unknown and repeated items, out-of-range positions) and
  delete (the category's channels lose it), behind both gates.
- **Mutes, end to end** (2026-12-19, `contract/parity/mutes.mjs`, identical
  on two runs): each duration and re-muting, unknown and missing durations
  (a plain error in Go, so 500), malformed bodies, a channel of another
  server stored as Go stores it and a missing one failing on its foreign
  key, unmuting with and without a row, and both lists with expired mutes
  hidden.
- **Server core, end to end** (2026-12-19, `contract/parity/server-core.mjs`,
  identical): reorder (valid, foreign and unknown ids, empty, `null`,
  missing id, negative, repeated and malformed items), the LiveKit settings
  of a managed, a private and no instance and for a non-admin, leaving (the
  owner refused, a member, again behind the gate) and deleting (a member
  refused; a server with messages, attachments, reactions, overrides,
  invites, bans and emojis; a managed, an unshared private and a shared
  private instance), with every table's row count after.
- **Server update, end to end** (2026-12-19,
  `contract/parity/server-update.mjs`, identical): every field, `null` and
  missing fields, the name kept untrimmed and counted in runes, steering
  characters, the AFK values, type errors, partial and blank LiveKit
  credentials, a private instance's new credentials (stored untrimmed,
  encrypted), a managed instance and no instance (both refused after the
  other fields are written, as in Go) and the admin gate.
- **Server create, end to end** (2026-12-19,
  `contract/parity/server-create.mjs`, identical, and Go identical with
  itself on a second run): validation and malformed bodies, a managed
  server without and with platform instances (one full, ties), the
  one-managed-server limit and the platform admin's exemption, a
  self-hosted instance with its defaults, five preference documents for the
  activity audience, and every row written (servers, instances, members,
  roles and assignments, categories, channels). Go's least-loaded query
  orders by its `server_count` alias, the live count of servers on the
  instance, not the stored counter (which create raises and delete
  lowers); Rust runs the same SQL, so the choice and its tie order match.
  The response carries `afk_timeout_minutes: 0` though the row holds the
  default 60, as in Go.
- **Server events, end to end** (2026-12-19,
  `contract/parity/server-events.mjs`, identical over 115 recorded
  results and the stored rows): create with every field limit, the
  one-year window, Go's lenient RFC 3339 forms (a one-digit hour, a comma
  before the fraction, a `+24:00` offset), an end that PostgreSQL rounds
  onto the start (500 from the CHECK, as in Go) and one pushed past year
  9999 (500); linked channels in another server, missing, blank and
  private (refused for a manager who cannot read it); strict bodies
  (unknown fields, trailing data, case-insensitive keys) and the 16 KiB
  limit with a declared length and chunked (413 while the first value is
  unfinished, 400 once it is; a number ending at the limit is unfinished,
  a string or literal is not, checked against Go's decoder); the list's
  limit and `before_id` paging (invalid UTF-8 reaches PostgreSQL and fails
  with 500, as in Go); update and cancel version conflicts; and RSVPs on
  scheduled, cancelled, past and foreign events. The update response
  carries the request's times at full nanosecond precision and Go's fresh
  `updated_at`, not the stored microsecond values, as in Go. The upcoming
  event notifications (`services/server_event_worker.go`) are in
  `src/notifications/server_events.rs`
  (`parity-notes/email-notify-export.md`).
- **Channel messages, slice 1** (`src/messages/`, 2026-12-20,
  `contract/parity/messages.mjs`, identical): list (the before, around and
  after cursors, the limit rules, unknown anchors), send, edit and delete,
  the event replay (`message-events`) and the delivery worker.
  - Send covers user and role mentions (unknown users, unmentionable and
    foreign roles, repeats), replies (another channel, missing target),
    E2EE sends (the metadata's mention ids as `json.Unmarshal` reads them,
    a malformed list giving none), the 999-rune limit, every refusal
    (archived thread, timeout, missing send or read permission, another
    server's channel), and `client_message_id` replays (200), conflicts
    (409) and `request_hash`, which is the SHA-256 of Go's `json.Marshal`
    of the request, so a reordered body replays.
  - The message limiter (10 per 5 seconds) runs before the body is read,
    with `Retry-After`.
  - Mention and reply inbox rows carry Go's unescaped payload. A moderated
    delete writes the `message_delete` audit row.
  - The PostgreSQL triggers fill `channel_delivery_outbox`. The worker
    claims, acknowledges and retries each row with Go's SQL: per-row
    sequence, op, recipient, ready, published and attempts all match. It
    also recovers abandoned preparations every 10 seconds and deletes rows
    published more than 7 days ago every 5 minutes. Events replay the
    message as stored at that event, plus hydrated inbox rows.
  - History seeded in SQL is listed and replayed, with exact time strings
    (fractions ending in zeros, a whole second), attachments with and
    without their optional columns, preparation slots (ready, failed,
    interrupted), reactions, a reply whose target is gone, and a delete
    that removes the bookmark, the upload file and the queued notification
    job. Live times are compared by zone and fraction form.
  - The delivery health route (`GET /api/admin/channel-delivery/health`)
    sits behind the platform-admin gate and is compared by
    `contract/parity/admin.mjs`.
  - Later slices added multipart sends (`parity-notes/multipart-sends.md`),
    live publication to WebSocket viewers and the queue waker
    (`parity-notes/hub.md`), and the rest of the message routes
    (`parity-notes/messages-core2.md`, `messages-extras.md`).
- **Path ids that unescape to invalid UTF-8, end to end** (2026-12-19,
  `contract/parity/path-ids.mjs`, identical over 229 routes with path wildcards, bot and E2EE handlers included since 2026-12-21, apart from the 30-vs-31-second clock quirk): every
  ported route with a path wildcard, called with each wildcard set to
  `%FF`, `ab%C3` and `%E2%82%20`, and, inside a server, with a real
  server and the other wildcards invalid. Go hands its handlers the raw
  bytes; a Rust String cannot hold them, so the router turns each byte of
  an invalid sequence into a NUL (`mux::path_unescape`). That keeps the
  byte length, rune count, trimming and inequality Go's handlers see, and
  PostgreSQL refuses a NUL in text as it refuses invalid UTF-8, so the
  gates and handlers that reach a query fail with 500 as in Go. The
  script reads the route table and the handler registry, so each newly
  ported route is covered without editing it.
- **Joining by invite, end to end** (2026-12-19,
  `contract/parity/server-join.mjs`, identical): unknown, empty, untrimmed
  (not trimmed, as in Go), expired and used-up codes, a limited invite
  running out, already a member, an active and a lapsed ban, a server
  without a default role (joined without a role), malformed bodies, the
  `all`, `small` and unknown activity audiences, and the members, role
  assignments, invite counts and `member_join` audit rows after.
- **Invites, end to end** (2026-12-19, `contract/parity/invites.mjs`, 34
  recorded results): create with defaults, limits, an expiry and a wrapped
  `time.Duration` (minutes past ~292 years wrap as Go's int64 does), a
  channel trimmed and scoped in the INSERT (threads, foreign and missing
  channels refused), negative values and malformed bodies; the list newest
  first with creator names, a NULL creator or limit failing it as Go's scan
  does, `[]` when empty; the preview of expired, used-up and unreadable
  invites and of a missing server; and delete. Delete takes the code alone,
  as in Go: a member who may manage invites anywhere can delete another
  server's invite. Kept for parity; worth fixing on both sides.
- **Channel permission overrides, end to end** (2026-12-19,
  `contract/parity/overrides.mjs`, 41 recorded results): the list (`[]`
  when empty, foreign and missing channels), upserts, allow=0 and deny=0 as
  a delete, overlapping, non-overridable and negative bits (Go's 500),
  hierarchy for managers, ADMIN actors and the owner, escalation checked
  against the actor's own channel permissions (an override reducing them,
  a thread taking its parent's), foreign and missing roles, malformed
  bodies, and deletes with a missing row as 404.
- **Role assignment, end to end** (2026-12-19,
  `contract/parity/member-roles.mjs`, identical on two runs): adds, removes,
  duplicates and the default role kept; a refused list writing nothing;
  foreign, unknown and empty role ids; positions, permissions the actor
  lacks and ADMIN actors; the owner, equals, self, non-members and a missing
  user; empty, `null` and malformed lists and the repeated-key slice reuse
  (decoder checked against Go vectors, `tools/roleids-vectors.go`); the
  audit rows, a role name with `"` and `\` among them.
- **Moderation, end to end** (2026-12-19, `contract/parity/moderation.mjs`,
  58 recorded results, identical on three runs): kick (membership, event
  RSVPs and role assignments removed; a non-member and a missing user 404),
  ban (temporary and permanent, re-bans, a non-member banned without a
  membership, a missing user, the reason escaped twice in the audit
  metadata), the ban list (expired bans hidden, a NULL reason failing it,
  `null` when empty), unban (expired rows too), timeouts (apply, extend, a
  non-member, a missing user's FK failure as 500, lift twice) and every
  refusal, with the stored expiry checked to whole seconds.
- **Member reads and nicknames, end to end** (2026-12-19,
  `contract/parity/members.mjs`): the roster and one member as five
  viewers (a friend, a friends_only target, a two-way block, a
  small_servers target, a member with no preferences row, an unreadable
  audience that fails the roster), nicknames (NULL, "", set), active and
  expired timeouts, the invisible-mode last-seen, a non-member and a
  missing user, bot viewers (401 after the lookup), and nickname changes
  (self, MANAGE_NICKNAMES, clears, every refusal) with their audit rows.
- **Role writes, end to end** (2026-12-19, `contract/parity/roles.mjs`, 68
  recorded results, identical on two runs): create (the shift of every
  non-default role to make room at position 2, escalation, names, colors,
  permission ranges, bodies Go rejects), update (hierarchy, escalation, the
  Owner role's locks, ADMIN counting as MANAGE_ROLES, the default role),
  reorder (Owner and default roles refused, the actor's ceiling, an owner
  moving anything) and delete, with the audit rows and final role table.
- **Channel writes, end to end** (2026-12-18,
  `contract/parity/channels.mjs`, 68 recorded results, identical on two
  runs): create (the next position per category, uncategorized channels
  always at 0, the voice bitrate, the one-audit-channel rule and the list
  error that skips it, category checks, refused names, types and topics,
  bodies Go rejects), update (renames, topics, category moves, the voice
  bitrate and user limit Go answers with but does not store, the audit
  channel's rename lock), reorder (moves to and out of categories, empty,
  negative, duplicate and redacted ids, foreign channels and categories)
  and delete (the audit channel refused; messages, bookmarks, inbox rows,
  queued notification jobs and the entrance switch; upload files removed
  inside the upload directory and left outside it, an empty directory
  removed), plus every audit row (event, metadata quoting, the actor
  snapshot with HTML escapes).
- **Rollback direction:** state written by Rust is accepted by Go on the same
  database: an MFA secret set up and confirmed through Rust (TOTP and
  recovery-code login, MFA status, disable), a password changed through
  Rust, and one set through Rust's reset-password.
- **The scripts behind these runs** are in `contract/parity/`: `rows.mjs`
  (database rows), `mfa-login.mjs` (Go enables MFA, the server under test
  serves it), `account.mjs` (the account-security scenario) and `reverse.mjs`
  (Rust writes, Go reads), `lifecycle.mjs` (account status, disable,
  deletion), `friends.mjs` (friends and blocks), `users.mjs` (notes,
  preferences, prompt flags), `profile.mjs` (showcase, audience, profile
  update), `verification.mjs` (e-mail verification, ws tickets),
  `verification-provider.mjs` (the same with a dummy provider),
  `servers.mjs` (server reads and gates), `categories.mjs` (category
  writes), `channels.mjs` (channel writes, audit rows, upload cleanup) and
  `roles.mjs` (role writes), `members.mjs` (member reads, nicknames),
  `moderation.mjs` (kick, bans, timeouts), `member-roles.mjs` (role
  assignment), `overrides.mjs` (channel overrides), `invites.mjs`,
  `mutes.mjs`, `server-core.mjs`, `server-update.mjs`,
  `server-create.mjs`, `server-join.mjs`, `server-events.mjs`, `path-ids.mjs`, `maintenance.mjs`, `startup.mjs` and `messages.mjs`; the last twenty-three use the shared `harness.mjs`. Run each against both servers and diff.
- **Limiter order:** the device-enumeration and refresh limiters run before
  the auth gate, as Go wraps the gated handler with them.
- **Startup matches Go:**
  - the database connection rules (verify-full TLS, `application_name=hichat`, UTC);
  - the backend ownership lock (`pg_try_advisory_lock(7341982, 30)`), with handoff, wait and fail-closed behaviour tested against a running Go server;
  - the maintenance sweep (`src/maintenance.rs`, 2026-12-19,
    `contract/parity/maintenance.mjs`, identical): at boot and hourly,
    expired refresh-token sessions and link-preview rows older than a week
    (cut to the second, as Go binds it) are deleted, and the read-only
    orphan census logs each table with orphaned rows. Seeded orphans
    never reach the census on either server, since the startup repair
    (next item) deletes them first. Go's data-export purge in the same
    sweep is `export::purge_expired` (`parity-notes/w2-misc.md`);
  - Go's startup steps (`src/startup.rs`, 2026-12-19,
    `contract/parity/startup.mjs`, identical over three restarts), in
    Go's order before anything is served: `repairCorruptIDs`,
    `repairOrphanedServerData` (all 29 statements), the orphaned
    soundboard, entrance and cosmetic clean-up with their upload files
    (same URL-shape rules, so a foreign prefix or an unexpected name
    keeps its file), `resetStalePresence`, `purgeExpiredNotifications`
    (90 days, bound to the microsecond as pgx does), `seedPlatformLiveKit`
    (create with Go's zero values, `auto_switch_enabled=0`; later boots
    keep the credentials, or re-encrypt the rotated one and sync the
    URL; servers without an instance are linked) and
    `bootstrapPlatformAdmin` (never a bot, never once an admin exists).
    Each statement runs on its own and a failure only logs, as in Go.
    Go's data-export purge and archive restart run between the
    notification purge and the LiveKit seed, as in Go
    (`export::purge_expired`, `parity-notes/w2-misc.md`).

- **Formats verified against vectors from Go's own code**
  (`tools/*-vectors.go`, in `cargo test`):
  - bcrypt, ported from x/crypto: `$2a$`, the 72-byte rule, Go's lenient parsing;
  - AES-256-GCM secrets;
  - the E2EE backup HMAC;
  - TOTP (6/8 digits, ±1 step);
  - HMAC JWT validation with zero leeway;
  - access and media token issuance: byte-identical to golang-jwt over `models.TokenClaims`;
  - refresh and media `Set-Cookie` values, and the `X-HiChat-Client` SameSite rule.

- **Migrations** (`migrate.rs`): proven against PostgreSQL 18 on 2026-12-17.
  - A database migrated by Go and one migrated by Rust have identical
    `pg_dump --schema-only` output (9254 lines).
  - The same 56 ledger rows.
  - The same seed rows, apart from their `created_at` time.
  - Cross-start both ways: Rust on the Go database applies 0 new migrations,
    Go on the Rust database leaves the ledger at 56 and the schema unchanged.
- **The PostgreSQL 18 check** passed on the same runs.
- **Pool rules:** `POSTGRES_MAX_OPEN_CONNS` and the idle timeout are applied.
  `POSTGRES_MAX_IDLE_CONNS` is validated like Go but not applied, because sqlx
  has no idle-count cap. A pooled connection is pinged on checkout only
  after more than a second idle, as pgx does (`parity-notes/perf.md`).

Surface suite: **638 / 638** exchanges match. Auth suite: **43 / 43**. These
are the numbers `parity-notes/perf.md` records for commit 5c6f6b63; they
were not re-run for this revision of the file. Earlier revisions recorded
628 / 638.

## Known differences

The list at the top of this file is the index. This section explains the
differences that have no note of their own.

### What still answers 501

| Request | Go | Rust | Explained in |
|---|---|---|---|
| Feedback create and replies with a multipart body | ticket or reply with attachments | 501 after the limiter | `parity-notes/admin.md` |
| `Report.CreateReport` with a multipart body | report with evidence files | 501 | `parity-notes/admin.md` |
| `Report.CreateReport` with source kind `dm` or `group` | report | 501 | `parity-notes/admin.md` |
| `Gif.Trending` and `Gif.Search` with `KLIPY_API_KEY` set | Klipy results | 501 (400 for a search without `q`, as in Go) | `parity-notes/uploads.md` |
| `/api/uploads/...` with an `hb_` bot token in `Authorization` | the file, when the bot may read it | 501 | `parity-notes/uploads.md` |
| `POST /api/auth/logout-all` with a bot token | `LogoutAllDevices` | 501 | review finding 2 |

A 501 is deliberate: an unported path never answers with a guess.

### Differences not visible in the contract

- **Audit snapshots** read the user with the auth repository's column list,
  which is narrower than Go's userRepo.GetByID; a user row with a NULL that
  only Go scans would give Go no snapshot and Rust one.
- **A message edit's `edited_at` in the response** is Go's in-memory
  `time.Now()`, printed in the process's local time zone with nanoseconds.
  Rust prints the same instant in UTC (`Z`). The stored value, and every
  later read, are identical. The Docker image runs in UTC, where the two
  forms are the same.
- **Audit and 5xx log rows** (ported 2026-12-21, `contract/parity/applog-http.mjs`,
  `applog-copy.mjs`): failed and suspended logins, token reuse, wrong
  current passwords, the 5xx "server error" records and the service
  warn/error lines reach `app_logs` as in Go. The `err` text can still
  differ; see `parity-notes/logging.md`.
- **A body past a MaxBytesReader limit** makes Go close the connection after
  the reply (`Connection: close`), whatever the status: the 413s and, for
  example, the 400 of an e-mail verification body over 4 KiB. A Rust
  handler does not add that header. Rust adds it only where a gate, the
  router or the E2EE group-session limiter answers while the body is still
  unread (`web::finish_unread`,
  `parity-notes/w2-misc.md`).
- **`%q` in "user … not found"** escapes what `unicode.IsPrint` rejects;
  Rust's table covers controls, separators, format and private-use
  characters but keeps unassigned code points, which Go escapes.
- **Row-lock contention** (the NOWAIT retry in role update and role
  assignment) is ported but not exercised by a parity script.

### Closed since the first slices

Earlier versions of this file listed these as differences. They are ported
now; the files in brackets are in `parity-notes/`.

- The WebSocket hub, `/ws`, the bot gateway and the hub events of the REST
  domains, `audit_event` and `profile_audience_invalidated` included
  (`hub.md`, `hub-rest.md`, `multipart-sends.md`).
- Disconnects after a revocation, for the socket and for voice
  (`hub-rest.md`, `voice.md`).
- Live publication of message events and the queue waker (`hub.md`).
- The 30-second user cache, the 5-second permission cache and the
  30-second channel permission cache, with Go's invalidation points
  (`perf.md`).
- Voice state: a deleted voice channel, a sanctioned member, an override
  change and a removed membership now reach the voice module (`voice.md`,
  `voice-gaps.md`).
- Game activity and game join (`game.md`).
- The platform-admin gate and bot tokens (`admin.md`), bot accounts
  (`w2-misc.md`), the application registry and game grants (`w3-bots.md`).
- E-mail: password reset, verification, the delivery worker, unsubscribe
  (`email-notify-export.md`).
- Uploads, the account asset cleanup and its `/api/health` check
  (`uploads.md`), multipart message sends (`multipart-sends.md`), file
  serving (`files.md`).
- The LiveKit webhook, voice tokens and the LiveKit admin routes
  (`voice.md`), the music routes without audio (`music.md`).
- Data export with its archive worker, hard deletes, ownership transfer,
  application removal, diagnostics, campaigns, E2EE and the spam inbox
  (`w2-misc.md`).

## Background jobs

`main.rs` starts these: the backend ownership watch, the audit writer, the
app log writer and purge, the readiness check, the maintenance sweep, the
limiter and cache sweeps, the queue waker, channel and DM delivery, the DM
upload cleanup, the channel message notification worker, message
reminders, server event notifications, friend anniversaries, e-mail
delivery, the account asset cleanup, the voice usage delivery worker, the
LiveKit metrics collector and the game activity ticker. The voice module
runs the orphan sweep and the AFK checker (`parity-notes/voice.md`), and
the export module runs the archive worker (`parity-notes/w2-misc.md`).

Go jobs with no Rust counterpart: the runtime stats logger with its
telemetry rollup, the backup service (`parity-notes/admin.md`), the music
worker bridge and the music network probe (`parity-notes/music.md`), and
the online-friend notifier (`parity-notes/hub.md`). Decide each one before
cutover; none may be dropped silently.
