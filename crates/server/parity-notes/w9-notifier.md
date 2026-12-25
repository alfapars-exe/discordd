# Wave 9: the online-friend notifier, notification frames, group push order

Branch `server/w9-notifier`, on top of 7da25cb7. Three items of the open
list: the online-friend notifier (`hub.md`), "a notification frame is the
row read back" (`hub-rest.md`) and "group notifications are published after
the commit" (`multipart-sends.md`).

## What changed

### 1. The online-friend notifier is ported

Go: `services/online_friend_notifier.go`, `presence_notification_wiring.go`,
the three presence callbacks of `init_callbacks.go`,
`repository/online_friend_candidates.go` and
`repository/online_friend_notification_repository.go`.
Rust: `notifications/online_friends.rs` (new), called from
`hub/presence.rs`.

When Go runs it, and Rust now too:

| Presence event | Go | Rust (`hub/presence.rs`) |
| --- | --- | --- |
| First connection, status persisted and broadcast, not a reconnect inside the 8 s offline grace, user visible | `init_callbacks.go:191-194` notify | `first_connect`: `notify_online_presence` |
| Reconnect inside the grace (`debouncer.cancel` was true) | nothing | nothing |
| Connection with preferred status `offline` (invisible) | nothing | nothing |
| Connection with preferred status `idle` or `dnd` | notify | notify |
| A second connection of an online user | no callback | no callback |
| Offline status persisted after the grace | `init_callbacks.go:324` `ObserveOffline`, before the offline broadcast | `offline_transition`: `observe_offline` |
| Manual `presence_update` to `offline` | `init_callbacks.go:443` `ObserveOffline` | `manual_update`: `observe_offline` |
| Manual `presence_update` to a visible status | `init_callbacks.go:445` notify (the epoch decides whether anyone is told) | `manual_update`: `notify_online_presence` |
| Automatic `presence_update` (`is_auto`) | nothing | nothing |

Who is told (`notify_online`, `list_candidates`, `guarded_insert`):

- Candidates are the actor's accepted friendships in either direction, read
  with Go's statement (no `ORDER BY` in either server). A pair with a
  `blocked` row in either direction is skipped and not remembered.
- The recipient must have `notifications.onlineFriendNotifications` set to
  `true` (the default is off). The actor's `privacy.shareOnlineUpdates`
  defaults to on. There is no mute check and no check of the recipient's
  own status: a recipient with no socket still gets the row.
- One recipient is told at most once per online epoch of the actor. A
  recipient who was opted out when the epoch reached them is remembered as
  decided; a recipient whose write failed or was refused is not, and is
  tried again on the next visible presence change.
- An epoch ends with `ObserveOffline`. An idle epoch is forgotten after 30
  minutes, and at 10,000 tracked users the least recently used idle one is
  evicted (`Epochs::acquire`, `prune`).
- The write is Go's guarded transaction: both user rows `FOR SHARE NOWAIT`,
  `LOCK TABLE account_lifecycle, friendships, user_preferences IN SHARE MODE
  NOWAIT`, both users active (not deleted, not a bot, not banned, not
  disabled, the actor not offline), the pair accepted and not blocked, both
  stored preference flags read again with the map semantics of that
  function (a stored `null` flag is "off" there though the first read takes
  it as unset), then the insert and `SELECT CAST(created_at AS TEXT)`. A
  refusal writes nothing and sends nothing.
