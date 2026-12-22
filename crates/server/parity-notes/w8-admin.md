# Admin and account details (wave 8, review fixes in wave 10)

Branch `server/w8-admin`, on 95968634, ported three items of the "Open
differences" list. Branch `server/w10-admin`, on bbe653af, fixes what the
review of that branch found; the section "Review fixes" lists them. Both
are compared with the Go binary by `contract/parity/w8-admin.mjs`.

## What was ported

### 1. The platform-ban notice e-mail

Go: `services/admin_user_service.go:81` (`PlatformBanUser`, the notice at
line 115), `pkg/email/email.go:147` (`platformBanHTML`) and `:275`
(`SendPlatformBanNotification`).
Rust: `src/admin/users.rs` (`ban`), `src/email/mod.rs`
(`send_platform_ban`).

- **When.** After the ban is stored, the messages are deleted (if asked),
  the user's voice session is ended, the sockets are closed and the auth
  cache is dropped, in that order (`admin_user_service.go:110-113`). The
  handler waits for the voice session to end before it goes on. So the
  answer waits for the provider, as in Go.
- **Conditions.** All three must hold: the request has a non-empty
  `reason`, the target row has an e-mail address (not NULL), and an e-mail
  sender is configured (`RESEND_API_KEY`, `RESEND_FROM` and `APP_URL`). An
  address that is the empty string still counts as an address: both
  servers send to `""`.
- **To whom.** The banned user's address only.
- **Content.** One language (English, the `mqvi` template; Go has no
  second one). From `mqvi <RESEND_FROM>`, subject
  `Your Account Has Been Suspended — mqvi`, an HTML body with the reason
  passed through `html.EscapeString`, no text part.
- **A failed send.** The ban stands and the answer is still
  `200 {"message":"user banned"}`. One error record goes to `app_logs`:
  component `service.admin_user`, message
  `failed to send ban notification email`, with `target_id` and
  `err = "failed to send platform ban notification: <provider error>"`.
- **A 2xx answer without an id** is a success (Go ignores the response).

Two things in the same code were wrong and are fixed with it:

- **The sibling notices' log text.** The hard-delete and server-delete
  failure rows carried Rust's debug form of the error
  (`Failed("[ERROR]: boom")`). They now carry Go's text
  (`failed to send account delete notification: [ERROR]: boom`,
  `failed to send server delete notification: …`). `SendError::text` and
  `wrap` in `src/email/` do it for the three admin notices.
- **The Resend request was not sent the way Go sends it.** resend-go
  hands net/http a body with no length, so Go sends
  `Transfer-Encoding: chunked` with the whole JSON document as one chunk.
  Rust sent `Content-Length`. `src/email/resend.rs` (`request_bytes`) now
  writes the chunked form. This applies to every e-mail the server sends.
  It was found by this script's first run and checked against the raw
  bytes of both servers (a raw TCP listener, a short and a 42 KB body):
  the requests are byte-identical except for Rust's `Connection: close`
  line, which `email-notify-export.md` already lists.

### 2. `last_activity` in the admin user and server lists

Go: `services/livekit_admin_service.go:267` (`ListServers`), `:320`
(`ListUsers`), `:342` (`getActiveVoiceServerIDs`), `:365`
(`getActiveVoiceUserIDs`).
Rust: `src/admin/users.rs` (`list_users`, `list_servers`,
`active_voice_users`, `active_voice_servers`, `voice_now`).

- A user with a live voice session gets `last_activity` = now. A server
  gets it when at least one voice session sits in one of its channels.
- "Now" is written as `time.Now().UTC().Format("2006-01-02 15:04:05")`,
  for example `2026-12-22 14:05:09`. That is not the RFC 3339 form of the
  stored value (`2025-05-01T09:00:00Z`). Go sends both forms in the same
  list and so does Rust.
- The server of a session comes from the channel row, one read per
  distinct channel (`channelRepo.GetByID`). A channel row that is gone or
  cannot be read is skipped: its server keeps the stored value, the user
  in it still counts as active.
- The time is taken once per request and only when somebody is in voice.
- Voice state is read from `crate::voice::get().all_states()`.

**Sort order and filters.** Neither route takes a query parameter in Go
(`handlers/admin.go:202`, `:307`), and both lists are ordered by
`created_at DESC` in SQL. Nothing on the server sorts or filters by
`last_activity`, so there was nothing to port there; the raised value
does not move a row.

