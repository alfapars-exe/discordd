# Wave 9: P2P calls

Branch `server/w9-p2p`, on top of 7da25cb7. The five P2P WebSocket ops
(`p2p_call_initiate`, `p2p_call_accept`, `p2p_call_decline`, `p2p_call_end`,
`p2p_signal`) were accepted, rate-limited and dropped. They now do what Go's
`services/p2p_call_service.go`, `ws/client_p2p.go`,
`ws/p2p_signal_validation.go` and `p2p_callback_wiring.go` do.

Wave 11 (branch `server/w11-p2p`, from e1006b40, then merged with
a5995b65) answers the review of that port; the section "Review follow-ups
(wave 11)" below lists each point and what became of it. Wave 13 (the same
branch, merged with 8bd70514) answers the review of wave 11: see "Review
follow-ups (wave 13)". The rest of this note is written for the state after
both.

## What Go's P2P calls are

Read this first, because the task list asked for more than Go has.

- A call lives in memory only (`server/models/p2p_call.go:20`,
  "ephemeral, in-memory only (no DB persistence)"). There is no call table,
  no REST route, no system message in the DM and no inbox notification.
  `grep -ri p2p server/handlers server/repository` finds only the client-log
  category prefix (`handlers/client_log.go:161`, already ported in
  `admin/clientlog.rs:159`).
- Who may call whom is one rule: an accepted friendship
  (`p2p_call_service.go:101`, `InitiateCall`, through
  `friendChecker.GetByPair`). A block on either side wins because
  `GetByPair` orders blocked rows first. There is no DM-settings check.
- "Answered elsewhere" is the `p2p_call_accept` frame going to every
  connection of the receiver, not a frame of its own.
- A reconnect restores nothing: a receiver who connects while being rung
  gets no frame, but the call is still his to accept.
- `Hub.Shutdown` (`server/ws/hub.go:261`) has nothing of its own for calls:
  timers and calls end with the process. It does stop the ordered callback
  dispatcher the P2P callbacks run on, and waits for the running ones (see
  `hub.rs` below).
- What reaches the database: the friendship and user reads of initiate, one
  `email_delivery_jobs` row for an unanswered ring, and `app_logs` rows.

## What changed

### `crates/server/src/p2p/mod.rs` (new): the call service

State under one lock, as `p2pCallService.mu`: calls by id, the call of each
user (both parties are reserved from the first ring), the v1 description
revisions of each call, the ring timers.

| Go | Rust | Behaviour |
| --- | --- | --- |
| `InitiateCall` | `initiate` / `initiate_call` | self-call → `bad request: cannot call yourself`; not an accepted friendship, or a failed friendship read → `forbidden: not friends`; caller reserved → `bad request: already in a call`; receiver reserved → `p2p_call_busy {"receiver_id"}` to the caller and `bad request: user is busy`; user lookup failure → the call is removed, an `app_logs` error row (category voice) `P2P call initiate: caller lookup failed` / `… receiver lookup failed`; otherwise `p2p_call_initiate` to the receiver, then to the caller, then the 30 s ring timer if the call still rings |
| `AcceptCall` | `accept` | `not found: call not found`, `forbidden: only receiver can accept`, `bad request: call is not ringing`; otherwise active, timer stopped, `p2p_call_accept {"call_id"}` to the caller, then to the receiver (all connections) |
| `DeclineCall` | `decline` | decline by the receiver or cancel by the caller, ringing only; `p2p_call_decline {"call_id"}` to the other party only |
| `EndCall` | `end` | `bad request: not in a call`; a named id that is not the user's call → `not found: call not found`; `p2p_call_end {"call_id"}` to the other party only, ringing or active |
| `RelaySignal` | `relay` | active call and consistent membership or `forbidden: not an active call participant`; v1 revision rules (`conflict: stale description`, `conflict: unrelated answer`); a legacy description clears the pending v1 offer; `p2p_signal` to the other party |
| `HandleDisconnect` | `handle_disconnect` | the user's last connection closed: the call is removed, `app_logs` error row (category voice, the user) `P2P call ended due to WS disconnect` `{call_id}`, `p2p_call_end {"call_id","reason":"disconnect"}` to the other party |
| `expireRingingCall` | `expire_ringing_call` | `p2p_call_end {"call_id","reason":"no_answer"}` to the caller, then the receiver; the missed-call e-mail job for the receiver (`communication`, dedupe key `missed-call:<id>`), written only for a verified, enabled, human account that keeps communication e-mail on; a failed write logs `service.p2p_call` ERROR `missed call email enqueue failed` `category=communication` |

