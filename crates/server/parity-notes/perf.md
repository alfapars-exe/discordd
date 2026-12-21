# Hot-path caches and pool settings (`server/w5-perf`)

Load comparison: `implementation/verification/phase2-load-2026-12-21.md`,
section "after w5-perf".

## Pool (`db.rs`)

Go's `database/sql` over pgx stdlib pings a pooled connection only when it
was idle for more than one second (`stdlib.Conn.ResetSession`). sqlx pinged on
every checkout (`test_before_acquire`, default on), which cost one hidden round
trip per `acquire()`. The pool now sets `test_before_acquire(false)` and pings
in `before_acquire` only after more than a second idle. One difference
remains. pgx measures idle time from the last checkout, and sqlx measures it
from the last return to the pool. Pool size (8 open, idle = open, 30 min
lifetime, 300 s idle timeout) was already Go's.

sqlx 0.9.0 also pings every connection when it goes back to the pool
(`sqlx-core/src/pool/connection.rs`, `Floating::return_to_pool`). No option
turns that off: `after_release` runs before it, and returning `false` closes
the connection. Go does nothing on release. Each Rust checkout therefore
still costs one extra round trip that Go does not pay (see the table below).

## Caches (`permcache.rs`)

| Go | Rust | TTL | key | cleanup |
| --- | --- | --- | --- | --- |
| `middleware.AuthUserCache` | `permcache::AUTH_USERS` | 30 s | user id | 1 min |
| `middleware.PermissionCache` | `permcache::SERVER_PERMS` | 5 s | `user:server` | 1 min |
| `services.cachingPermResolver` | `permcache::CHANNEL_PERMS` | 30 s | (user, channel), value keeps the policy channel | 5 min |

These caches follow `pkg/cache.TTLCache`:

- There is no size limit.
- An expired entry is a miss, but it stays in the map until the sweep removes it.

The two permission caches keep Go's revision counter. An invalidation during a
database read discards that read. After three superseded reads, the gate
answers 500 `failed to get user roles`, and the channel resolver returns a
`forbidden` error.

### Readers

- **Auth gate (`web.rs` `require_auth`).** It reads the user from
  `AUTH_USERS`, and on a miss it reads the row and caches it with the hash
  cleared. The token version and suspension checks run against the cached
  row. Session validation, the bot path and the WebSocket connect stay
  uncached, as in Go.
- **Permission gate (`web.rs` `check_permission`).** It calls
  `permcache::server_permissions`. The membership gate (`IsMember`) and the
  audit list's role read (`Servers::effective_permissions`) stay uncached, as
  in Go.
- **Channel permissions (`permcache::channel` / `channel_bulk`).** These are
  used at every site where Go calls the cached `ResolveChannelPermissions` or
  `ResolveChannelPermissionsBulk`:
  - message history, sends, edits, deletes and mention notifications;
  - delivery `ChannelEvents`;
  - `allowedViewers` (`hub::publish::channel_readers`, which covers the
    delivery worker, pins and reactions);
  - typing;
  - reactions and read state;
  - thread and pin checks (`messages::shared`);
  - e2ee, saved messages and reminders;
  - server events, spam inbox sources and media labels;
  - upload access and bot application actions.
- **Uncached core.** These sites still call the uncached core,
  `servers::overrides::resolve_channel` / `resolve_channel_bulk`:
  - the override escalation check, which is Go's inner service;
  - `broadcastVisibleChannel` (hub.rs channel events), music access and
    audience, game join, and `voice::repo::channel_perms`. Go reads all of
    these fresh (`...Fresh`), except for some voice paths. See Known
    differences.
  - search's per-server resolution (`ResolveUserChannelPermissions`), which is
    a pass-through in Go.

### Invalidation (Go's call sites, Rust's matching place)

- **Identity (`permcache::invalidate_user`).**
  - `revokeAllSessions` and `afterBoundSessionRevocation`. In Rust these are
    `change_password`, `reset_password`, `disable_account`, `delete_account`,
    refresh-token reuse, `revoke_all_verified` (logout-all), and
    `remove_application` for the bot.
  - Login's lifecycle restore: `restore_tokens`.
  - Admin `PlatformBanUser`, `PlatformUnbanUser`, `HardDeleteUser` and
    `SetPlatformAdmin`.
  - `memberService.UpdateProfile`: `users::profile::update_profile`. The
    avatar and banner uploads go through it. The wallpaper write and every
    other users-row write do not invalidate, in Go or in Rust.
