# Hot-path caches and pool settings (`server/w5-perf`, `server/w6-pool`)

Load comparison: `implementation/verification/phase2-load-2026-12-21.md`,
sections "After w5-perf" and "After w6-pool".

## Pool (`db.rs`)

Go's `database/sql` over pgx stdlib pings a pooled connection only when it
was idle for more than one second (`stdlib.Conn.ResetSession`). sqlx pinged on
every checkout (`test_before_acquire`, default on), which cost one hidden round
trip per `acquire()`. The pool now sets `test_before_acquire(false)` and pings
in `before_acquire` only after more than a second idle. Pool size (8 open,
idle = open, 30 min lifetime, 300 s idle timeout) was already Go's.

Four differences remain between the two pools. None of them changes a
response, a WebSocket frame or a row.

1. **Idle clock.** pgx measures idle time from the last checkout, and sqlx
   measures it from the last return to the pool.
2. **Release ping.** sqlx 0.9.0 pings every connection when it goes back to
   the pool (`sqlx-core/src/pool/connection.rs`,
   `Floating::return_to_pool`). No option turns that off: `after_release`
   runs before it, and returning `false` closes the connection. Go does
   nothing on release. Each Rust checkout therefore still costs one extra
   round trip that Go does not pay, and the pool slot stays taken until the
   ping is answered.
3. **Idle order.** sqlx hands out the connection that has been idle longest,
   and Go the one that was returned last. See Known differences.
4. **Ownership session.** Go's is one of the pool's connections, and Rust's
   is outside the pool. See Known differences.

### One checkout per request (`server/w6-pool`)

Go checks a connection out for every statement and pays nothing for it. With
the release ping, a Rust request that checked out three times paid three
extra round trips and waited three times for a pool slot under load. The
statements stay Go's, in Go's order; the checkouts are fewer.

- **The gates share one connection.** `web::require_auth` keeps the
  connection the session read ran on (`Auth::validate_session_conn`). The
  user read on an identity-cache miss, `is_member` and the role read on a
  permission-cache miss run on it (`Ctx::conn`).
- **The permission gate must not check out again.** With a connection
  already held, `permcache::server_permissions(&pool, ..)` would take a
  second one on every cache miss. With one connection free, such a request
  cannot finish: it waits for a connection while it holds the only one,
  until the 10 s acquire timeout. `permcache::server_permissions_on` reads
  on the held connection.
- **Handing it on is a property of the route.** `web::gate` returns the
  connection to the pool before it answers a refusal (which first reads
  what is left of the body) and before every handler, except the handlers
  of the routes in `routes::GATE_CONN`: `GET /api/servers`
  (`Servers::user_servers`) and the channel history (`Messages::list_on`).
  Those two run all their reads on it. An unported handler, a handler that
  reads a body, serves a file or calls out, and the WebSocket upgrade never
  see it. The rules for listing a route are on `GATE_CONN`. The route table
  itself is generated from the Go registrations, so the flag is a list
  beside the `Route` type, not a column.
- **A bot token is unchanged.** `require_bot` keeps its own checkouts and
  leaves `Ctx::conn` empty, so the gates and the handler behind a bot token
  check out for themselves (`db::held_or_acquire`).
- **A send uses one connection.** `Messages::create` used three: one for the
  checks, `pool.begin()` for the write, and one more for the reads after
  the commit. It keeps the first and opens the transaction on it. The
  request body is read before `create` is called.

A request never holds a connection while it waits on anything that is not
the database.

Checkouts per request, from `crates/server/tools/statement-log.mjs`. On a
lone request every checkout lands on a different backend, because sqlx hands
out the longest-idle connection, so the tool counts backends. Each checkout
is one release ping. In brackets: the user's first request, when the
identity and permission caches miss.

| request | statements, Go and Rust | checkouts before | after the gates | after the send |
| --- | ---: | ---: | ---: | ---: |
| `GET /api/servers` | 2 (3) | 2 (3) | 1 (1) | 1 (1) |
| `GET .../channels/t1/messages?limit=50` | 10 (14) | 3 (4) | 1 (1) | 1 (1) |
| `GET .../messages?around=h30&limit=10` | 13 (17) | 3 (4) | 1 (1) | 1 (1) |
| `GET .../channels` | 6 (7) | 3 (4) | 2 (2) | 2 (2) |
| `GET /api/users/me` | 1 (2) | 1 (2) | 1 (1) | 1 (1) |
| `GET .../bans` (permission gate) | 3 (5) | 3 (5) | 2 (2) | 2 (2) |
| `POST .../messages`, replayed `client_message_id` | 16 | 5 | 4 | 2 |

A first send goes through the same three checkouts in `create`, now one.
The tool cannot count its total, because the delivery worker's statements
fall into the same window (26 statements with warm caches, on Go and Rust).

The statements are the same on Go, on the Rust build before this branch and
on both steps of it: the reads in the same order, the sends as the same set
(a send races the delivery worker in the log). The comparison with Go is by
verb and table, because the port's SQL text differs where it selects a
timestamp as microseconds or binds a list as an array. The three Rust builds
send the same text.