### 3. `AnonymizeMusicRequester`

Go has two parts, and the first was already ported:

- **The statement**, inside the retirement transaction:
  `repository/music_requester_privacy.go:180` (`anonymizeMusicRequesterTx`,
  called from `anonymizeIdentityTx` for both account deletion and
  application removal). Rust already had it:
  `src/auth/anonymize.rs:259` (`anonymize_music_requester`), called at
  `:139` from `anonymize_identity`, which `src/ownership/mod.rs` also uses
  for application removal. Nothing was added to `src/music/repo.rs`: there
  is no further statement.
- **The service call**, after the commit:
  `services/music_requester_privacy.go:163` (`AnonymizeMusicRequester`),
  called from `services/auth_anonymization.go:51` (`DeleteAccount`) and
  `services/auth_application_removal.go:45` (`RemoveApplication`). It
  rewrites the copies the running server holds (live bots and the paused
  queues loaded at startup) and sends a fresh `music_bot_state` to the
  voice audience of every channel that showed the name. The Rust function
  existed (`Service::anonymize_requester` in `src/music/service.rs`) but
  nothing called it. Now:
  - `src/auth/music_retirement.rs` (new) is Go's
    `MusicRequesterRetirementObserver`: a process-wide observer set once
    at startup.
  - `src/main.rs` installs the music service as the observer, as
    `account_security_wiring.go:74` does.
  - `src/auth/account.rs` (`delete_account`) calls it after the cache,
    socket and voice revocation and the `group_dm_refresh` broadcast.
  - `src/ownership/mod.rs` (`remove_application`) calls it after the
    application's revocation.
  - The revocation is `account::after_bound_session_revocation` (Go's
    `afterBoundSessionRevocation`, `auth_sessions.go:364`): the cached
    identity, the sockets, then the voice session, and it waits until the
    voice session is gone. The password change, the password reset and the
    account disable use the same function, as they do in Go.
  - The request waits for the publication, as in Go, for at most Go's time
    limits (below). Nothing a client does stops it: every handler runs in
    its own task (`web::gate`, `w6-conn.md`), and Go runs the publication
    on `context.Background()`.
  - A refused deletion or removal does not call it.

**The time limits of the publication** (`Service::anonymize_requester`,
`src/music/service.rs`). The publication holds the write fence that every
state read and state broadcast waits on, so Go bounds it twice:

- One `sessionRepoTimeout` (5 s) for the state reads and identity lookups
  of all affected channels together (`music_requester_privacy.go:203`).
  When it is over, a channel that still needs its lookup is skipped with
  one `service.musicbot` error record, `sanitize retired music publication`
  (or `publish retired music requester` when the state read itself needed
  the database), with
  `err = "read music requester privacy: context deadline exceeded"`. A
  lookup that the deadline cuts off mid-query gets pgx's text instead,
  `…: timeout: context deadline exceeded`.
- One more 5 s inside each audience broadcast (`music_audience.go:77`):
  the channel read and each listener's membership and permission reads
  stop there, without a log record. Listeners already reached keep their
  frame.

So a database that stalls costs the deletion or removal request about
five seconds per channel that reached its broadcast, and never more. The
voice session of the retired identity is gone before any of this starts.

**What a read shows afterwards, on both servers** (same output):

- `GET …/music/state` shows `requested_by_name: "Deleted User"` for the
  retired requester's tracks and the other names unchanged, for the owner
  and for a listener, right after the retirement and after a restart.
