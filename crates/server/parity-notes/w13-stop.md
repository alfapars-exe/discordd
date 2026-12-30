# Wave 13: the stop sequence and statement cancellation (review follow-ups)

Branch `server/w13-stop` from `8bd70514`, settled after its review on
`server/w13-stop-settle`. It closes the minor points of
`reviews/w12-shutdown.json` and `reviews/w12-export-time.json` that concern
the stop and `pgcancel`. Each item below gives the Go source it follows and
the check that fails without the change.

## 1. Voice activity writer (`src/voice/ops.rs`)

**The cancel no longer waits for a pool connection.** The writer used to
await `pg_cancel_backend` on the main pool, so its stop could run up to
10 s (`acquire_timeout`) past Go's 5 s budget. A statement is now run on a
`pgcancel::Session`. When the write's context ends, the caller gets Go's
error at once. Go's text is `context canceled`, or `timeout: context
deadline exceeded` once the statement is in flight (pgx v5.12
`pgconn/errors.go:164-178`), and `context deadline exceeded` while still
waiting for a connection. The connection is closed in the background as
pgx's `asyncClose` does (`pgconn/pgconn.go:830-862`). A deadline during
the extra `SELECT pg_backend_pid()` now counts as one during the
statement, so it reads `timeout: ...`.

**Admission is one lock.** `stopped` and the queue's sender sit under one
mutex. Stop sets `stopped` and drops the only sender (Go's
`close(w.queue)`) under it; enqueue checks and sends under it
(`voice_activity_writer.go:71-84, 95-100`). An update racing the stop
either gets in before the close or is refused silently. It is never
counted as dropped. The drain `Notify` is gone: `recv()` returns `None`
once the closed queue is empty.

Checks:
- unit test `voice::ops::tests::an_enqueue_racing_the_stop_is_never_counted_as_dropped`
  (200 rounds of four senders racing one stop, after which the receiver
  closes, as the worker does; every update reported as queued must be in
  the queue and none counted as dropped). With an enqueue that checks and
  sends without holding the lock it fails (`left: 1, right: 0`);
- `a_full_queue_counts_and_a_stopped_writer_does_not`;
- `shutdown.mjs` `windowTimeout` (record text, stop within 3..7.5 s, no
  UPDATE waiting at 8 s).

## 2. Metrics collector (`src/voice/collector.rs`)

**Every statement runs under collectAll's context.** The context is the
lifecycle plus 60 s, through `pgcancel::Session` (`under`).
- A stop during the snapshot insert logs `insert failed` (or `insert
  unavailable snapshot failed`) with `failed to insert metrics snapshot:
  context canceled` (`metrics_collector.go:334-336, 425-427`).
- A stop during the purge logs `purge failed` with `failed to purge old
  metrics: context canceled` (`:206-213`).
- In both cases the statement is cancelled on the server.
- The list stays silent on a stop and logs on the deadline (`:182-189`).
- Both stop checks are now `ctx.Err()`: cancel or deadline (`:197, 202`).

**The ticker starts after the first collection returns** (`:144-148`). It
keeps Go's phase with one held tick (`MissedTickBehavior::Skip`).

Checks:
- unit tests `the_schedule_starts_after_the_first_collection` (a ticker
  made before the first collection gives a second start at 600 ms, not
  800 ms) and `a_statement_cut_off_fails_with_the_context_error`;
- `shutdown.mjs` `collectorStatements` (below).

## 3. Workers cut by the stop (`src/shutdown.rs` `Worker`, `src/main.rs`)

`Worker` has three ways to stop:
- **`new`:** abort and join, unchanged.
- **`cooperative`:** the worker gets a `Cancel`; stop cancels it and waits
  (`cancel(); <-done`).
- **`cancel_only`:** stop cancels and does not wait. The maintenance
  sweeper's loop reads the cancel only between sweeps (3a).

Workers whose Go loop logs a batch cut by the cancel see the cancel. Every
repository call of a batch runs through `pgcancel::under` (`CallCtx` when
a batch makes several), the port of the `context.WithTimeout` Go gives the batch:
- the call in flight when the context ends fails with pgconn's text
  (`context canceled`, `timeout: context deadline exceeded`), and its
  statement is cancelled on the server;
- every later call is refused with `ctx.Err()` (`context deadline
  exceeded`), as database/sql refuses an ended context;
- the worker's own error paths then build Go's text.

| Worker | Go | Rust |
| --- | --- | --- |
| e-mail delivery, 45 s | `email_delivery.go:291-312`. The stop only cancels, without waiting. `email delivery batch incomplete` is logged with `delivered` and one joined text per failed step. | `cancel_only`. |
| message reminders, 10 s | `reminder_service.go:181-222`. Cancel and wait. `reminder delivery failed`. | `cooperative`. |
| channel notifications, 15 s | `channel_message_notification_worker.go:114-140`, `failBatch` `:107-112`. Cancel and wait. `channel notification batch failed`, with the step's prefix and `(also failed to schedule retry: ...)`. | `cooperative`. |
| channel delivery, 10 s a tick | `channel_delivery.go:176, 208-288`. Cancel and wait. The claim is silent on a stop and logged on the deadline. A cut publication logs `channel outbox retry scheduling failed`, a cut acknowledgement `channel outbox acknowledgement failed`. The viewers are resolved under `BroadcastContext`, which the stop does not cut. | `cooperative`. |
| DM delivery, 10 s a tick | `dm_delivery.go:88, 113-167`, likewise. The preparation and retention sweeps log a cut too. | `cooperative`. |

Kept as `new` (abort), because Go writes nothing for a batch cut by the
stop:
- friend anniversaries and server events (`friend_anniversary_worker.go:63`,
  `server_event_worker.go:69`: `err != nil && ctx.Err() == nil`);
- voice usage delivery (`voice_usage_delivery.go:40-43`);
- DM upload cleanup (`dm_upload_cleanup.go:33`: `!errors.Is(err,
  context.Canceled)`);
- account asset cleanup (`account_asset_cleanup.go:63-67`: returns before
  any record when `ctx.Err()`);
- readiness and the owner watch.

Checks:
- unit tests `shutdown::tests::a_cooperative_worker_finishes_its_record_before_stop_returns`
  and `a_cancel_only_stop_does_not_wait`;
- `shutdown.mjs` `workerBatches`: a reminder claim and a notification
  commit held on locks until their own bounds, then again at the stop;
- `shutdown.mjs` `deliveries`: a channel and a DM event claimed and held
  before publication, once until the tick's ten seconds, then at the stop;
- `shutdown.mjs` `emailBatch`: two claimed jobs, the first held in its
  eligibility read at the stop.

Go and Rust are identical in all three. The server built from `d2ce913e`
differs in each: bare `context canceled` / `context deadline exceeded`
texts, cut statements still waiting (2 for 1 at 17 s), and no delivery
records at all.

## 3a. The maintenance sweep (`src/maintenance.rs`)

This replaces what an earlier version of this note, and the `stopMaintenance()`
line of `w11-shutdown.md` ("cancelled and joined"), said about the sweeper.

**The stop leaves a running sweep alone.** Go's stop is `close(stop)`, read
by the loop between sweeps (`maintenance.go:216-227`), and the sweep runs
under `context.Background()` (`:172`). It neither ends the sweep nor waits for
it. The sweeper was aborted here, and once a dropped `Session` was cancelled
on the server, a stop during the expired-export purge left the row behind.

**The sweep's minute ends it as Go's context does** (`:172`). The statement
in flight fails with `timeout: context deadline exceeded` and is cancelled
on the server. Every later step is refused, and each writes its own record
(`:174-213`): export cleanup, archive worker recovery, link previews, and
the census with one line per table. Before, the sweep was dropped whole with
one console line that Go does not have, and nothing reached `app_logs`. A
failed archive recovery was not a record at all.

**`db.Close` does not wait for a connection in use** (`close_pool` in
`main.rs`). Go closes `db.freeConn` only (`database/sql/sql.go:931-963`).
sqlx's close first waits for every connection, which was bounded at 10 s, so
a sweep still waiting for a lock would have held up the exit. The idle
connections are now closed first, and 250 ms are left for those on their way
back to the pool.

Checks:
- `shutdown.mjs` `maintenanceSweep`. `held`: the process exits while the
  purge waits for a row lock; 1 statement still waits, and the row is gone
  once the lock is released. `released`: the lock goes during the drain, and
  the sweep goes on to delete the old link preview. `bound`: the records and
  `app_logs` rows after the minute. The server built from `4a848300` differs
  in all three (0 waiting and 1 row left; the preview kept; no rows);
- unit test `closing_the_pool_does_not_wait_for_a_connection_in_use`. With
  the old wait it fails (`closed after 2.69s`, the length of the statement).

## 4. voiceOperations admission (`src/voice/lifecycle.rs`)

`Operations` ports `voiceOperations` (`voice_usage_operations.go:13-66`):
- `begin` admits a root operation until `closeAndWait` closes admission.
  The roots are JoinChannel, leaveChannel, AdminUpdateState, MoveUser,
  AdminDisconnectUser and the orphan sweep, which are refused afterwards
  (`voice_state.go:167, 656`, `voice_admin.go:44, 202, 822`,
  `voice_lifecycle.go:77`), and DisconnectServerMember, the access recheck,
  DeleteVoiceChannel and EnforceModerationOnJoin, which go on unadmitted
  (`voice_state.go:896, 1001`, `voice_channel_delete.go:35`,
  `voice_lifecycle.go:764`);
- `child` counts what a root leaves running: usage credits, LiveKit
  removals and mutes, the entrance sound, deleted-channel cleanup. It is
  refused once admission is closed and nothing admitted is running;
- `closeAndWait` waits for both, so a leave running when admission closes
  is waited for, and its credit is admitted as its child.

**A refused credit** belongs to the late caller. The access recheck
awaits it in place, as Go does.

**What still differs:** DisconnectServerMember and DeleteVoiceChannel are
synchronous functions called from `hub.rs`, so a credit refused there runs
in a task that is not counted and the caller goes on first. It takes a
request that outlives the five second drain to get there. Its connection
is closed by then, and neither server's exit waits for the credit.

Checks:
- unit tests `closing_waits_for_a_running_root_and_its_late_child`,
  `closing_admission_refuses_late_credits_once_idle` and
  `open_admission_takes_every_credit`;
- unit test `the_voice_operations_are_tracked`: join, mute, move and
  disconnect are counted while they wait for a database that never
  answers, and a leave's removal and credit after it returned. With
  `begin` taken out of `move_user` it fails (`MoveUser is not counted
  while it runs`).

## 5. `email/mod.rs`

The doc comment and `#[allow(dead_code)]` are back on `send_diagnostics`.
This is cosmetic, so it has no check.