- A run has 5 seconds and is cut off by `online_friends::stop()`, which
  `main.rs` calls when shutdown begins (Go's `Stop`, `main.go:484`). Since
  `server/w12-misc` the deadline is accounted for as Go's context does it
  (see "Follow-ups" below), not by dropping the run.
- Every statement takes its own pooled connection, as `database/sql` gives
  Go one per call: the actor, the actor's preferences, the candidates, and
  one per guarded write. A connection that breaks fails only its own step.
- Visibility is the hub's client map and invisible set looked up for the one
  user (`hub/presence.rs` `visibly_online`, passed to the notifier), the set
  `GetVisibleOnlineUserIDs` lists, without copying and sorting every online
  user for each recipient. Like Go's list, and unlike `IsVisibleOnline`, it
  does not look at the hub's shutting-down flag.

What is written and sent, and nothing else (no e-mail, no counter push):

- The row: `kind='system'`, `actor_id` the actor, `payload`
  `{"action":"friend_online","body":"<name> is now online.","title":"Friend
  is online"}` where name is the display name when it is not empty, else
  the username (sorted keys, Go's HTML escaping).
- The frame `notification_create`: `actor` is `null` (Go never sets it
  here), `read_at` is `null`, `group_dm_channel_id` is absent, and
  `created_at` is PostgreSQL's cast text as it is, for example
  `2026-12-22 10:00:00.123456+00`. Go passes that text through
  `dbTextToRFC3339`, which only converts the SQLite shape; the REST list
  shows the same row as RFC 3339.
- A failed run is logged once: component `server`, message `online friend
  notification failed`, `area=presence`, `user_id`,
  `event_code=PRESENCE_NOTIFY_FAILED`, `error_kind` `internal` (error) or
  `timeout` (warn), `err` with Go's text and counters, `processed`,
  `delivered`, `skipped`, `failed`, `duration_ms`.

### 2. Notification frames are built from what the writer holds

Go sends the `models.Notification` struct its writer filled in. Each kind
was compared with Rust:

| Kind | Go builds the frame from | Rust |
| --- | --- | --- |
| Channel mention, reply, incoming message | the delivery outbox snapshot | same (`messages/delivery.rs`), unchanged |
| DM request, DM incoming message, DM reaction | the DM outbox snapshot (`dmDurableHub` drops the direct push) | same (`dms/delivery.rs`), unchanged |
| Group incoming message | the row (`scanNotificationRow`) | same, unchanged |
| Reminder | memory, `now` as RFC 3339 seconds | same (`msgextras/reminders.rs`), unchanged |
| Server event | memory plus `CAST(created_at AS TEXT)` read in the transaction; a failed read rolls back | same (`notifications/server_events.rs`), unchanged |
| Friend anniversary | the same, with the actor read in the transaction | same (`email/anniversary.rs`), unchanged |
| Stream start | the same | **changed**: a failed read-back now fails the delivery (rollback) instead of committing the row without a frame (`voice/stream.rs`) |
| Friend request | memory, the sender as actor, best-effort `SELECT created_at` | **changed** (`social/mod.rs`) |
| Profile update | memory, no actor, best-effort `SELECT created_at` | **changed** (`users/profile.rs`) |
| Channel reaction, group reaction | memory, best-effort `SELECT created_at`, best-effort actor lookup | **changed** (`messages/reactions.rs`, `groups/service.rs`) |
| Friend online | memory plus the cast text | new, see above |

The four changed writers now build the frame with `push::Built` from the
values they inserted. `push::stored_created_at` is Go's best-effort
read-back: the stored time as RFC 3339 with up to microseconds in UTC, or
the empty string when the read fails. `push::actor_json` is Go's
best-effort `users.GetByID`. So when the read-back fails the frame still
goes out with `"created_at":""` (and for a reaction with `"actor":null`
when the actor lookup fails), where Rust used to send nothing. On the
success path the frames are byte-identical to before.

`messages/hubcast.rs` lost `notification_json` and `notification_create`
(no caller is left).

### 3. Group notifications are pushed before the delivery commit

`groups/repo.rs` `committed_notifications` now takes the push as a callback
and runs it for every row before `COMMIT`, as Go's
`DeliverCommittedGroupNotifications` does
(`repository/sqlite_group_notifications.go:93-96`). A client can observe
the order in two ways:

- The pushes happen while the group row lock is held, so a member removal
  (which takes the same lock) cannot be acknowledged between the read and
  the push.
- If the commit fails, the frames have already gone out, and `committed
  group inbox push skipped` is logged with the driver's text. Rust used to
  send nothing in that case.

No frame is sent for data that was never stored: the inbox rows are written
and committed by the send transaction. The delivery transaction only takes
the lock and reads; its commit decides nothing about the rows.

The error this function returns is only logged, so it now carries the
driver's text (`ERROR: … (SQLSTATE …)`) as Go's does, also for the lock
statement.

## Follow-ups (`server/w12-misc`)

From the review of this wave (`review-notifier.json`), all matched to Go:

- **NULL `updated_at` on the actor's preferences row.** Go's `prefs.Get`
  scans `updated_at` into a string (`repository/sqlite_preferences.go:27-33`)
  and fails; Rust now reads the column too and fails the run with Go's text:
  `online friend notifier: load actor preferences: read preferences: sql:
  Scan error on column index 2, name "updated_at": converting NULL to string
  is unsupported` (error, internal).
- **The deadline.** `NOTIFY_TIMEOUT` is a deadline every step looks at
  (`bounded`): a step that would start after it never runs and fails with
  `context deadline exceeded` (database/sql checks the context first); a
  wait for a pooled connection that it ends is the same text; a statement
  it cuts in flight is pgx's `timeout: context deadline exceeded`. Each
  keeps its step's prefix and still counts as the deadline (`errors.Is`), so
  the record is a warning of kind `timeout`. The loop looks at the deadline
  before each recipient and before each guarded write
  (`online_friend_notifier.go:196-198, 276-278`) and then returns
  `errors.Join(firstErr, ctx.Err())`: an earlier failure keeps its line
  above `context deadline exceeded`. The counters stop where Go's do.
- **Pool texts.** A failed wait for the actor's connection reads
  `online friend notifier: load actor: failed to get user by id: …`
  (`sqlite_user_lookup.go:40`), for the preferences `… load actor
  preferences: read preferences: …`, for the candidates `online friend
  candidates: …`, for a guarded write `… failed to begin transaction: …`.
- **Invalid JSON in stored preferences** now gets `json.Unmarshal`'s own
  text (`unmarshal_syntax`): Go 1.27.5's encoding/json runs on json/v2 with
  the v1 options, which checks the whole value before decoding and words
  the error as v1 did (`invalid character 'x' looking for beginning of
  value`, `unexpected end of JSON input`, `invalid escape sequence `\x` in
  string`, `exceeded max depth`, …). Checked against 6,131 documents Go
  answered (`tools/unmarshal-syntax-vectors.go`,
  `tests/unmarshal_syntax_go_vectors.txt`: hand-picked cases, random token
  strings and mutations of valid documents).
- **`failed to create notification: `.** Go's `notificationRepo.Create`
  wraps its insert error (`sqlite_notification.go:41`); the friend request
  record (`social/mod.rs`) and the profile update record (`users/profile.rs`,
  one line per refused recipient) now carry the prefix.
- **Stream start read-back.** A failed statement in `deliver_tx` is worded
  by `db_err_text` (`sql: no rows in result set`), not sqlx's text
  (`voice/stream.rs`).

## Wave 13 (`server/w12-misc` on 8bd70514)

- **A statement the deadline cuts is cancelled on the server.** pgx closes
  a connection whose context ends during a read in the background
  (`asyncClose`, pgconn/pgconn.go:830-866 of pgx v5.12.0): a cancel request
  for that backend, then Terminate. PostgreSQL ends the statement with
  "canceling statement due to user request" and rolls its transaction
  back, so the guarded write's `SHARE` locks on `account_lifecycle`,
  `friendships` and `user_preferences` go at the deadline. Rust kept them
  until the lock its insert waited behind was released. Every step of the
  run (`online_friends.rs`: the actor, his preferences, the candidates,
  each guarded write) now takes its connection as a
  `crate::export::pgcancel::Session` (`session`), and a step whose
  statement the deadline cut in flight (`timeout: context deadline
  exceeded`) aborts it (`settle`): `pg_cancel_backend` on another pooled
  connection, then the connection is closed, as the export and upload
  cleanup code do. The texts, prefixes and the warn/timeout record are
  unchanged. Check: `notifier.mjs` deadline case, keys
  `deadlineGuardLocksTaken` / `deadlineGuardLocksGoneBeforeHolderEnds`:
  it polls `pg_locks` for those `ShareLock`s and for an ungranted lock on
  `notifications` while the `ACCESS EXCLUSIVE` holder still runs. Go:
  true/true. Rust before the change: true/false (the only key of that
  case that differed); after it: true/true.
- **`notifier.mjs` log rows.** The rows were ordered by the database on
  their raw metadata, whose first differing field is `duration_ms` and
  whose ids differ per run, so two equal sets could come out in different
  orders (seen on the pre-change run). They are now sorted after masking.
  The two lock holders now hold for 6 s (`friendships`, was 4 s) and 10 s
  (`notifications`, was 8 s): on a busy machine the script's own guards
  ("the lock ended before …") fired once each with the shorter times,
  for Go as well as for Rust. The compared output does not depend on how
  long they hold.
- **Runs** (Go on 9780, Rust on 9800, each alone): `notifier` identical
  twice on the final build (after the holder change). Before that, two
  failed runs, not counted as results: once the Rust server stopped
  answering about 70 s in (`ECONNREFUSED`; cause unknown, no fault in the
  Windows Application log), and once Go's run hit the script's guard on
  the 8 s holder. The `ECONNREFUSED` loss was not seen again in six more
  Rust runs, but only five of them completed: the debug run `dbg-rs-3`
  (`$SP/misc/dbg-rs-3.err`, a copy of the script as `zz-dbg-notifier.mjs`)
  failed on the script's own guard ("the friendships lock ended before
  the run was seen", a timing failure of the script on the 4 s holder of
  that time), and its output is empty. It is a failed run, not a result.
  `friends`, `profile`, `notifications`, `ws`, `hub-rest`, `voice-gaps`, `messages-core2`: identical.

## Wave 13b (`server/w12-misc`, verifier's points)

- **Stop cancels the statement in flight.** Go's run context derives from
  the notifier's lifecycle (`services/online_friend_notifier.go:110`,
  `:123`), `Stop` cancels it (`:118`, called at `main.go:484-486` right
  after the signal), and pgx's context watcher closes the connection with
  a CancelRequest (`asyncClose`, pgconn/pgconn.go:830-866), so the
  guarded write's `SHARE` locks go. Rust's `select!` on `STOPPED` dropped
  the run, and the step's `Session` went back to the pool through a ping
  that waits for the blocked statement, so the locks stayed until the
  lock it waited behind was released, and the final `pool.close()` waited
  for it too. Each step's session is now held in a `Live` guard
  (`online_friends.rs`): dropped before `settle` (a stop) it aborts the
  session as the deadline path does; `settle` takes it out first, so
  nothing else changes. Check: `notifier.mjs` section 5 (`stopDuringRun`):
  a request whose body never completes keeps the stop in its HTTP drain,
  `notifications` is locked `ACCESS EXCLUSIVE` for 15 s, a new epoch of
  alice's waits on it, CTRL_BREAK (tools/ctrlrun.rs) is raised, and the
  script polls `pg_locks`. Go: `guardLocksGoneBeforeHolderEnds`,
  `guardLocksGoneBeforeRunDeadline` and `exitedBeforeHolderEnds` all
  true. The same build without the abort (the guard's drop returning the
  session): all three false. With it: identical to Go. The script now
  runs its server under `ctrlrun` for this; nothing before section 5
  changes. Timing probes of the quick-exit case (no request in the drain)
  are in `$SP/misc/w13b-dbgstop-*.json`; see "What still differs".