One statement is left out of the comparison. `ValidateSession` writes
`last_active_at` at most once a minute per session. Go queues that write
for a background writer (`auth_session_touch_writer.go`), and Rust sends it
from the gate, after the session read and before the user read. This
predates the branch. (Since `w13-limits.md` Rust queues it too.)

### Measured

Load doc, "After w6-pool": 32 workers alternate the history read and the
server list for 60 s on 8 connections, a fresh database per run, Go and Rust
alternated. Other agents were using the same machine and PostgreSQL, and
Go's own runs spread from 975 to 1301 req/s, so differences of 10% between
two runs mean nothing here.

| build | runs | req/s | p50 ms | p95 ms | history p50 | server list p50 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Go | 6 | 975–1301 | 22.7–27.9 | 54.6–72.5 | 39.6–44.7 | 7.2–8.3 |
| Rust before (`server/w6-conn`) | 2 | 1025, 1053 | 32.5, 31.9 | 47.1, 44.6 | 37.9, 36.8 | 21.0, 20.3 |
| Rust, the gates' connection | 2 | 1037, 1238 | 27.7, 25.4 | 55.8, 36.3 | 30.9, 28.7 | 22.9, 21.2 |
| Rust, plus the send | 2 | 1303, 1302 | 24.4, 24.0 | 32.5, 33.6 | 27.7, 27.4 | 20.5, 20.3 |

The last two rows measure the same read path: the second step changes only
sends, which the HTTP phase does not make.

- The history read's p50 fell from 37–38 ms to 27–31 ms. Go's is 40–45 ms.
- Throughput went from 1025–1053 req/s to 1037–1303 req/s, which is inside
  Go's range in the same session. Three of the four runs after the change
  are above every Rust run before it; the fourth (1037) ran with a p95 of
  56 ms where the others have 33–36 ms, so something else was loading the
  machine. These runs do not show whether Rust is now ahead of Go.
- The server list's p50 did not move: 20–23 ms against Go's 7–8 ms. This
  fits how the two pools queue, but it was not isolated: a Rust request
  waits once for a connection and keeps it, and sqlx serves waiters in
  order, so a two-statement request stands behind histories. Go checks out
  per statement, so a short request gets in between another request's
  statements.
- p95 is 33–36 ms in the three undisturbed runs, against Go's 55–73 ms.
- The review's forecast was 1050–1100 req/s, derived from the hold time per
  request. The undisturbed runs are at 1238–1303.
- **Sends.** The fan-out phase (20 senders, about 33 sends a second) does
  not fill the pool. Send p50 is 32.5–45.6 ms before, 32.6–33.9 ms with the
  gates' connection and 29.2–30.4 ms with the send's; Go's six runs are at
  24.5–45.0 ms. The steps are inside that spread.
- **Sends under overload.** With 100 senders for 30 s, neither server keeps
  its fan-out up, and the send p50 is about 0.8 s on all three. The build
  with the gates' connection accepted 1726 and 2799 sends, with a send p95
  of 4.4 s and 2.4 s. The build with the send on one connection accepted
  3396 and 3468, with a p95 of 1.1 s and 1.3 s. Go accepted 2883 and 4294,
  with a p95 of 2.3 s and 1.0 s. That is two runs each on a busy machine:
  it points the way the review expected and does not give the size.

The release ping itself is still there, once per checkout. Removing it
needs a patched sqlx-core.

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
  `permcache::server_permissions_on` with the gates' connection, or
  `permcache::server_permissions` behind a bot token. The membership gate
  (`IsMember`) and the audit list's role read
  (`Servers::effective_permissions`) stay uncached, as in Go.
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
  - `broadcastVisibleChannel` (hub.rs channel events), the music access
    context (`musicAccessContext`) and audience, game join and the voice
    fan-out. Go reads these fresh (`...Fresh`).
  - the music handlers' permission check (`music::handlers::require_perm`)
    and the voice reads listed under Known differences
    (`voice::repo::channel_perms`). Go reads these through the cache.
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

## Round trips per request at `server/w5-perf` (statements per request, `log_statement=all` on a fresh database)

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

This table is the state of `server/w5-perf`; "Rust after" means after that
branch. Counted by backend (`statement-log.mjs`), the channel list made 3
checkouts at that point, not 2; the other rows agree. The counts since
`server/w6-pool` are in the table under "One checkout per request" above.
The statements did not change.

What the release ping costs under load was not isolated at `server/w5-perf`.
"Measured" above has what fewer checkouts changed.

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

`routes::tests::the_gate_connection_goes_to_the_listed_read_routes_only` and
`web::tests::the_gate_connection_is_handed_on_only_to_a_flagged_ported_handler`
cover which routes keep the gates' connection: the two listed GET routes,
and neither after a refusal nor without a ported handler. What needs a
database is in `contract/parity/pool-conn.mjs` (see Parity).

## Known differences