## 6. `pgcancel` (`src/export/pgcancel.rs`)

- **The cancel connection.** `pg_cancel_backend` runs on a connection
  dialled for it with the pool's options and closed at once, as pgx dials
  for its CancelRequest. An exhausted pool cannot hold it back. No
  long-lived extra session is kept, so `pg_stat_activity` counts
  (`lock-handover.mjs`, `pool-conn.mjs`) see nothing new between cancels.
- **The abandoned connection.** It is detached from the pool at once
  (database/sql drops a bad connection from its count the same way).
- **One bound.** The cancel, the drain and `close()` all run under one
  15 s bound (`asyncClose`'s single deadline).
- **`Drop` for `Session`.** A session dropped while it holds a connection
  is aborted: the cancel and close run on a spawned task, as pgx's context
  watcher acts whoever ends the context. `finish()` (and `settle(Some)`)
  hands a completed session's connection back to the pool.
- **What a session costs.** sqlx keeps the backend's id private and gives a
  connection no identity to remember it by, so each session asks for it: one
  round trip. `CallCtx` made a session per call, so a delivered event paid
  three. Its calls now follow each other on one connection, and a batch pays
  once per run of calls. sqlx also pings a connection on every return to the
  pool, and those are saved as well. Counted from the code, not measured,
  with the ping:

  | Tick | before this branch | session per call | now |
  | --- | --- | --- | --- |
  | idle poll | 2 | 3 | 3 |
  | one channel event, then the empty claim (4 calls) | 8 | 12 | 8 |
  | one DM event, then the empty claim (4 calls) | 8 | 12 | 6 |

  (A call that sends several statements counts as one here.) **An idle poll
  still costs one round trip more than before this branch.** The connection goes back to
  the pool before anything that is not a call (the viewers' lookup, an
  e-mail send), after a failed call, and at the end of the batch, so no
  worker holds one while it waits for another.
- **Callers outside this file.** Two callers ended sessions by dropping
  them and now call `finish()`: `uploads/cleanup.rs` (on a pass within its
  bound) and `export/archive.rs` `purge_expired` (when it ran to its end).

Checks:
- unit test `a_dropped_session_is_cancelled_even_with_the_pool_exhausted`.
  It needs the test database through `HICHAT_E2E_POSTGRES_DSN` and passes
  without running when that is unset. It uses a pool of one connection
  held by the abandoned session, and an outer task aborted while its
  statement waits on an advisory lock. The lock wait ends within 3 s, and
  the pool opens a new connection. Against the previous code this cannot
  happen: the cancel waited for the very pool slot the abandoned statement
  held, and nothing aborted a dropped session.
- unit test `a_batch_asks_for_its_backend_once_and_lets_go_between_other_work`
  (test database). It reads the id query's run count from
  `pg_prepared_statements`. With a session per call it fails (`left: 3,
  right: 1`).
- unit test `a_refused_call_is_not_one_in_flight`: a call refused while the
  batch still holds a connection reads `context deadline exceeded`, without
  `timeout: `.
- unit tests `a_finished_session_returns_its_connection`,
  `the_close_sequence_is_bounded_as_a_whole` and
  `the_texts_are_pgx_and_database_sql`.

## 7. Scripts

**`ctrlrun.mjs`:**
- The launcher is named after a hash of `tools/ctrlrun.rs`. It is built to
  a name unique to the process and renamed into place; a loser of the
  rename uses the winner's file, and leftovers are removed.
- `CTRLRUN_DIR` overrides the directory.
- Check: four concurrent first builds in an empty directory. The old file
  failed three of four (LNK1104) and returned a missing path for the
  fourth. The new one gave four successes and one binary.

**`export-bound.mjs`** lists reservations sorted by name, since the export ids
are random (see Parity).

**Waiting-session counts are scoped to the run's own database.**
`shutdown.mjs` lacked the scope in three places
(`datname = current_database()`). `export-bound.mjs` and
`uploads-cleanup-bound.mjs` already had it.

## 8. Events and records no script ran

**`CTRL_CLOSE_EVENT`:**
- `GenerateConsoleCtrlEvent` raises only CTRL_C and CTRL_BREAK.
  `tools/ctrlrun.rs` now has a pseudoconsole mode (`CTRLRUN_PTY=1`). The
  child runs on a headless pseudoconsole that no other process shares, and
  the command `close` calls `ClosePseudoConsole`. The console host then
  sends CTRL_CLOSE_EVENT to the processes attached to that console, which
  is the server alone.
- A probe program received event 2 and was ended by Windows about five
  seconds later (exit `0xC000013A`). The launcher received nothing.
- `shutdown.mjs` scenario `close`: exit code, the stop's records and the
  table counts.

**`CTRL_LOGOFF_EVENT` and `CTRL_SHUTDOWN_EVENT` are not raised.** Windows
sends them only on a real logoff or system shutdown, to every process in
the session. No API raises them at one console.

**The collector's records:** `shutdown.mjs` scenario `collectorStatements`.
- **`insert`:** another session holds `LOCK TABLE livekit_metrics_history
  IN SHARE MODE`.
- **`purge`:** an old row is held `FOR UPDATE`.
- Compared: the records, the `app_logs` rows, waiting sessions after the
  stop, and the rows once the lock is released.

## Parity

After the first settle pass (`4a848300`), Go on 9860 and Rust on
9880, one server at a time, on a busy machine.

| Script | Result |
| --- | --- |
| shutdown | identical, twice, with `workerBatches`, `deliveries` and `emailBatch` |
| email, campaign, messages, dms, voice, voice-gaps, voice-recheck-pool, ws, hub-rest, messages-core2, notifications, notifier, viewers-errors, lifecycle, startup, diagnostics, channels, members, moderation, server-events, admin-delete, music, p2p, groups, media, verification, export-bound, uploads-cleanup-bound, ops, maintenance, pool-conn | identical |
| outbound | 3 lines (known: Go offers ALPN h2) |
| messages-extras | **Run 1:** the Rust server stopped answering partway (`fetch failed`). **Runs 2 and 3:** identical. |
| multipart-sends | **Run 1:** the Go server stopped answering partway (`fetch failed`). **Run 2:** identical. |
| lock-handover | chains, refuse, zero, lost: no difference. **orphan: inconclusive**, for Rust in the full run and for both servers when run alone: the records named only the owners of other databases on the shared cluster, where other servers were running. Not proved for this branch. |

In the first pass a server went away in the middle of a run once for Go and once for Rust,
and not when the run was repeated. The cause was not found.

**After the sweeper and the per-batch connection (3a, 6)**, the same ports,
each server alone. All identical: shutdown (613 lines; Rust twice),
maintenance, startup, lifecycle, export, export-bound,
uploads-cleanup-bound, ops, pool-conn (`POOL_OPEN=3` for Go, `2` for Rust,
as the script says), messages, messages-core2, messages-extras,
multipart-sends, dms, notifications, notifier, viewers-errors, email,
campaign, ws, hub-rest. The other scripts of the table were not run again.

## What still differs

- A usage credit refused in DisconnectServerMember or DeleteVoiceChannel
  does not hold up its caller (see 4).
- An idle poll of a delivery worker costs one round trip more than before
  (see 6).
- The cancel connection is a full session that counts against
  `max_connections`, where pgx's CancelRequest does not.
- `messages::delivery::recover`, the channel outbox's startup recovery, has
  no bound. Go gives it ten seconds and starts anyway
  (`StartChannelDelivery` in `channel_delivery.go`). It is part of the
  start and predates this branch.
