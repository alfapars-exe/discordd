# Admin and account details (wave 8)

Branch `server/w8-admin`, on 95968634. Three items of the "Open
differences" list, each compared with the Go binary by
`contract/parity/w8-admin.mjs`.

## What was ported

### 1. The platform-ban notice e-mail

Go: `services/admin_user_service.go:81` (`PlatformBanUser`, the notice at
line 115), `pkg/email/email.go:147` (`platformBanHTML`) and `:275`
(`SendPlatformBanNotification`).
Rust: `src/admin/users.rs` (`ban`), `src/email/mod.rs`
(`send_platform_ban`).

- **When.** After the ban is stored, the messages are deleted (if asked),
  the user's voice session and sockets are closed and the auth cache is
  dropped. So the answer waits for the provider, as in Go.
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
  existed (`src/music/service.rs:1740`, `Service::anonymize_requester`)
  but nothing called it. Now:
  - `src/auth/music_retirement.rs` (new) is Go's
    `MusicRequesterRetirementObserver`: a process-wide observer set once
    at startup.
  - `src/main.rs` installs the music service as the observer, as
    `account_security_wiring.go:74` does.
  - `src/auth/account.rs` (`delete_account`) calls it after the cache,
    socket and voice revocation and the `group_dm_refresh` broadcast.
  - `src/ownership/mod.rs` (`remove_application`) calls it after the
    application's revocation.
  - The request waits for it, as in Go. It runs as its own task, so a
    client that hangs up after the commit does not stop the publication
    (Go runs it on `context.Background()`).
  - A refused deletion or removal does not call it.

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

## How it was verified

`contract/parity/w8-admin.mjs`, Go on 9880 and Rust on 9881, fakes on
9884/9885 (Resend) and 9888/9889 (LiveKit). **Result: identical**
(79 KB of output each).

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
  rows in `app_logs` (none on either server) and every table count.

Unit tests (`cargo test --release --offline`, 252 passed):

- `admin::users::tests`: the "now" form, the stored value against a live
  session, no voice service.
- `auth::music_retirement::tests`: no observer is a no-op; the observer
  gets the id; it finishes when the caller is dropped.
- `email::resend::tests::request_is_chunked_as_go_sends_it`: the request
  bytes, the chunk size in bytes and hex, the idempotency header.
- `email::tests::admin_notices_wrap_the_provider_error_as_go_does`.

Existing scripts run against both servers after the change, all
identical: `admin-badges-users`, `admin-delete`, `email`, `campaign`,
`diagnostics`, `verification-provider`, `lifecycle`, `ownership`,
`music`, `voice`, `voice-gaps`, `hub-rest`, `export`.

`cargo clippy --release --offline --all-targets -- -D warnings` and
`cargo fmt --check` are clean.

## What still differs, and why

- **The Resend client's known differences stay** (`email-notify-export.md`):
  `Connection: close` on every request, no redirects, only plain
  `http://` proxies. A transport failure (refused connection, timeout)
  therefore puts a different text after
  `failed to send platform ban notification: ` in the log row. The four
  provider answers above give the same text.
- **A 409 `invalid_idempotent_request` answer to a notice.** Go's text is
  `…: Post "<url>": provider rejected immutable email payload`; Rust
  leaves out the `Post "<url>": ` part. The notices carry no idempotency
  key, so the provider has no reason to answer this.
- **Not compared: a live music bot.** The Rust build has no audio
  (`music.md`), so the retirement of a requester of a playing bot (the
  current track and the bot's own user name) is exercised only for
  paused queues. The code path is the same function.

## Stale text left in files this task may not edit

- `src/music/service.rs:1737`: the comment "Not called yet…" and the
  `#[allow(dead_code)]` above `anonymize_requester` are out of date. The
  function is called now. Only `repo.rs` was open to this task in
  `src/music/`, so they were left.
- `parity-notes/admin.md`, "Known differences": the bullets "Voice state
  in the admin lists" and "The ban notice e-mail is not sent".
- `parity-notes/music.md`, "Differences": the `AnonymizeMusicRequester`
  bullet.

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

- `src/main.rs`: seven lines after `music::Music::new`, installing the
  retirement observer.
- `src/auth/mod.rs`: `pub mod music_retirement;`.
- `src/handlers/mod.rs`, `src/web.rs`, `PARITY.md` and the existing notes:
  not touched.