- **Permissions (`permcache::invalidate_permissions`).** This is called from
  `voice::permissions_invalidated` before its voice guard. An empty user
  means InvalidateAll. The channel cache is cleared, then the server cache,
  then the voice recheck runs. The call sites are:
  - kick and ban;
  - member role changes;
  - role update (only when the permissions change) and role delete
    (InvalidateAll);
  - join and leave;
  - ownership transfer (InvalidateAll);
  - application removal (the bot).
- **Override set or delete (`permcache::invalidate_channel`).** This is
  called from `hub.channel_permissions_changed` before its voice guard. It
  removes the channel's entries, and every entry whose policy channel is that
  channel (its threads).

## Round trips per request (statements per request, `log_statement=all` on a fresh database)

| request | Go | Rust before | Rust after |
| --- | ---: | ---: | ---: |
| `GET /api/servers` | 2 | 3 + 3 checkout pings + 3 release pings | 2 + 2 release pings |
| `GET .../channels/t1/messages?limit=50` | 10 | 14 + 4 + 4 | 10 + 3 release pings |
| `GET .../channels` | 6 | 7 + 3 + 3 | 6 + 2 release pings |
| `GET /api/users/me` | 1 | 2 + 2 + 2 | 1 + 1 release ping |
| `POST .../messages` (send) | same set | +1 user, +1 channel, +2 permission reads | same statement set |

Pings are Sync/ReadyForQuery exchanges that the statement log cannot see, so
they are counted from the checkouts. Go pings only after more than 1 s idle,
which never happens under load. Rust's statements now match Go's on these
paths.

The release ping is the one structural difference per checkout that is left.
The checkouts per request are: session validation, `is_member` where gated,
and the handler's `acquire()`. How much of the remaining HTTP gap under load
the release ping accounts for was not isolated (see the load doc).

## Unit tests

`permcache::tests` covers:

- expiry without removal, then the sweep;
- Go's TTLs;
- scrubbing the hash;
- server-cache invalidation by user prefix (`u1` versus `u10`) and the full
  clear;
- revision supersession and the three-attempt give-up;
- channel invalidation through the thread's policy channel;
- the bulk probe that reads only misses;
- the global composite invalidators.

`db::tests::pings_only_after_a_second_idle` covers the pool ping rule.

## Known differences

- **Voice permission reads.** Go reads some voice permissions through the
  cache: `authorizeJoin`, `GenerateToken`, the entrance sound, and the admin
  move and disconnect. Rust's voice port resolves them fresh. Every write that
  changes permissions invalidates both ways, so the results differ only for a
  change made outside the API (for example raw SQL) within 30 s.
- **Channel resolver giving up.** After three superseded reads Go's channel
  resolver returns `pkg.ErrForbidden`, which Go callers that check
  `errors.Is(err, ErrForbidden)` may answer as 403. Rust's resolver returns an
  error string that its callers treat as a database failure (500). The caller
  mappings were not compared site by site. This needs three invalidations to land inside one read, and no
  parity script can reach it. The server-permission gate answers 500 in both.
- **Shared pointer.** Go hands every request the same cached `*models.User`
  pointer, so a handler that mutates the context user also changes the cached
  copy. Rust clones the cached user.

## Parity

Every script in `contract/parity` was compared Go against Rust. The first batch
(account through groups, including members, roles, channels, servers,
moderation, admin*, lifecycle, devices, ws, hub-rest, messages* and dms) ran on
a build of 5c6f6b63 made before `cargo fmt` and the two warning fixes. The
second batch, and `mfa-login`, `reverse` (both directions), `lock-handover`
and `verification-provider`, ran on 5c6f6b63. The contract suites
(`contract/with-rust-server.mjs`: surface 638/638, auth 43/43) also match the
Go-recorded snapshots on 5c6f6b63. All are identical except `path-ids`. Its four differing lines are the rate-limit countdown ("please wait
31 second(s)" in Go against 30 in Rust for group actions and replies). The base
commit 62296d8f shows the same lines, so this predates the branch.