- **`dbg-rs-3`** is now listed as a failed run (see "Wave 13", Runs).
- **Cross-reference**: "What still differs" pointed to "Wave 13" as below;
  it is above.
- **Runs on the final build** (Go on 9780, Rust on 9800, each alone):
  `notifier`, `shutdown`, `messages-core2`, `friends`, `profile`,
  `notifications`, `hub-rest`, `voice-gaps`: identical. `ws`: the first
  run differed in 40 lines, all one thing: Go's automatic `idle` presence
  frame of carol reached the four sockets after the script's `autoIdle`
  window and was recorded in the next one (`ownerInvisible`). Rust's
  output was byte-equal to Go's earlier one, and two reruns of both
  servers were identical, so it is read as timing on Go's side. An earlier
  `shutdown` run for Rust was cut off by the machine restart (empty
  output): a failed run, replaced by the one above.

## Wave 13c (`server/w12-misc`, merge of 8b5372e7)

- **The merge** (530feaf8) had one conflict, `first_connect` in
  `hub/presence.rs`. Kept from this branch: the notifier's visibility
  argument. Kept from the base: `visible` (the status was persisted and
  broadcast) as the condition and `announced` (the status itself) for the
  closing line. Go: the run at `init_callbacks.go:191-198`, then `user
  connected with status from pref_status` at `:199`, which is also logged
  when a reconnect skips the run; the invisible and the failed paths
  return before both. No other file was changed on both sides.