The callback failures are `server` ERROR records with Go's messages and
attributes (`p2p call initiate failed` with `area`, `caller_id`,
`receiver_id`, `err`; `p2p call accept failed` / `p2p call decline failed`
with `area`, `user_id`, `call_id`, `err`; `p2p call end failed` with `area`,
`user_id`, `err`; `p2p signal relay failed` with `area`, `sender_id`,
`call_id`, `err`), through `crate::logx`, so they are copied to `app_logs`
as Go's pipeline copies them.

The service is generic over a `Backend` trait (Go's `FriendChecker`,
`UserInfoGetter`, `EmailEnqueuer`, `P2PAppLogger`) and carries its ring
timeout as a field, so the tests run it against a fake backend and the
real hub. The server's backend, `Db`, takes a pooled connection for each
of initiate's three reads, as Go does: a pool that cannot give one fails a
user lookup with `failed to get user by id: <text>`, which is cleaned up
and logged like any other lookup failure.

### `crates/server/src/p2p/signal.rs` (new): payloads

- The handlers decode `json.Marshal(event.Data)`, not the frame's bytes, so
  every decoder reads the re-marshalled `d` (`game::wire::remarshal`).
- `decode_initiate`, `decode_call_id`, `decode_end`: the typed structs and
  `handleP2PCallEnd`'s map rule (no payload, `null` or `{}` end whatever
  call the user is in; any other object needs a non-empty string under the
  exact key `call_id`).
- `decode`: `P2PSignalData` as encoding/json of the Go binary (go1.27.5)
  fills it, including the cases a hostile client can send: keys matched
  without case, the last one winning; `null` leaving strings and integers
  and clearing `candidate`, `capabilities` and `sources`; a second array
  decoding into the first one's slice.
- `Signal::valid`: `P2PSignalData.Validate`, every rule.
- `Signal::to_json`: the relayed signal, fields in struct order with
  `omitempty`.

### `crates/server/src/hub/inbound.rs`

- `p2p_op`: the five `handleP2P*` handlers. A payload that does not decode
  is dropped without a record. One that decodes but lacks a field is
  dropped with the `ws.dispatch` WARN Go writes (`p2p_call_initiate missing
  fields`, `p2p_call_accept missing call_id`, `p2p_call_decline missing
  call_id`, `p2p_signal invalid payload`, each with `user_id`).