- `music_sessions.queue_json` holds the rewritten entry (keys in sorted
  order, as Go's map encoding leaves it) and the other entries as stored.
- The voice audience of an affected channel receives one
  `music_bot_state` with the tombstoned queue. A listener in another
  channel, a member outside voice and the retired user receive none.
- Before this change the Rust server sent no such frame. The reads were
  already right, because every read applies the `deleted_at` tombstone.

## Review fixes (wave 10)

The review's points and what was done:

1. **A ban and a retirement did not wait for the voice session to end.**
   Go's `voiceKit.DisconnectUser` returns with the voice state removed and
   the leave handed to the voice fan-out; `hub::publish::disconnect_user`
   only starts that in a task. Fixed in `admin/users.rs` (`ban`: the voice
   session first, then the sockets, Go's order) and in
   `account::after_bound_session_revocation` (deletion, application
   removal, password change and reset, disable). The comments that claimed
   the old code already did this are corrected.
   - What a listener can see of this is limited, on Go too: voice frames
     go through the fan-out worker (`voice_state_fanout.go:98`, Rust
     `voice/state.rs:198`), while `group_dm_refresh` and `music_bot_state`
     are queued by the request itself. Where a leave lands between those
     two is therefore timing on both servers. What Go fixes, and Rust now
     too, is that the voice state is gone when the next step starts and
     when the request is answered.
2. **The publication had no time limit.** Fixed, see "The time limits of
   the publication" above.
3. **`remove_application`'s runtime effects after the commit.** They run
   in Go's order (permission caches and voice recheck, cached identity,
   sockets, voice session, publication). The reviewer's concern that a
   client hanging up could skip the publication is closed by `web::gate`:
   the handler is its own task.
4. **The parity script sorted the frames and could pass with nothing
   compared.** Fixed, see below.
5. **Stale text.** The "Not called yet" comment and `#[allow(dead_code)]`
   on `anonymize_requester` are gone; `admin.md` and `music.md` no longer
   list the three items as open.

## How it was verified

`contract/parity/w8-admin.mjs`, Go on 9660 and Rust on 9670, fakes on
9664/9674 (Resend) and 9668/9678 (LiveKit). **Result then: identical except
the `undecodable2xx` key** (see "What still differs"). Three Go runs gave the
same bytes. Since the e-mail client moved onto `gohttp` and its 2xx decode onto
`email/godecode.rs` (`server/w12-net`; 8bd70514 still had the old `scan_first`
`decoder_read`) the `undecodable2xx` key is identical too (w13 run on 9740/9741, fakes 9744-9749).

Run against the build before the fixes (bbe653af), the same script
differs in the time-limit case as well: the deletion answers after 14 s
(when the script gives up and releases the lock) instead of about 5 s,
both listeners then get a `music_bot_state`, and no log record is
written. The reads right after a ban and a deletion in voice do not
differ on that build: its separate task nearly always ran before the next
request arrived. They guard the behaviour; they did not catch the old
code, and nothing a client can observe reliably would. Since
`server/w12-misc` unit tests do (see "Follow-ups" below).

The script ends with exit code 1 and a `preconditionsFailed` list when a
voice or music precondition did not hold: the listeners are in voice, the
lists show them as active, the banned and the deleted user sat in voice,
the leave and the `music_bot_state` frames arrived, the lock was taken.
Checked by running it with every `voice_join` pointed at a channel that
does not exist: exit 1, eight preconditions named. An exception in the
script is exit 1 too.

Frames are compared per socket in arrival order, not sorted.
`group_dm_refresh`, `music_bot_state` and `music_bot_error` are one list;
voice frames are a second list, because their place between the others is
timing on Go itself (point 1 above).

It covers:

- **E-mail off.** A ban with a reason and no `RESEND_*`: no request.
- **The notice.** Refused bans (not admin, self, missing, admin target,
  bad body, already banned) send nothing. A ban with a reason containing
  `<`, `&`, quotes and non-ASCII text: the request line, the headers and
  their order, `Transfer-Encoding`, the JSON keys, from, to, subject, the
  escaped reason and the SHA-256 of the whole body. No reason, an empty
  reason, no address: nothing. An empty-string address: sent to `""`.
  `delete_messages` with a multi-line reason.
- **Failures.** The provider answering 500, 422, 429 (with rate-limit
  headers) and a non-JSON 503: the ban answers 200, the row is banned and
  the `app_logs` row is compared (level, category, message, metadata with
  `err`, component, event code, error kind, request id, count). A 200
  without an id logs nothing. The hard-delete and server-delete failure
  rows too.
- **The lists.** Non-admin 403. Nobody in voice. Three users in voice in
  two servers. The channel row of one session deleted. One user leaves.
  `last_activity` is checked by shape: Go's form within ten seconds of
  the clock is `NOW`, a stored value keeps its RFC 3339 zone and fraction
  shape, seeded 2025 values are compared as written, `null` stays `null`.
- **Music.** Two paused queues loaded at startup, one listener in each
  channel. An account with no queued track is deleted (only
  `group_dm_refresh` goes out). A wrong password on deletion and on
  removal and a stranger's removal are refused (no frame, names kept).
  The requester's account is deleted (one `music_bot_state` to the
  listener of its channel). The application is removed (one to each
  listener: it had a track in both channels). After each step: the
  frames of six sockets (`music_bot_state`, `music_bot_error`,
  `group_dm_refresh`), the state route, the stored queues. Then the
  listeners leave, and the state after a restart. `service.musicbot`
  rows in `app_logs` and every table count.
