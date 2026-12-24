# Wave 6: cache use and behaviour (review findings 1, 2, 3, 4, 5, 17)

Branch `server/w6-cache`, on top of 95968634. Six confirmed review findings
about where the Rust server read a cache, a pooled connection or an error
differently from Go.

## What changed

### 1. `create_server` reads the users row for the managed-server limit

Go's `CreateServer` calls `userRepo.GetByID` for every `mqvi_hosted` create
and tests `IsPlatformAdmin` on that row. Rust tested the request's user,
which since the perf wave is the auth gate's 30 s cached copy.

- `Servers::create_server` (`servers/lifecycle.rs`) takes the owner id. For
  `mqvi_hosted` it reads the row with `auth::repo::user_by_id` after
  `validate` and before the count, as Go orders them.
- A missing row is Go's wrapped `pkg.ErrNotFound`: 404
  `failed to get user: not found`. A database error is a 500.
- The caller (`servers/handlers.rs`) passes `&user.id`.

Proof: `contract/parity/server-create.mjs`, steps `adminDemoted` and
`alicePromoted`. The platform-admin flag is flipped by SQL while the user's
identity is cached; the limit must follow the row at once, both ways.

### 2. logout-all with a bot token runs `LogoutAllDevices`

A bot token has no bound session, so Go's `LogoutAll` skips the verified
branch, never reads the body and runs `LogoutAllDevices`. Rust answered 501.

`auth/handlers.rs` `logout_all_devices`:

1. `repo::revoke_all` (token version + 1, auth sessions revoked, refresh
   sessions deleted). On success the identity cache entry is dropped and
   `hub::publish::disconnect_user` runs (it also ends the voice sessions). A
   failure is only logged (`auth` WARN `failed to revoke logical sessions`,
   `user_id`), and the status update still runs.
2. `UPDATE users SET status='offline', last_seen_at=CURRENT_TIMESTAMP`. No
   row is 404 `failed to update status: not found`; a database error is 500.
   Neither error clears the cookies, as in Go.
3. 200 `{"message":"logged out from all devices"}` with the refresh cookies
   and the media cookie cleared.

Proof: `contract/parity/bots.mjs`, steps `botLogoutAll` (sent with a
malformed body, which must not matter), `botLogoutAllRow`,
`botAfterLogoutAll` (the bot token still works) and `botLogoutAllAgain`.

Not checked by a script: that the bot's gateway sockets are closed (the
script holds no bot socket).

`PARITY.md` still has the row "Bot tokens (hb_...) | 501" in its not-ported
table. It is stale (bot tokens are ported, and this was the last 501 on that
path). This branch does not edit `PARITY.md`; the row should go when the
notes are merged.

### 3. The voice recheck reads on the caller's connection

Kick, ban, leave, join, member-role changes, role update and role delete
held their pooled connection while `voice::permissions_invalidated` took a
second one per voice session for the recheck. With every connection held by
such a request, each waited for one more until the 10 s acquire timeout, and
the recheck was then skipped. In Go the statement before the invalidation has
already returned its connection.

- New `voice::permissions_invalidated_on(conn, user)` and
  `Voice::recheck_access_on(conn, user, channel)`: the same invalidation and
  recheck, with the per-session read (`servers::overrides::resolve_channel`)
  on the connection the caller already holds. No new failure path after the
  write has committed.
- Used at the seven sites: `servers/moderation.rs` (kick, ban),
  `servers/lifecycle.rs` (leave, join), `servers/member_roles.rs`,
  `servers/roles.rs` (update, delete). None of them is inside a transaction
  at that point.
- The pool-taking `permissions_invalidated` stays for the callers that hold
  no connection (`ownership`), and `recheck_access` for the override hook in
  `hub.rs`.

Proof: `contract/parity/voice-recheck-pool.mjs` (new). With
`POSTGRES_MAX_OPEN_CONNS=3`, seven role permission edits arrive at once
while two members sit in a voice channel, and one edit removes their Connect
permission. Both servers answer every edit with 200 inside the timeout, log
no `voice permission recheck failed`, and both members are out of the
channel. `voice-gaps.mjs` (the recheck after kick, ban, leave, role changes)
stays identical.

Still different from Go, as before this change: Go's recheck does one bulk
read per channel, Rust one read per session.

### 4. The fenced fresh read (`ResolveChannelPermissionsFresh`)

Go's `Fresh` is not a bare uncached read: it notes the cache revision, reads,
and if an invalidation moved the revision meanwhile it throws the result away
and reads again, up to three times, then returns `pkg.ErrForbidden`. Rust did
one unguarded read.

- `permcache.rs`: `FreshError { Read(String), Superseded }`,
  `ChannelPermCache::fresh` (the loop, with the read supplied by the caller;
  no cache probe, no cache write) and `permcache::channel_fresh(conn, user,
  channel)`. They are at the end of the file, before the tests.
- `voice::repo::channel_perms_fresh` wraps it for the four
  `currentVoicePermissions` sites; `channel_perms` is unchanged for the sites
  where Go uses the cached resolver.

| site | Go caller | the fence giving up |
| --- | --- | --- |
| `voice/token.rs` screen-share token | `voice_token.go:370` | 403 `forbidden` (bare `ErrForbidden`) |
| `voice/stream.rs` stream verifier | `voice_stream_verifier.go:48` | error `resolve actor voice permissions: forbidden` |
| `voice/lifecycle.rs` unmute in applyServerMute | `voice_lifecycle.go:672` | the error text `forbidden` is returned |
| `voice/lifecycle.rs` EnforceModerationOnJoin | `voice_lifecycle.go:788` | moderated, as any error |
| `music/handlers.rs` access check | `music_access_scope.go:68` | 403 `forbidden` |
| `music/service.rs` audience recipient | `music_audience.go:48` | the recipient is dropped, as any error |