- **Check**: `notifier.mjs`, keys `firstConnectLines`,
  `reconnectInGraceLines`, `connectAsDndLines`, `connectInvisibleLines`
  (the process log of alice's first connects, in order). Two mutants of
  `first_connect` were built and fail it: the closing line before the run
  (the first key's order turns round), and no closing line (three keys
  differ). Before, no script checked the visible line.
- **Runs on the merged build** (Go on 9780, Rust on 9800, each alone):
  `notifier`, `ws`, `friends`, `profile`, `notifications`, `hub-rest`,
  `game`, `p2p`: identical. `shutdown`, two runs of each: the first
  differed in one line that only Go logged, the second was identical;
  Rust's two outputs are the same. 528 unit tests pass, 2 ignored.
- **`shutdown.mjs` can differ from run to run: worker errors at the stop
  that only Go logs.** Seen, not changed here (the shutdown and worker
  files are not this branch's):
  - `orphan census failed` (`messages: sql: database is closed`, after
    "server stopped gracefully", section `collector`; the first run
    above). Go's `stopMaintenance` only closes a channel
    (`maintenance.go:227`) and the sweep has its own context
    (`:175`), so a sweep in progress runs on into the closed database and
    logs (`:206`). Rust cancels the sweeper's task and joins it.
  - `channel notification batch failed` with `context canceled` or
    `timeout: context already done: context canceled` (in the verifier's
    runs, two of three). Go's stop cancels the batch's context and waits;
    `ProcessNextBatch` returns the error and the loop logs it without
    looking at the cause (`services/channel_message_notification_worker.go:131-135`,
    `:140`). Rust's `shutdown::Worker::stop` aborts the task, so
    `messages/notify_worker.rs` can never log it.
  In both servers it depends on whether work is in progress at the
  signal, but the Rust server is silent in either case. That is a
  difference, not only a race of Go's.

## How it was verified

`contract/parity/notifier.mjs` (new), Go on 9940 and Rust on 9941:
identical. It covers:

- The notifier: first connection (one opted-in friend told; a friend who
  did not opt in, a blocked pair, a banned recipient, a pending request and
  a recipient whose preferences do not decode are not), manual `dnd` and
  `idle` and an automatic idle in the same epoch, a second tab, the display
  name in the body, going invisible and back, a reconnect inside the grace
  (nobody told, also not a newly eligible friend, who is told on the next
  manual change), offline past the grace then a connection with preferred
  status `dnd`, an invisible connection then `online`, the actor opting
  out, a stored `null` share flag (nothing written, nobody remembered, the
  same epoch still delivers later), a recipient who opts in again inside
  the epoch (not told), a recipient with no socket (row only), a held
  `friendships` lock (every write fails with 55P03, nobody is remembered,
  the same epoch delivers after the lock is released), the inbox list and
  unread counts, read-all, and the two `app_logs` records. Since w12 the
  lock scenario checks the lock was granted before the run and still held
  after it (the script throws otherwise), and three more cases run on a
  fourth user with two opted-in friends: a NULL `updated_at` on his
  preferences row, a run whose insert waits behind an `ACCESS EXCLUSIVE`
  lock on `notifications` for 10 s (8 s before wave 13; one recipient fails with `timeout:
  context deadline exceeded`, the next meets the deadline, joined under it,
  warn/timeout, processed=1 failed=1), and an inbox insert a trigger
  refuses for a friend request and a profile update (the two records carry
  `failed to create notification: `). Go on 9581 and Rust on 9581, one
  after the other: identical.
- Frames as sent, with only ids and the digits of times hidden (layout,
  zone and precision kept): friend online, profile update, friend request,
  channel reaction, group reaction, group message.
- The commit order: a deferred constraint trigger refuses the commit of the
  delivery transaction; both servers still deliver the frame and log the
  failure.
- The table row counts at the end (without `runtime_telemetry`, which the
  runtime stats logger owns).

Existing scripts rerun against the final build, Go against Rust, all
identical: `ws`, `hub-rest`, `groups`, `multipart-sends`, `notifications`,
`friends`, `profile`, `messages-core2`, `voice-gaps`, `applog-copy`, `dms`.

Unit tests (`cargo test --release --offline`, 273 pass):
`notifications::online_friends::tests` (the two preference decoders against
encoding/json's rules and error texts, the epoch gate, its TTL and cap,
`observe_offline`) and `notifications::push::tests` (`db_text_to_rfc3339`,
`Built`).

`cargo clippy --release --offline --all-targets -- -D warnings` is clean.

## What still differs, and why

- **How a cut statement is cancelled.** Since wave 13 a statement the
  deadline cuts is cancelled on the server as Go's is (see "Wave 13"
  above), but by `SELECT pg_cancel_backend(pid)` on another pooled
  connection, not by a CancelRequest packet: sqlx keeps the backend's
  cancel key to itself. Each step also sends one `SELECT pg_backend_pid()`
  when it takes its connection, which Go does not send. Neither shows in
  rows, answers or logs.
- **Shutdown, a quick one.** Go cancels the notifier's context; Rust
  drops the run at its next await, and since wave 13b the statement in
  flight is cancelled on the server either way (see "Wave 13b"). Go's
  cancel is asynchronous (asyncClose dials a new TLS connection for the
  CancelRequest), and an idle Go server exits about 0.2 s after the
  signal, before it lands: measured three times out of three, the
  statement then stays until the lock it waits behind is released. Rust's
  `pg_cancel_backend` goes over an open pooled connection and lands
  before its exit (about 0.2 s as well). With any work in the stop (here
  a request in the HTTP drain) Go's lands at once, as Rust's does, and
  that is the case `notifier.mjs` compares. A race of Go's own, not
  copied.
- **Anniversary and stream-start actor time.** Go parses
  `CAST(users.created_at AS TEXT)` and keeps the zero time when it does not
  parse; Rust reads the column as microseconds. PostgreSQL's cast of a
  finite timestamptz always parses, so the two differ only for `infinity`
  or a year outside 0001-9999 in `users.created_at`, which nothing writes.
- **Read-back failure paths have no script.** They need the database to
  fail between two statements on one connection. The frame shape for that
  case is covered by `a_built_notification_prints_what_the_writer_set`.
- **The friend anniversary frame has no script.** Its worker runs at
  startup and then every 15 minutes; the code path was compared by reading
  (`repository/sqlite_friend_anniversary_delivery.go:170-191` against
  `email/anniversary.rs`).

## Shared files touched

- `crates/server/src/main.rs`: two lines in the graceful-shutdown future
  (`notifications::online_friends::stop()` after the signal).
- `crates/server/src/hub/presence.rs`: the three callbacks call the
  notifier (see the table above).
- `crates/server/src/voice/stream.rs`: the last statement of `deliver_tx`;
  in w12 the text of a `deliver_tx` failure.
- w12: `crates/server/src/social/mod.rs` and `crates/server/src/users/profile.rs`,
  the `failed to create notification: ` prefix on a logged insert error.

## Lines that are now false

`crates/server/PARITY.md`, "Open differences":

```
- **The online-friend notifier** (inbox notification when a friend comes
  online). (`hub.md`)
```

```
- A notification frame is the row read back, not Go's in-memory struct.
  (`hub-rest.md`)
- Group notifications are published after the commit; Go publishes just
  before it. (`multipart-sends.md`)
```

`crates/server/PARITY.md`, background jobs (drop the last item of the
list):

```
worker bridge and the music network probe (`parity-notes/music.md`), and
the online-friend notifier (`parity-notes/hub.md`). Decide each one before
```

`parity-notes/hub.md`:

```
- The online-friend notifier (inbox notifications when a friend comes online) is not ported.
```

`parity-notes/hub-rest.md`:

```
frame is the stored row read back inside the same connection or transaction:
```

```
removal (w2-misc.md), bot revoke and transfer (w2-misc.md). Still open: the
online-friend notifier (driven by the hub's presence, not ported, see
`hub/presence.rs`). `UpdatePresence` has no caller in Go.
```

```
- Go builds the notification frame from its in-memory struct; Rust reads the
  row back. A read-back failure right after the insert skips the frame in
  Rust, where Go would still send its struct. The anniversary actor's
  `created_at` comes from the row as micros; Go parses `CAST(created_at AS
  TEXT)` and falls back to the zero time when that fails to parse.
```

(The last sentence of that bullet, about the anniversary actor, stays true;
see "What still differs".)

`parity-notes/multipart-sends.md`:

```
- **Group notifications:** `DeliverCommittedGroupNotifications` publishes
  after its transaction commits. Go publishes just before the commit. The
  frames are the same.
```