- `dispatch_owned_callback` (Go's `Client.dispatchOwnedCallback`): an
  accepted op takes its place in the user's ordered callbacks
  (`HUB.serial`) under Go's callback name (`ws.p2p_call_initiate`, …).
  The shutdown check and the submit are one step under the hub lock, which
  `hub::shutdown` takes to set its flag, as Go reserves the ticket under
  `Hub.mu`: nothing is admitted after shutdown began. A callback admitted
  before it but still waiting for its turn is discarded, as
  `presenceCallbackDispatcher.shutdown` drops pending tickets. A panic in
  the callback ends that callback only and writes Go's `ws.hub` ERROR
  `presence callback panic recovered` with `user_id` and `callback`.
- `decode_event_or`: a number that float64 cannot hold anywhere in `d` fails
  the whole message with Go's `invalid message from client` WARN and
  encoding/json's text. This holds for every op, not only the P2P ones;
  Rust used to dispatch such a frame. The check runs on every frame before
  the rate limiter, so it costs one pass over the bytes of `d` with no
  allocation (`has_out_of_range`); only a frame that holds such a number is
  walked again, with an explicit stack, and the path is written once for
  the number found (`out_of_range`). A unit test bounds the work on a
  frame nested 10,000 deep.
- `handle`: the nesting of a frame is counted first (brackets outside
  strings, one pass). Past encoding/json's 10,000 levels it is refused
  with Go's `exceeded max depth` text before anything parses it. Up to 128
  levels it is handled on the connection task. Between the two it is
  handled on a thread with a 32 MiB stack, because gojson's parser and the
  walks over its values recurse per level and 10,000 levels overflow a
  2 MiB worker stack (which ended the process before this change). If no
  such thread can be started, the frame is dropped with a WARN
  `deeply nested message dropped` of this server's own; Go has no such
  case.
- `game_join_offer` (wave 13): Go decodes `d` inside the queued callback
  (`gameJoinOfferCallback`, `server/game_join_offer_adapter.go:17-31`).
  That decode walks the whole client-supplied value, and the queued
  callback runs on a tokio worker with a 2 MiB stack, so a `d` nested
  thousands of levels deep ended the Rust process there (reproduced: the
  server log ends with `thread 'tokio-rt-worker' has overflowed its
  stack`). The decode (`game::decode_offer_data`: re-marshal, the 2048-byte
  bound, the strict decode) now runs in the handler, on the thread that
  read the frame, and only the decoded `OfferInput` goes into the queue;
  `game::hub_offer` takes that input. The decode has no side effects, so
  running it earlier changes nothing outside; one that fails gives no
  answer, as Go's callback returns nil.
- The other inbound ops were checked for the same thing, a raw nested
  value handed to a queued job: `voice_*`, `presence_update`, `typing`,
  `dm_typing_start` and `game_activity_update` decode in the handler and
  queue only strings, booleans and the decoded game. The P2P ops decode in
  the handler too; the one value kept raw is a signal's `candidate`, and
  `Signal::valid` (also in the handler) accepts it only as an object whose
  members are strings, numbers or null, so what is queued is at most two
  levels deep, and `relay` copies it into the frame as text without
  parsing it again.

### `crates/server/src/hub.rs` (wave 13)

`Hub.Shutdown` stops the ordered callback dispatcher before it closes the
connections, and main closes the database only after that
(`server/ws/hub.go:261-276`, `server/ws/hub_presence_callbacks.go:279-305`,
`server/main.go:520` then `:564`). `HUB.serial` now does the same for the
user keys, which hold the callbacks Go runs on that dispatcher
(`Serial::stop`): admission stops (a later submit is dropped, as `reserve`
gives no ticket), the queued callbacks are discarded without running, and
the running ones are waited for. `hub::shutdown` sets the hub's flag, then
waits on `Serial::stop`, then closes the connections, in Go's order, so a
running callback's frames still reach the connections. Like Go's, the wait
has no bound of its own ("a callback that never returns cannot be
canceled", `hub_presence_callbacks.go:277-279`); each callback is bounded
by its own contexts and timeouts. The per-server keys of `HUB.serial`
order this hub's own server broadcasts; Go has no dispatcher for them, and
`stop` leaves them running.

`main.rs` awaits it: `let closed = hub::shutdown().await;` in the same
place of the stop sequence (after `voice::shutdown_fanout`, before the
HTTP drain, long before `close_pool`).

`hub::shutdown` is `shutdown_of(&HUB)`: the body takes the hub it stops, so
a unit test can run it on a hub of its own (stopping the shared one would
stop it for every other test in the binary). `Inner::new` builds one.

### `crates/server/src/game/mod.rs` (wave 13, outside the task's files)

`decode_offer_data` (the decode `hub_offer` used to do) is split out, and
`hub_offer` takes the decoded `OfferInput`. Nothing else changed there.

### `crates/server/src/hub/presence.rs`

`fully_disconnected` ends with `crate::p2p::handle_disconnect`, after the
stream clear, as `userFullyDisconnectedCallback` orders them.

Wave 13, second review: `first_connect` prints the two INFO lines of
`userFirstConnectCallback` that were missing, `user connected as invisible
(pref_status=offline)` after the offline broadcast and `user connected with
status from pref_status` (area, user_id, status) after the online-friend
notifier (`server/init_callbacks.go:175`, `:199`). Found by the new
`shutdown.mjs` scenario, whose stop records include the second.

### `crates/server/src/main.rs` (shared file, two lines)

`mod p2p;` and `p2p::init(pool.clone(), app_log.clone());` after
`voice::init`.

## How it was verified

`contract/parity/p2p.mjs` (new), Go against Rust, output identical. Nine
users, ten sockets, two devices for alice and for bob, one user who
connects late and one who never connects. Every frame every socket receives
is kept raw and listed in hub order per step. It walks:

- initiate: malformed payloads, self, stranger, pending request, blocked in
  either direction, unknown user, any `call_type` string;
- ring: both devices of both users, receiver first; every refusal while
  ringing (accept by the caller or a third user, unknown id, signal before
  accept);
- busy caller, busy receiver (ringing and active), already in a call;
- accept from one device, seen by the other; every refusal while active;
- signals: legacy offer and answer, ICE shapes, 60 invalid payloads (one
  WARN each), payloads dropped without a record, v1 revisions, answer
  relations, glare, legacy mixed into v1, arrays under keys that differ only
  in case, numbers no float64 holds;
- end with and without an id, by either party, ringing and active; decline;
  cancel;
- one device closing (nothing happens), the last device closing while
  ringing and while active, a caller leaving an offline receiver, a receiver
  connecting while rung, then accepting, then leaving; the caller's last
  device closing while a connected receiver is rung and while the call is
  active (`p2p_call_end {reason:"disconnect"}` to the receiver's devices);
- the 30 s timeout for an online receiver with a verified address, an
  offline one without, an offline one who turned communication e-mail off,
  and one whose job a trigger refuses (the `missed call email enqueue
  failed` record); each `no_answer` frame's arrival counted from its ring
  and required to fall between 29.5 s and 31.5 s, so a wrong timer reads
  differently; an accepted call outliving its ring deadline; both free
  afterwards;
- frames nested to encoding/json's limit and past it, as heartbeats and
  through an active call (a signal, an end with a number no float64 holds
  10,000 levels down, an end whose deep member is valid). These do not
  include a deep `game_join_offer`; that step is in `game.mjs` (below);
- a receiver and then a caller whose user row is gone when initiate reads
  it, under a friendship that is still there: both lookup-failure rows,
  both parties freed;
- 80 declines in one burst on one socket (the per-connection bucket);
- the `app_logs` rows since the start (level, category, user, message,
  metadata, event code, component, error kind, occurrences), the
  `email_delivery_jobs` rows and the row count of every table. Call ids
  that only a lookup-failure row names are labelled in call order before
  the rows are sorted.

Unit tests cover what a script cannot reach or cannot time:

- `p2p::tests` (29 with `p2p::signal::tests`): the state machine in every
  order, Go's `p2p_call_timeout_test.go` and `p2p_signal_test.go` cases,
  timers stopped by each terminal action, the marshalled frames; and the
  async half run against a fake backend and the real hub with two devices
  a side: the ring and its deadline (short timer), an answer on one device
  outliving the deadline, decline and cancel, either party's last device
  leaving while ringing and while active, busy and stranger refusals, a
  failed user lookup (cleanup, row, both freed), a call that ends while its
  users are read (not announced). Two of them were described too
  generously before wave 13 and are now named for what they check:
  `the_deadline_ends_a_ringing_call_once_and_reports_a_job_that_was_not_written`
  calls the deadline directly, twice (the second finds the call stale),
  with and without a job that cannot be written; it has no accept in it.
  `a_read_without_a_pool_connection_fails_as_gos_does` checks the error
  each of `Db`'s reads gives when the pool has no connection to give; it
  does not count acquires, so that `Db` takes one connection per read rests
  on its code (`Db::friends` and `Db::user` each pass the pool), not on a
  test. Added in wave 13: `an_accept_racing_the_deadline_has_one_winner`
  runs an accept and the deadline at the same instant 200 times on a
  four-thread runtime and requires exactly one winner each time (either
  the call is active, both parties got `p2p_call_accept` and the deadline
  found it stale, or it ended unanswered, both got `p2p_call_end` and the
  accept was refused with `not found: call not found`); both outcomes
  occur (one run: the accept won 2 times, the deadline 198).
- `p2p::signal::tests`: the decoder vectors taken from the Go binary's
  encoding/json and the `Validate` table.
- `hub::inbound::tests`: the range cases, the nesting counter, the range
  check bounded on a 10,000-deep frame, a frame at Go's limit handled and
  one past it refused, and the ordered dispatch (run, discarded once
  shutdown began, panic recovered with Go's record; the record's message
  and attributes are checked, not that it is written). Wave 13:
  `a_deep_game_join_offer_decodes_to_no_answer_on_the_deep_frame_thread`
  decodes a `d` nested 9,998, 1,000 and 129 levels deep on the deep-frame
  thread (no answer, as Go) and a valid offer. It checks the decode's
  result only, and passes on the old queueing too.
  `a_deep_game_join_offer_from_a_game_connection_queues_nothing` (second
  review) goes through the handler: a connection registered with the hub
  sends a 9,999-level `game_join_offer` through `handle` (the deep-frame
  thread) and nothing is queued for its user; a valid offer is queued (the
  control). A current-thread runtime cannot run a queued job before
  `busy` is read. With the decode moved back into the job (the old code)
  it fails ("the deep offer was queued"). It shows where the decode runs,
  not the overflow itself; the `game.mjs` step shows that.
- `hub::tests::stop_waits_for_the_running_callback_and_discards_the_queued`
  (wave 13): a user callback that runs for 300 ms is finished when
  `Serial::stop` returns, the two queued behind it never run, one
  submitted afterwards never runs, and a server broadcast still runs.
  Checked against the change: with the wait in `stop` removed the test
  fails ("returned before the running callback ended"). It drives
  `Serial` only.
- `hub::tests::hub_shutdown_joins_the_running_callback_before_closing_connections`
  (second review): `shutdown_of`, the body of `hub::shutdown`, on a hub of
  the test's own with one registered connection, a user callback running
  for 300 ms and one queued behind it. When it returns, the callback has
  ended, and it found the connection still registered and not kicked and
  sent it a frame, which arrived; the queued one never ran; the
  connection is removed and kicked; it returns 1. With
  `hub.serial.stop().await` deleted from `shutdown_of` it fails ("the
  callback ran to its end with its connection registered and open").
- `game.mjs` (wave 13): after the replayed offer, alice sends a
  `game_join_offer` whose `d` is nested 9,998 arrays deep (9,999 levels
  with the frame, about 20 KB), then the replayed offer again. Go answers
  the deep one with nothing and the replay as before; the connection stays
  open (`offers.deep`, `offers.replayedAfterDeep`,
  `offers.aliceAfterDeep`). Before the fix the Rust server died at the
  deep frame and the script failed with ECONNREFUSED. Second review: rerun
  on a release build with the decode moved back into the job
  (`rs-mutant-ab.exe`, which also has the shutdown wait deleted; that
  mutation acts only once a stop begins, and this script raises none): the
  script failed with `fetch failed`, ECONNREFUSED on its port, and wrote no
  output. The harness keeps neither the server's exit code nor its log, so
  that the process died at the deep frame was not seen; the unit test
  below is the check that fails without the fix.
- `shutdown.mjs` scenario `hubCallback` (second review): bob connects;
  alice's `users` row is held `FOR NO KEY UPDATE` by a psql session; alice
  connects, so her first-connect callback reads her row and then waits on
  `UPDATE users SET status` (`updateHeld` 1); the stop is raised and the
  row released 1.5 s into it, inside the callback's five seconds
  (`BroadcastContext`, `server/services/channel_permission_service.go:34`).
  Go: at the release the process is alive, "hub shut down" is not yet
  logged and bob's socket is open; then the UPDATE commits, bob gets
  alice's `presence_update` (online), the hub closes both sockets
  (`connections_closed` 2), the stop goes on and exits 0. The Rust build
  matches. Against a release build with `hub.serial.stop().await` deleted
  (`rs-mutant-ab.exe`, which also has the deep-offer decode moved back into
  the job; that acts only on `game_join_offer`, which this script never
  sends) the scenario differs: "hub shut down" is logged
  before the release, bob's socket has already ended and he gets no
  presence, and the first-connect line comes after the hub line. Against a
  build with `hub::shutdown` moved after `close_pool` in `main.rs`
  (`rs-mutant-c.exe`): see the second-review section. Before the stop,
  carol, whose `pref_status` is `offline`, connects alone; `invisibleLine`
  is whether her first connect logged `user connected as invisible
  (pref_status=offline)` (true on both; the Rust server had no such line
  before this round, `git grep` at 2406ee5c finds none).

Existing scripts rerun on both servers after the wave 11 change and again
after the merge with a5995b65, each identical between Go and Rust:
`p2p.mjs`, `ws.mjs`, `applog-copy.mjs`, `game.mjs`, `hub-rest.mjs`,
`email.mjs`, `voice.mjs`, and after the merge also `notifier.mjs` (the
online-friend notifier shares `fully_disconnected` with the P2P hook).

`cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings`
and `cargo fmt --check`, all `--release --offline`, are clean.

## What still differs, and why

- **Info lines.** Go's `service.p2p_call` INFO lines (`call initiated`,
  `call accepted`, `call declined`, `call ended`, `call ended due to
  disconnect`) are written to stderr in the Rust server's line format, not
  slog's. They never reach `app_logs` on either server.
- **Database error text.** `failed to get user by id: <driver text>` in the
  `error` metadata of the lookup-failure row carries sqlx's text where Go
  has pgx's (through `logx::db_err_text`, as elsewhere). The script reaches
  the row through a missing user (`not found` on both); the driver text
  needs the database itself to fail during the read.
- **Error text order for a malformed deep frame.** A frame nested past
  10,000 levels is refused as `exceeded max depth` without being parsed.
  encoding/json reports the first error in reading order, so a syntax error
  that comes before the 10,001st bracket gives its own text in Go. Rust
  writes its own text for syntax errors anyway (`logging.md`, "invalid
  message from client"); only the text of that WARN differs.
- **Deeply nested HTTP bodies (not P2P, not fixed here).** The crash that
  the deep-frame thread prevents for WebSocket frames still happens for
  HTTP bodies: `POST /api/auth/login` with `{"email":` and 9,998 nested
  arrays (no account needed) ends the Rust process (the connection is
  reset, then refused), where Go answers 400 `bad request: username is
  required`; `/api/auth/register` likewise (Go: 400 `invalid request
  body`). gojson's parser recurses per level on a 2 MiB worker. The fix
  belongs in `gojson.rs` or the body readers, outside this branch's files.
- **`runtime_telemetry`.** `p2p.mjs` removes that table from its row
  counts: Go's runtime stats logger writes a row on its own clock. It is an
  open difference of its own, not a P2P one.

## Review follow-ups (wave 11)

- **Range check cost (major).** The check built a path string per JSON
  node of every frame before the rate limiter (about 77 ms and 100 MB for a
  20 KB frame nested 10,000 deep). Fixed: one pass with no allocation on
  every frame, the path only for a number out of range (see `inbound.rs`
  above). Measuring it showed a worse problem: a frame nested 10,000 deep,
  which Go accepts, overflowed the worker stack and ended the Rust
  process. Fixed with the depth count and the deep-frame thread. Proof:
  `hub::inbound::tests` and the deep steps of `p2p.mjs`.
- **Async half untested, transitions unwalked (minor).** Fixed: service
  tests on the async half (listed above) and the script steps for the
  caller leaving a connected receiver, the deadline's time, the refused
  job and the lookup failures.
- **Shutdown admission not atomic with the submit (minor).** Fixed:
  `dispatch_owned_callback` checks and submits under the hub lock.
- **Missed: Hub.Shutdown stops the dispatcher.** Queued callbacks are now
  discarded once shutdown began. Joining the in-flight ones belongs to the
  shutdown sequence in `main.rs`/`hub.rs`, outside this task's files; it is
  listed under "What still differs".
- **Missed: a panicking callback is recorded.** Fixed: Go's `presence
  callback panic recovered` record, and the user's queue goes on.
- **Missed: one connection for three reads.** Fixed: a connection per
  read, so a pool failure on a user read gives the lookup's own error, the
  cleanup and the row, as Go.
- **Missed: INFO lines are eprintln, not slog.** Not changed: they reach
  `app_logs` on neither server and nothing outside the process's stderr
  sees them (Go `server/services/p2p_call_service.go:148`, Rust
  `crates/server/src/p2p/mod.rs:369`).

## Lines of other notes that are now false

Not edited here, as instructed.

`crates/server/PARITY.md`, "Open differences", under "Go features with no
Rust counterpart":

```
- **P2P calls.** The `p2p_call_*` and `p2p_signal` ops are accepted,
  rate-limited and dropped. (`hub.md`)
```

`crates/server/parity-notes/hub.md`, line 89 (false for P2P; the
game-activity half was already false since `game.md`):

```
The voice ops go to the voice module (`parity-notes/voice.md`). The P2P and game-activity ops are known, rate-limited and dropped; those domains are not ported.
```

`crates/server/parity-notes/hub.md`, line 123 (same):

```
- P2P and game activity are not ported, and their ops are dropped. Voice is ported (`parity-notes/voice.md`); `voice_states_sync` carries the live states.
```

`crates/server/parity-notes/w11-shutdown.md`, line 69, is not false but now
incomplete: `hub::shutdown()` is awaited and stops and joins the ordered
callbacks before it closes the connections (see `hub.rs` above).

```
| `hub.Shutdown()` and its "hub shut down" line | `hub::shutdown()`; the line carries `connections_closed` |
```

`crates/server/parity-notes/logging.md`, line 176, the words `p2p calls,` in
the "Not routed" list:

```
  directory creation, p2p calls, JoinChannel cleanup and MoveUser
```

## Review follow-ups (wave 13, second review)

The review of the wave 13 work found no code defect and two checks too
weak: nothing reached `hub::shutdown` itself, and the deep-offer unit test
passed on the old queueing.

- **No check covered `hub::shutdown` joining the dispatcher.** Right: the
  only test drove `Serial::stop`. Go: `server/ws/hub.go:261-298` (flag,
  `presenceCallbacks.shutdown()`, then collect and close the clients),
  `server/ws/hub_presence_callbacks.go:279-305`, `server/main.go` (Hub
  Shutdown before `srv.Shutdown` and `db.Close`). Now two checks:
  - unit test `hub_shutdown_joins_the_running_callback_before_closing_connections`
    on `shutdown_of`, the body of `hub::shutdown`. Fails with
    `hub.serial.stop().await` deleted (release build, recorded).
  - `shutdown.mjs` scenario `hubCallback`: a first-connect status UPDATE
    held across the signal. Go and this branch identical. Fails against a
    release build with `hub.serial.stop().await` deleted (`atRelease`
    shows "hub shut down" already logged and bob's socket ended; bob gets
    no presence). Fails against a release build with `hub::shutdown`
    (and its line) moved after `close_pool` in `main.rs`: "hub shut down"
    comes after the audit log and backup lines in every scenario's
    records, and in `ws` one socket ends with ECONNRESET instead of FIN.
- **The deep-offer unit test passed on the unfixed queueing.** Right. The
  test is kept and says it checks the decode only. Added
  `a_deep_game_join_offer_from_a_game_connection_queues_nothing`, through
  `handle` on a registered connection; it fails with the decode moved back
  into the job (release build, recorded). The `game.mjs` deep step was
  rerun against a release build with that change (and the shutdown-wait
  deletion, which a run without a stop does not reach): the script failed
  with ECONNREFUSED and no output; where the server ended was not seen.
  Against this branch it matches Go.
- **Found while doing so: two INFO lines missing.** The new scenario's
  records showed Go's `user connected with status from pref_status`
  (`server/init_callbacks.go:199`) with no Rust line. Fixed in
  `hub/presence.rs`, with its sibling `user connected as invisible
  (pref_status=offline)` (`:175`). Checks: the `hubCallback` records (the
  first) and its `invisibleLine` field (the second), both on Go and Rust.
- **Found, not fixed: a first-connect callback past its five seconds.**
  Go's callback runs its read and UPDATE under `BroadcastContext` (5 s);
  past it the statement fails and Go logs `failed to get user for
  first-connect presence` or `failed to update status on first connect`
  with the driver's deadline text (`server/init_callbacks.go:147-182`).
  The Rust callback wraps the whole run in `tokio::time::timeout` and
  logs nothing when it fires. The `hubCallback` scenario stays inside the
  five seconds. Matching it needs Go's error text for a pgx statement cut
  by its context, which this round did not take from the Go binary.

Second-review runs, Go against this branch's release build (copied to
`rs-fixed.exe`), each script alone on ports 9700-9739: `shutdown.mjs`
(with `hubCallback`; run again after `invisibleLine` was added, with the
Go binary under another file name), `game.mjs`, `ws.mjs`, `notifier.mjs`,
`hub-rest.mjs`, `voice.mjs`, `applog-copy.mjs`, `email.mjs` and
`voice-gaps.mjs` identical, exit 0 on both. `p2p.mjs` failed on both
servers in its first run (ECONNREFUSED partway, on each server's own port,
as in the wave 13 runs above); rerun with the Go binary under another file
name it was identical, exit 0 on both. `cargo build`, `cargo test` (513
passed, 2 ignored), `cargo clippy --all-targets -- -D warnings` and
`cargo fmt --check`, all `--release --offline`, are clean.

## Review follow-ups (wave 13)

The review of wave 11 (`reviews/w12-p2p.json`) found the branch not ready
for one defect and one overstatement, and wave 11 had handed over the
shutdown join.

- **A deep `game_join_offer` ended the process (major).** Fixed: the
  offer is decoded where the frame is read and only the decoded input is
  queued (`hub/inbound.rs` `game_join_offer`, `game/mod.rs`). Go:
  `server/ws/game_join.go:57-77`, `server/game_join_offer_adapter.go:17-31`.
  Check: the deep step of `game.mjs` (fails without the fix: the server
  dies), and a unit test of the decode on the deep-frame thread. The other
  inbound ops were checked; none queues a raw nested value (see
  `inbound.rs` above).
- **In-flight callbacks were not waited for at shutdown (handed over in
  wave 11).** Fixed now that the shutdown port is merged: `Serial::stop`
  and `hub::shutdown` (see `hub.rs` above). Go:
  `server/ws/hub.go:261-276`, `server/ws/hub_presence_callbacks.go:279-305`,
  `server/main.go:520`. Check: the unit test
  `stop_waits_for_the_running_callback_and_discards_the_queued`, which
  fails with the wait removed. (That test drives `Serial` only; the second
  review's checks below reach `hub::shutdown` and its place in `main.rs`.) The wait
  cannot hang on a client that stopped reading: a callback's frames go out
  through `Client::send_event`, a `try_send` that never waits, as Go's
  `sendEvent` does not.
- **The note claimed coverage the tests did not give (minor).** Fixed:
  the two tests are renamed for what they check and the text above says
  so; the race of an accept with the deadline now has a test of its own.
  One connection per read is still proved by reading the code only.

Wave 13 runs, Go (`hichat-go.exe`) against this branch's release build,
each script alone on ports 9700-9739, after the merge of 8bd70514 and the
changes above: `game.mjs`, `p2p.mjs`, `shutdown.mjs`, `ws.mjs`,
`hub-rest.mjs`, `voice.mjs`, `notifier.mjs`, `applog-copy.mjs`,
`email.mjs` and `voice-gaps.mjs` identical; `outbound.mjs` differs only in
the three ALPN `h2` lines and `path-ids.mjs` only in its four retry-after
lines, both already documented. Three first runs are not counted: in
`ws.mjs`, `notifier.mjs` and one `game.mjs` the Go server stopped
answering partway through (ECONNREFUSED) while the Rust one did not. The
cause was not found (the harness deletes the server log); other agents'
`hichat-go.exe` processes ran at the same time. Rerun with a copy of the
same Go binary under another file name, all three matched. One
`shutdown.mjs` run differed in `writeHeld` (Go 2, Rust 1): that count reads
`pg_stat_activity` for the whole shared test cluster, so another run's
blocked UPDATE counts too. Rerun, it matched, and the pre-change build gave
the same value.