- **2xx answers that do not decode** (key `undecodable2xx`): an empty
  body, `ok`, `{"id":5}`, `{"id":` and `[]` leave the ban in place and
  write one log row each; `null` and a value followed by more text are
  successes on both servers.
- **A ban in voice.** The banned user sits in a channel with a listener.
  Read right after the answer: the voice states and the two lists no
  longer show the user. The listener's leave frame; the banned socket's
  close code (4001).
- **A deletion in voice.** The deleted requester sits in its channel:
  the voice states right after the answer, the leave frame, then
  `group_dm_refresh` before `music_bot_state` on the listener's socket.
  An application account gets no socket ticket (401 on both servers), so
  the removed application cannot sit in voice here; it goes through the
  same function.
- **The time limits.** An account with a track in both queues is deleted
  while another session holds `LOCK TABLE channels IN ACCESS EXCLUSIVE
  MODE`. The first channel's audience broadcast cannot read its channel
  row and gives up after 5 s; by then the publication's own 5 s are over,
  so the second channel is skipped with one
  `sanitize retired music publication` record. Both servers: 200 after
  about 5 s with the lock still held, no `music_bot_state`, the same log
  row (`read music requester privacy: context deadline exceeded`), the
  stored and the read queues tombstoned.

Unit tests (`cargo test --release --offline`, 321 passed):

- `admin::users::tests`: the "now" form, the stored value against a live
  session, no voice service.
- `auth::music_retirement::tests`: no observer is a no-op; the observer
  gets the id; it finishes when the caller is dropped.
- `music::service::tests::retired_requester_is_tombstoned_in_live_and_restored_copies`:
  the live-bot branch that no parity script can reach (queue, current
  track, the bot's last requester name, a paused queue; other names and
  the title untouched), and the call returning with no database behind
  it. The fields are those Go's
  `TestMusicRequesterPrivacySlowEnqueueCannotReintroduceDeletedName`
  asserts.
- `email::resend::tests::request_is_chunked_as_go_sends_it`: the request
  bytes, the chunk size in bytes and hex, the idempotency header.
- `email::tests::admin_notices_wrap_the_provider_error_as_go_does`.

Existing scripts run against both servers on the final wave 10 build,
all identical: `admin-badges-users`, `admin-delete`, `account`,
`lifecycle`, `ownership`, `hub-rest`, `voice`, `voice-gaps`, `music`,
`moderation`, `applog-http`, `bots`, `email`, and `mfa-login` (Go enables
MFA, then each server in turn serves the logins). `reverse` (Rust writes
password, reset and MFA state, Go reads it) passes.

`cargo clippy --release --offline --all-targets -- -D warnings` and
`cargo fmt --check` are clean.

## Follow-ups (`server/w12-misc`)

From the verification of this wave:

- **The voice-disconnect await now has checks that fail without it.**
  `account::after_bound_session_revocation` is `revoke_bound_sessions`
  with the voice service passed in, and the ban's three steps are
  `admin::users::end_banned_sessions`. `the_voice_session_is_gone_when_
  revocation_returns` and `a_ban_ends_the_voice_session_before_it_goes_on`
  seat a user in a voice service of their own and check the state is gone
  when the call returns; they run on a one-thread runtime, where a
  disconnect left to a task of its own has not run yet. Both fail when the
  `.await` is replaced by `tokio::spawn` (checked).