A read error keeps the mapping each site had (500, or the wrapped text).
The admin-move member read and the music `requirePerm` read are not Fresh in
Go and were left alone.

Proof: unit tests in `permcache::tests`, mirroring
`channel_permission_fresh_test.go`: a positive cache entry is not reused and
nothing is written; an invalidation during the first read forces a second
read whose result wins; three superseded reads give `Superseded`; a read
error ends the call at once. No parity script can place an invalidation
inside one read. `voice.mjs`, `voice-gaps.mjs` and `music.mjs` stay
identical.

`perf.md`'s reader list ("Uncached core") should name these six sites as the
fenced fresh read; that file belongs to another branch.

### 5. The E2EE recipient roster is one bulk read

`E2ee::authorized_recipients` resolved each member with its own cached read.
Go makes one `ResolveChannelPermissionsBulk` call: one cache probe under one
revision, one batched read for the misses, and an invalidation during it
discards the whole attempt, cached hits included.

`e2ee/mod.rs` now calls `permcache::channel_bulk` once and builds the roster
in member-list order (`readers_in_order`; a member the resolver did not
return counts as no permission, Go's zero map value). On a cold cache the
permission step costs three statements instead of three per member.

Proof: unit test `e2ee::tests::roster_keeps_member_order_...`;
`e2ee.mjs` stays identical. The all-or-nothing retry is `channel_bulk`'s,
covered by `permcache::tests`.

### 17. `channel_readers` reports why it failed

`hub::publish::channel_readers` returned `Option` and dropped every error, so
pins and the delivery worker wrote no record and reactions wrote an empty
`err`.

- `channel_readers` returns `Result<Vec<String>, ViewersError>`:
  `ChannelFetch(text)` (`not found`, or `failed to get channel by id: ...`)
  and `Resolve(text)` (the bulk resolver's text).
- `channel_readers_on(conn, channel)` does the same on a connection the
  caller holds, and `server_channel_readers(conn, server, channel)` is the
  part after the channel fetch.
- Pins (`messages/pins.rs`, pin and unpin): `service.pin` ERROR
  `bulk permission resolve failed` with `channel_id` and `err`; a failed
  channel fetch is silent, as in Go; nobody is broadcast to in both cases.
  The read now runs on the request's connection.
- Delivery (`messages/delivery.rs`): `service.message` ERROR
  `allowedViewers channel fetch failed` or `bulk permission resolve failed`
  with `channel_id` and `err`, then `cannot resolve viewers` and the retry as
  before. The 5 s bound running out is logged as
  `bulk permission resolve failed` with `err` `context deadline exceeded`.
- Reactions (`messages/reactions.rs`): the record carries the real text. Go
  has no second channel fetch there, so the read uses the channel the request
  already fetched (`server_channel_readers`) on the request's connection.

Proof: `contract/parity/viewers-errors.mjs` (new). The actor's permission on
a thread is cached, then the thread loses its parent by SQL, so the bulk read
for the other online member fails. A pin, an unpin, a reaction and a send
each leave the same `app_logs` row on both servers (component, message,
`channel_id`, `err` text), nothing is broadcast, and the outbox row keeps
`publication failed`. Unit tests in `hub::tests` cover the record names and
that an unreachable database is reported as the channel fetch with its text.

Known differences left:

- A database error inside the bulk resolver carries sqlx's text where Go has
  pgx's (`servers/overrides.rs` formats it; see `logging.md`). The prefix
  chain is Go's.
- Go's deadline error text depends on which read was in flight; Rust always
  writes `context deadline exceeded` under `bulk permission resolve failed`.
- Go bounds the pin's viewer lookup with the same 5 s; Rust's pin lookup has
  no bound of its own.
- `hub.md` still says a lookup failure "returns None"; it now returns the
  error.

## Parity runs (Go against Rust, this branch)

Identical: `servers`, `server-core`, `server-create`, `server-join`,
`account`, `bots`, `bots-apps`, `voice`, `voice-gaps`, `music`, `e2ee`,
`messages`, `messages-core2`, `messages-extras`, `members`, `roles`,
`member-roles`, `channels`, `moderation`, and the two new scripts
`viewers-errors` and `voice-recheck-pool`.

`messages-core2` differed once in a loaded run by `runtime_telemetry=1` on
the Go side only (Go's runtime stats logger wrote its periodic row; it is not
ported, see `voice.md`) and was identical when rerun.

### The same checks against the base commit (95968634)

The new and extended scripts were also run against a server built from the
base commit, to see each check fail without the fix:

- `server-create`: `adminDemoted` 201 (Go 400), `alicePromoted` 400 (Go 201).
- `bots`: `botLogoutAll` 501 with no cookies and the row unchanged.
- `viewers-errors`: no `service.pin` and no `service.message` record, and
  `service.reaction` with `err` empty.
- `voice-recheck-pool`: the edits took 10 s, four of the seven answered 500,
  one `voice permission recheck failed` was logged and both members were
  still in the channel.

## Files outside the cache group

- `crates/server/src/hub.rs`: `channel_readers` and its two helpers, one
  unit test pair.
- `contract/parity/bots.mjs`, `contract/parity/server-create.mjs`: new steps.
  `bots.mjs` also masks `last_seen_at` (logout-all stamps it).
- `contract/parity/viewers-errors.mjs`, `contract/parity/voice-recheck-pool.mjs`:
  new.
