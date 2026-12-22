# Wave 13: the stop sequence and statement cancellation (review follow-ups)

Branch `server/w13-stop`, from `8bd70514`. It closes the minor points of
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
  (200 rounds of four senders racing one stop);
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
- **`cancel_only`:** stop cancels and does not wait.

Workers whose Go loop logs a batch cut by the cancel now see the cancel:

| Worker | Go | Rust |
| --- | --- | --- |
| e-mail delivery | `email_delivery.go:291-312`. The stop only cancels (`once.Do(cancel)`, no wait). The batch fails step by step under the cancelled `batchCtx`, and `email delivery batch incomplete` is logged with `delivered` and the joined texts. | `cancel_only`. `deliver_batch` runs every repository call and the send through `Ctx::step`, which fails the call once the context (stop or 45 s) has ended. The existing error paths then join Go's texts (for example `email delivery retry persistence failed` once per remaining job). The deadline case also stops being a flat `context deadline exceeded` with `delivered=0`. |
| message reminders | `reminder_service.go:181-222`. Cancel and wait; `DeliverDue` fails and logs `reminder delivery failed`. | `cooperative`. The stop during `DeliverDue` logs the warning with `context canceled`. |
| channel notifications | `channel_message_notification_worker.go:114-136`. Cancel and wait; `channel notification batch failed`. | `cooperative`. The stop during a batch logs the error with `context canceled`. This approximates the text, as the 15 s case already did. Go's text depends on the step (for example `read channel notification preferences: context canceled (also failed to schedule retry: context canceled)`). |

Kept as `new` (abort), because Go writes nothing for a batch cut by the
stop:
- friend anniversaries and server events (`friend_anniversary_worker.go:63`,
  `server_event_worker.go:69`: `err != nil && ctx.Err() == nil`);
- voice usage delivery (`voice_usage_delivery.go:40-43`);
- DM upload cleanup (`dm_upload_cleanup.go:33`: `!errors.Is(err,
  context.Canceled)`);
- account asset cleanup (`account_asset_cleanup.go:63-67`: returns before
  any record when `ctx.Err()`);
- the maintenance sweeper, readiness and the owner watch.

**Not converted:** channel and DM delivery. Their claim is silent on a
cancel (`channel_delivery.go:264-270`). A cancel landing between the claim
and the acknowledgement makes Go log `channel outbox acknowledgement
failed` / `retry scheduling failed` (`:276-285`), and Rust drops that
record. That window is a few milliseconds per event.

Checks:
- unit tests `shutdown::tests::a_cooperative_worker_finishes_its_record_before_stop_returns`
  and `a_cancel_only_stop_does_not_wait`.

**Not verified:** no parity script yet holds an e-mail batch, a reminder or
a notification batch open across the stop.

## 4. voiceOperations admission (`src/voice/lifecycle.rs`)

`Operations` ports `voiceOperations` (`voice_usage_operations.go:13-66`):
- `child` is refused once `closeAndWait` has closed admission and nothing
  admitted is running;
- while something runs, a child still joins it and is waited for.

**A refused credit.** Go runs it in the late caller's goroutine. That
goroutine is not counted, and main does not wait for it; the one late
caller main runs itself is ShutdownVoiceSessions, whose credits Rust
writes synchronously (`State::shutdown`). Rust's callers are synchronous
functions (`disconnect_locked`), so the refused credit runs in a task that
is likewise not counted.

**What still differs:** the late caller goes on before its credit is
written. Whether the exit cuts such a credit is the same race in both.
Before this change Rust counted every credit, so the second
ShutdownUsageProducers in `voice::shutdown` waited for late ones that Go
does not wait for.

Checks:
- unit tests `closing_admission_refuses_late_credits_once_idle` and
  `open_admission_takes_every_credit`.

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
- **Callers outside this file.** Two callers ended sessions by dropping
  them and now call `finish()`: `uploads/cleanup.rs` (on a pass within its
  bound) and `export/archive.rs` `purge_expired` (which ran to its end).

Checks:
- unit test `a_dropped_session_is_cancelled_even_with_the_pool_exhausted`.
  It needs the test database through `HICHAT_E2E_POSTGRES_DSN` and passes
  without running when that is unset. It uses a pool of one connection
  held by the abandoned session, and an outer task aborted while its
  statement waits on an advisory lock. The lock wait ends within 3 s, and
  the pool opens a new connection. Against the previous code this cannot
  happen: the cancel waited for the very pool slot the abandoned statement
  held, and nothing aborted a dropped session.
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

Each script was run alone: Go (`hichat-go.exe`) on 9860, then Rust on 9880.

Results are given per run, in order.

| Script | Result |
| --- | --- |
| shutdown | **Run 1:** with the probe of the new scenario still matching only the statement's start, it differed. Rust's `INSERT` is laid out over several lines, so the probe read 0 waiting for Go and 1 for Rust. The archive scenario also differed: at the signal Go was still building the archive (`building|`, then `failed|archive_failed`), while Rust had finished it (`ready|`, ledger `ready|t|f|t`). That is the build racing the signal. **Run 2** (probe whitespace-insensitive): identical, including the archive scenario (both `building|` then `failed|archive_failed`) and the new `collectorStatements` and `close` scenarios. Both log `insert failed` / `purge failed` with `context canceled`, leave no statement waiting, and write no row. Under `close` both exit 0 with the idle stop's records. |
| export-bound | **Runs 1 and 2:** 6 lines; the reservations list was ordered by the random export id. **Run 3**, with the list in the names' order: identical. |
| ops | **Run 1:** 18 lines. Both sides failed on timing-bound waits: Go on the backup cycle, Rust on the telemetry tick after the CHECK constraint. **Run 2:** identical. |
| notifier | **Run 1:** 63 lines. Go's online-friend notification hit a lock timeout (`could not obtain lock on relation "friendships"`); Rust matched the earlier reference run. **Run 2:** identical. |
| dms | **Run 1:** 4 lines (rate-limit wait 4 s against 5 s). **Run 2:** identical. |
| messages-extras | **Run 1:** the Rust server stopped answering just before the link-preview step (`fetch failed`). The cause was not determined: the server log went with the run directory, and the Application event log has no crash event for it. **Runs 2, 3 and 4** (Rust alone for 3 and 4): identical to Go. |
| uploads-cleanup-bound, pool-conn, lifecycle, diagnostics, ws, startup, voice, email, messages | identical |
| lock-handover | PASS |
| outbound | 3 lines (known: Go offers ALPN h2) |
| voice-gaps | 1 line (known) |

## What still differs

- The channel notification record on a stop says `context canceled`. Go's
  text depends on the step (see 3).
- Channel and DM delivery drop the acknowledgement or retry records of an
  event cut by the stop (see 3).
- A refused late usage credit does not hold up its caller (see 4).
- The cancel connection is a full session that counts against
  `max_connections`, where pgx's CancelRequest does not.