- **Voice and music permission reads.** Go reads these through the channel
  permission cache, and Rust resolves them fresh
  (`voice::repo::channel_perms`, `music::handlers::require_perm`):
  - `authorizeJoin` (`services/voice_state.go:80`);
  - `GenerateToken` when it has no admission (`voice_token.go:109`);
  - the entrance sound (`entrance_service.go:415`);
  - the admin mute and deafen, move and disconnect (`voice_admin.go:58`,
    `:294`, `:603`, `:705`, `:836`);
  - starting a stream (`voice_state.go:754`, `UpdateState`);
  - the WebSocket moderation gate (`server/voice_authorizer.go:53`);
  - the music handlers' `requirePerm` (`handlers/music.go:536`).

  Every write that changes permissions invalidates both ways, so the results
  differ only for a change made outside the API (for example raw SQL) within
  30 s. Go's `musicAccessContext`, the music audience, the voice fan-out and
  `currentVoicePermissions` read fresh, as Rust does.
- **Idle connection order.** sqlx keeps idle connections in a queue and
  hands out the one that has been idle longest
  (`sqlx-core/src/pool/inner.rs`, an `ArrayQueue`). Go's `database/sql`
  reuses the one returned last (`freeConn[last]`). No pool option changes
  the order. Three things follow, none of them visible in a response:
  - **A ping on checkout at low load.** With N idle connections and fewer
    than about N checkouts a second, every Rust checkout meets a connection
    that has been idle for more than a second and pings it first. Go keeps
    reusing one warm connection and does not ping until it makes fewer than
    about one checkout a second. A lightly loaded Rust server then pays the
    checkout ping, the statement and the release ping where Go pays the
    statement.
  - **A pool of at least two or three under serial load.** The release ping
    runs in a task that still holds the pool slot, so a request's next
    checkout finds no idle connection and opens another. Before
    `server/w6-pool` a lone history read used three or four backends
    (`statement-log.mjs`); it now uses one, and a request that still checks
    out twice uses two.
  - **More backend sessions kept open.** With steady traffic Rust takes
    every connection in turn, so none reaches the 300 s idle timeout, and
    sqlx's idle reaper puts the ones it keeps back with a fresh idle time.
    Go closes the connections it stopped using after 300 s.

  Fewer checkouts per request also means fewer of these pings. Matching Go
  would need a patched sqlx-core (a stack in place of the queue), which was
  not done for this alone.
- **The ownership session.** Go takes its ownership lock on a connection
  checked out of the pool for good (`database/singleton.go`
  `AcquireBackendOwner`, `db.Conn`), which is why `POSTGRES_MAX_OPEN_CONNS`
  must be at least 2. Rust takes it on a connection of its own (`owner.rs`).
  With the default of 8, Go's requests and workers share 7 connections and
  Rust's share 8, and Rust has one more session open. The load numbers
  compare the two as configured. `contract/parity/pool-conn.mjs` shows it:
  Go needs `POSTGRES_MAX_OPEN_CONNS=3` to have the two usable connections
  Rust has at 2.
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

### `server/w6-pool`

`contract/parity/pool-conn.mjs` is new. It restarts the server with two
usable pooled connections and parks one request on a table lock, so one
connection is left. Then it runs the server list, the history with three
cursors, the permission gate on a cold cache (allowed, refused, admin), a
stranger at the membership gate, `/users/me`, the channel list, sends
(plain, keyed, replayed, reply), the same through a bot token, a refused and
an accepted send whose body arrives late while another request runs, and
all of the reads at once. Every step has five seconds.

- Go and Rust are identical (Go with `POOL_OPEN=3`, because its ownership
  session is in the pool; Rust with `POOL_OPEN=2`).
- A build that parks the gates' connection and still calls
  `permcache::server_permissions(&pool, ..)` stalls on the three
  permission-gate steps. That is the nested checkout the script is there to
  catch.
- The Rust build before this branch passes as well: it had no nested
  checkout either. The script guards the rule; it does not show the change.

Go against Rust at 6a6b3439, identical: `servers`, `server-core`, `members`,
`member-roles`, `roles`, `channels`, `messages`, `messages-core2`,
`messages-extras`, `multipart-sends`, `dms`, `groups`, `admin`,
`admin-badges-users`, `admin-delete`, `admin-feedback`, `account`,
`lifecycle`, `devices`, `bots`, `ws`, `hub-rest`, `gate-body` and
`pool-conn`. `path-ids` differs in the same two countdown lines as before
(31 seconds in Go, 30 in Rust).

### Connections given back (2026-12-24)

- A read that runs under a context (`pgcancel::Session`) ends with `finish()`
  unless it was cut. Dropping the session closes the connection, and the
  online-friends step and the music head read did that on every WebSocket
  connect: the next caller paid for a new connection.
- The two gates of a WebSocket connect run on one connection.
- A settled connection goes back to the pool when it is dropped, without the
  Sync round trip upstream makes (`vendor/README.md`, "Return"). A failed,
  dropped or open statement still takes upstream's path.

Numbers: `implementation/verification/phase2-load-2026-12-24.md`.
