# Rust server parity with the Go server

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
  - the user row, `token_version` and the platform ban.
  
  Routes with the platform-admin gate pass the auth part and then answer 501
  until that domain is ported.
- **The server gates** (`src/web.rs`, `src/servers/perm.rs`):
  `ServerMembershipMiddleware` (`{serverId}`, 403 for a non-member, 500
  "failed to check server membership") and `PermissionMiddleware.Require`
  (the OR of the member's role bits, admin passing every check, 403
  "insufficient permissions", 500 "failed to get user roles" when a role row
  does not scan). A gated route whose handler is not ported answers 501
  after both gates.
- **These endpoints are ported:**
  - `GET /api/health` (see the gap below);
  - `GET /api/ready`;
  - `GET /api/version` (`Cache-Control: no-store`, a per-start id);
  - `POST /api/auth/register`, `/login`, `/refresh`, `/logout`, `/logout-all`
    and `GET /api/users/me`;
  - the session list and revocation (`/api/users/me/sessions`, one session or
    `others`), password and e-mail change, `forgot-password` (see below) and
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
  - e-mail verification: the status, the link request (every refusal; the
    e-mail itself is listed below), the single-use link with its per-IP
    limit, and `POST /api/auth/ws-ticket` (the ticket store is in
    `auth/ws_ticket.rs`; `/ws` will consume it);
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
  refusals on routes whose handlers are not ported yet.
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
  event notifications (`services/server_event_worker.go`) are not ported;
  they go with notifications.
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
    is wired but untested: it sits behind the platform-admin gate, which
    returns 501 until the admin domain is ported.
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
    sweep goes with the export domain;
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
    Go's data-export purge and archive restart, between the notification
    purge and the LiveKit seed, go with the export domain.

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
  has no idle-count cap.

Surface suite: **628 / 638** exchanges match. Auth suite: **43 / 43**.

## Known differences (not yet ported)

| Exchange | Go | Rust today | Closes with |
|---|---|---|---|
| `/api/health` `checks.account_asset_cleanup` | job status object | absent | the account asset cleanup job |
| `forgot-password` with e-mail configured (`RESEND_API_KEY`, `RESEND_FROM`, `APP_URL`) | reset e-mail sent | 501 | the e-mail domain (Resend sender); without e-mail both answer 400 |
| E-mail verification request with e-mail configured, past every refusal | token row stored, link sent | 501, nothing stored | the e-mail domain; without e-mail both answer 503, and every refusal before the send matches (`verification-provider.mjs`) |
| Public handlers: email unsubscribe, uploads, LiveKit webhook, stats, `/ws`, bot gateway | real responses | 501 | each domain's port |
| Authenticated routes whose handler is not ported | handler | 501 after the auth, membership and permission gates | each domain's port |
| Routes behind the platform-admin gate | handler | 501 after the auth gate | the admin domain |
| Bot tokens (`hb_…`) | bot user | 501 | the bot domain |
| Multipart message sends (attachments) | message with files | 501 after the message and upload limiters | the uploads domain |

These differences are not visible in the contract:

- **A deleted voice channel's live state.** Go clears the channel's
  in-memory voice states, screen shares, force-move grants and music bots
  and evicts its LiveKit participants. Voice is not ported, so Rust has none
  of that state to clear (`Hub::voice_channel_deleted` marks the call).
- **No permission cache.** An override change invalidates Go's channel
  permission cache and, through it, rechecks who may stay in a voice
  channel; Rust has neither (`Hub::channel_permissions_changed` marks the
  call).
- **A sanctioned member's live state.** Kick, ban and timeout disconnect
  the member from voice, and kick and ban drop the hub's subscription and
  game-activity grants; none of that state exists in Rust yet
  (`Hub::member_sanctioned`, `Hub::membership_removed` mark the calls).
- **Audit snapshots** read the user with the auth repository's column list,
  which is narrower than Go's userRepo.GetByID; a user row with a NULL that
  only Go scans would give Go no snapshot and Rust one.
- **No 5-second permission cache.** Go's `PermissionMiddleware` keeps a
  member's effective permissions for up to five seconds (invalidated on
  role writes). Rust reads the roles on every gated request, so a role
  change made outside the server applies at once; the parity scenarios make
  their role changes before the first gated request.
- **A message edit's `edited_at` in the response** is Go's in-memory
  `time.Now()`, printed in the process's local time zone with nanoseconds.
  Rust prints the same instant in UTC (`Z`). The stored value, and every
  later read, are identical. The Docker image runs in UTC, where the two
  forms are the same.