- **The two time limits of the requester anonymisation now have checks
  that fail without them** (`music::service::tests`, on a fake database
  that lets the pool log in and then never answers a statement):
  `the_channels_share_one_deadline` (two channels whose requester reads
  hang take 5 s together, the second failing at once; with a deadline per
  channel it takes 10 s, checked) and `the_broadcast_has_its_own_time_limit`
  (a channel touched only through the bot's last requester: its
  publication is cut at 5 s; without that limit the call waits for the
  pool's 30 s, checked). The tests live in `music/service.rs`; the code
  under test is unchanged.
- **Found on the way:** `music::repo::sanitize_pool` took a pooled
  connection before `sanitize` looked at the tracks (fixed in wave 13, see
  below).
- **`mfa-login` and `reverse`** take other arguments than the one-server
  scripts: `mfa-login.mjs <go-exe> <exe> <port>` (Go always enables MFA;
  the second binary is the server under test) and `reverse.mjs
  <writer-exe> <reader-exe> <port>`. Their header comments now give the
  exact runs: `mfa-login` Go/Go against Go/Rust; `reverse` Go/Go against
  Rust/Go and Go/Rust. They were not rerun in w12 (the fixture's client
  certificates were gone then); wave 13 ran them, see below.

## Wave 13 (`server/w12-misc` on 8bd70514)

- **The undecodable 2xx answer is settled on the base.** The review's
  point (Rust logged `undecodable provider response`) no longer holds in
  the code this branch builds: since a5995b65 `email/resend.rs` `perform`
  (`:195-198`) words the failure with `email::godecode::decode_error`
  (`godecode.rs:18`), which gives Go's decoder texts (`EOF`, `unexpected
  EOF`, `invalid character …`, `json: cannot unmarshal …`; Go
  `admin_user_service.go:117-118`, resend-go v3.17.0 `resend.go:213`).
  `w8-admin.mjs` on this branch, Go on 9780 and Rust on 9800, one after
  the other: identical, the `undecodable2xx.logRows` included. Only the
  notes were wrong; they are fixed above. `server/w12-net` (b8d09b41,
  not merged here) goes further, with the order of a read error against a
  syntax error for a body that stalls or is reset; nothing in this note
  depends on it.
- **`sanitize_pool` asks for no connection when no track names a
  requester** (`music/repo.rs`), as `sanitizeMusicTracks` returns before
  any query (`repository/music_requester_privacy.go:69-71`). Before, the
  anonymisation's step that "reads no database" still waited for a pooled
  connection outside its deadline, up to the pool's 30 s. Check:
  `music::repo::tests::no_requester_needs_no_database` (a pool on a dead
  port: the call must succeed without a requester and fail with one;
  without the early return it fails, checked).
- **The live-bot publication is covered**
  (`music::service::tests::a_live_bot_is_marked_published_after_the_retirement`,
  Go `services/music_requester_privacy.go:222-226`): a bot in its room
  whose last requester retires is published to the channel's current
  listener over a scripted Postgres (it answers the channel, membership,
  channel and role reads by statement text), and the bot is then marked
  `published_active`. Without the mark the test fails (checked).
- **The two time-limit tests run on the test's clock.**
  `the_channels_share_one_deadline` and
  `the_broadcast_has_its_own_time_limit` use tokio's paused clock
  (`start_paused`, the `test-util` feature as a dev-dependency only in
  `Cargo.toml`): the clock moves only to the next timer when nothing can
  run, so the time taken is exactly the limits that fired, 5 s, on any
  machine. With a deadline per channel the first takes 10 s and fails;
  without the broadcast's own limit the second runs into the test's 20 s
  guard and fails (both checked).
- **Runs on this branch** (Go on 9780, Rust on 9800, each server alone,
  one after the other; outputs read, not only compared, since an empty
  or errored output is a failed run):
  - `mfa-login.mjs $GO $GO` against `$GO $RS`: identical (2214 bytes each:
    setup, confirm, ten recovery codes, the MFA_REQUIRED / MFA_INVALID
    answers, TOTP and recovery logins, replay refused, logout-all, refresh
    reuse).
  - `reverse.mjs $GO $GO` against `$RS $GO` and against `$GO $RS`: both
    identical (330 bytes: the writer's five steps, the old password
    refused, MFA required, TOTP and recovery logins, nine recovery codes
    left, disable, the reset password's login).
  - `w8-admin`: identical (118491 bytes), on the merge of 8bd70514 and on
    the final build.
  - `hub-rest`, `music`, `admin-delete`, `account`, `ownership`,
    `lifecycle`, `admin`, `admin-badges-users`, `admin-feedback`: identical
    on the final build. A first `hub-rest` run on the merge build is a
    failed run: the Go server stopped answering about 17 s in and the
    output ends in `"error": "TypeError: fetch failed"` (cause unknown;
    the Windows Application log has no fault for it). Run again alone it
    was identical.

## What still differs, and why

- **The Resend client's differences of the time** (`Connection: close`, no
  redirects, plain `http://` proxies only, so a different transport text
  after `failed to send platform ban notification: `) are gone: the client
  is `gohttp` since w9/w12 (`w9-outbound.md`). HTTP/2 is the one left.