- **No live publication of message events yet.** The delivery worker drains
  the outbox exactly as Go does, but with no WebSocket hub there are no
  viewers to send to. Go's queue waker (PostgreSQL `LISTEN`) is not ported
  either: the worker finds committed work by its 0.5 to 2 second poll, or
  at once for sends made by this process.
- **No 30-second user cache in the gate.** Rust reads the user row on every
  request, so it is never staler than Go; Go can serve a user record up to
  30 seconds old.
- **Audit rows:** Go writes failed logins, suspended-account logins, token
  reuse and password changes with a wrong current password to `app_logs`; Rust writes them to stderr until the app log service is
  ported.
- **5xx log rows:** Go's error-level log handler also stores every 5xx
  response's "server error" line (with the request id, path and error
  text) in `app_logs`; Rust writes it to stderr. It closes with the same
  app log service port.
- **No WebSocket or voice disconnects** after a revocation (there is no hub
  yet); the revocation itself is the same transaction as Go's.
- **WebSocket events are dropped** until `/ws` is ported, since no client
  can be connected (`src/hub.rs` marks each call site): `friend_request_create`,
  `friend_request_accept`, `friend_request_decline`, `friend_remove`,
  `user_block`, `user_unblock`, `dm_request_accept`, `notification_create`,
  `notification_read`, `preferences_changed`,
  `profile_audience_invalidated`, `member_update`, `category_create`,
  `category_update`, `category_reorder`, `category_delete`,
  `channel_create`, `channel_update` (Go's per-viewer channel event),
  `channel_delete`, `channel_reorder`, `role_create`, `role_update`,
  `role_delete`, `roles_reorder`, `member_update`, `member_leave`,
  `server_delete` (to a removed or leaving member and to a deleted
  server's members), `server_update`, `server_create` (to the owner or
  joiner), `member_join`, `member_timeout`,
  `member_timeout_remove`, `channel_permission_update`,
  `channel_permission_delete` and `audit_event`, the hub's cached user
  info after a profile change, and the game-activity reconcile after a
  relationship or preference change. Go's lookup of the viewers that
  `profile_audience_invalidated` goes to only reads, so it is skipped (in
  the profile update too, where Go fails the update with a 500 when that
  lookup fails; Rust cannot fail there); the old and new audience of a
  preferences update are still parsed, and a bad stored audience fails it
  with a 500 as in Go.
- **The authenticated user is read per request.** Go's auth middleware
  caches the user and drops the entry on a profile update; a change written
  behind its back (`is_bot`, a ban flag set in SQL) shows only once the
  entry goes. Rust reads the row each time, so it is never stale, at the
  cost of one primary-key read per request (weigh it in the Phase 2 latency
  gate). Through the API both servers show a profile change at once.
- **A body past a MaxBytesReader limit** makes Go close the connection after
  the reply (`Connection: close`), whatever the status: the 413s and, for
  example, the 400 of an e-mail verification body over 4 KiB. Rust keeps the
  connection.
- **`%q` in "user … not found"** escapes what `unicode.IsPrint` rejects;
  Rust's table covers controls, separators, format and private-use
  characters but keeps unassigned code points, which Go escapes.

A 501 is deliberate: an unported handler never answers with a guess.

## Not done yet, in order

1. `/ws` consumes the tickets issued here; it is ported with the WebSocket
   hub.
2. The rest of the user domain goes with the other domains: avatars,
   banners and wallpapers with uploads;
   cosmetics, entrance sounds, notifications, reminders, saved messages,
   spam, media labels, exports, devices and badges go with their domains.
3. Servers, roles and channels are done: category, channel and role
   writes, members, nicknames, kicks, bans, timeouts, role assignment,
   channel overrides, invites, mutes, server create, join, reorder, leave,
   delete, update, the LiveKit settings and server events. Row-lock contention (the NOWAIT retry in role update and role
   assignment) is ported but not exercised by a parity script.
4. Go's background jobs. Rust runs the backend ownership watch, the
   audit writer, the readiness check and the in-memory limiter sweeps.
   Not yet: the data-export purge and archive restart (in the
   maintenance sweep and at startup), the account asset cleanup, the runtime stats
   logger and telemetry rollup, the app log writer and purge, the backup
   service, the LiveKit metrics collector, the queue waker, DM delivery
   (channel delivery is ported), the DM upload cleanup, message reminders, channel
   message notifications (next), server event notifications, friend anniversaries,
   e-mail delivery, the voice usage and activity writers, the game
   activity tracker, the music worker bridge and the WebSocket hub. Each
   goes with its domain; none may be dropped at cutover.
5. Then the domains in plan order: the rest of messages (the channel
   notification worker, reactions, pins and read state, saved messages,
   reminders, search and threads, link previews), DMs, groups and E2EE, the WebSocket hub, uploads, email, notifications, export, admin, bots, voice, music.