- **A 409 `invalid_idempotent_request` answer to a notice.** Go's text is
  `…: Post "<url>": provider rejected immutable email payload`; Rust
  leaves out the `Post "<url>": ` part. The notices carry no idempotency
  key, so the provider has no reason to answer this.
- **A 2xx provider answer that does not decode** (fixed since): Go logs the
  JSON decoder's own text after `failed to send platform ban notification: `
  (resend-go `Perform`, `resend.go:205-216`): `EOF`, `unexpected EOF`,
  `invalid character 'o' looking for beginning of value`, the two
  `json: cannot unmarshal ...` texts. Rust used to log
  `undecodable provider response` for all five; `email/resend.rs` now gives
  Go's texts (`perform`, `godecode`), and the `undecodable2xx` key is
  identical.
- **The ban notice when the admin's client hangs up during the send.**
  Go sends with the request's context (`admin_user_service.go:117`), so
  the send is cancelled and one `failed to send ban notification email`
  row with `context canceled` is written, unless the provider had
  already answered. Rust has no such signal: the handler runs to its end
  in its own task (`web.rs:635`, the accepted difference of
  `w6-conn.md`), the notice goes out and no row is written. Matching it
  needs a cancellation signal from `web.rs` through the handler into the
  send: since `server/w12-net` `email/resend.rs` `send_until` cancels its
  exchange when its future is dropped (`gohttp::CancelOnDrop`), so only
  the signal from `web.rs` is missing.
- **An audience broadcast cut off by its 5 s limit after it reached a
  listener.** Go returns "sent" (`music_audience.go:88-90`) and, for an
  active bot, marks the state as published. Rust applies the limit around
  the whole broadcast (`src/music/service.rs:1880`), cannot tell how far
  it got, and counts it as not sent. The frames themselves are the same.
  It only matters for a live bot. The exact fix is to put Go's deadline
  inside `broadcast_audience` (`service.rs:2438`), which was not open to
  this change; Go's limit applies to every caller of that function, not
  only this one.
- **Not compared with Go: a live music bot.** The Rust build has no audio
  (`music.md`, `NoMedia` in `src/music/mod.rs:364`), so the retirement of
  a requester of a playing bot (`music_requester_privacy.go:174-191`: the
  current track and the bot's own user name) cannot be run against Go.
  Unit tests cover it instead: the in-memory part
  (`retired_requester_is_tombstoned_in_live_and_restored_copies`) and,
  since wave 13, the publication and the `published_active` mark
  (`a_live_bot_is_marked_published_after_the_retirement`); paused queues
  are compared by the script. The code path is the same function.
- **Other callers of `hub::publish::disconnect_user`** still only start
  the voice disconnect (`hub.rs:749-757`), where Go's is complete before
  they go on: the session revocations in `auth/mod.rs:554` and `:720` and
  `auth/handlers.rs:411`, the admin hard delete
  (`admin/hard_delete.rs:312`) and the bot account paths
  (`bots/mod.rs:263`, `:496`). Those files were not open to this change.
  `Voice::disconnect_user` never yields (`voice/state.rs:1454`), so the
  helper in `hub.rs` could finish it before it returns and close all of
  them at once.

## Stale text left in files this task may not edit

- `src/music/service.rs:2913`: `strip_requester` still carries
  `#[allow(dead_code)]`. It is used now.

## Lines of PARITY.md "Open differences" that can be removed

Under "Go features with no Rust counterpart":

```
- **The platform-ban notice e-mail** is not sent. (`admin.md`)
- **Admin user and server lists** do not raise `last_activity` to "now" for
  users and servers in a voice call. (`admin.md`)
- **`AnonymizeMusicRequester`** is not called on account deletion or
  application removal. Stored names are rewritten and reads show "Deleted
  User" for a deleted account. (`music.md`)
```

## Changes to shared files

Wave 8:

- `src/main.rs`: seven lines after `music::Music::new`, installing the
  retirement observer.
- `src/auth/mod.rs`: `pub mod music_retirement;`.

Wave 10:

- `src/music/service.rs`: `anonymize_requester` (its body, its comment,
  the `#[allow(dead_code)]` above it) and one unit test at the top of the
  test module. Nothing else in `src/music/`.
- `parity-notes/admin.md` and `parity-notes/music.md`: only the bullets
  that listed the three items as open.
- `src/handlers/mod.rs`, `src/web.rs`, `src/hub.rs`, `src/email/`,
  `src/main.rs` and `PARITY.md`: not touched.
