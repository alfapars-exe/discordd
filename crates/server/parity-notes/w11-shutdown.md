# Wave 11: graceful shutdown, the stop order and the ops review fixes

Branch `server/w11-shutdown`, from `e1006b40`, merged with `a5995b65`.

Three reviewers found that the Rust server stopped only on Ctrl-C
(`tokio::signal::ctrl_c()` under `with_graceful_shutdown`), while Go stops on
`os.Interrupt` and `SIGTERM` (`server/main.go:471`) and a container stop
sends SIGTERM. Rust also drained HTTP first, without a bound, and ran the
stop calls afterwards. Both are fixed here. This note also corrects
`w8-ops.md` where the ops review found it wrong.

## The signal (`src/shutdown.rs`)

`signal.Notify(done, os.Interrupt, syscall.SIGTERM)` becomes
`shutdown::Signals::install()`, called before the listener is bound, as in
Go.

- **Unix:** SIGINT and SIGTERM (tokio's `signal(SignalKind::…)`).
- **Windows:** the five console events, mapped as Go's runtime maps them
  (`runtime/os_windows.go` ctrlHandler). CTRL_C_EVENT and CTRL_BREAK_EVENT
  become `os.Interrupt`. CTRL_CLOSE, CTRL_LOGOFF and CTRL_SHUTDOWN become
  SIGTERM. For these three, the stop gets only the time Windows allows
  (about five seconds for a closed console) before the process is ended,
  in both servers. These three events are not exercised by the script.
- **A second signal during the stop** changes nothing, as in Go. Go's
  channel holds one signal and nobody reads it again, and the handler
  stays registered, so the default action never runs. `main` keeps the
  `Signals` value alive to the end of the process for the same reason. On
  Windows a dropped tokio listener hands the next event to the default
  handler, which ends the process at once.

`a5995b65` brought a second `shutdown.rs` from the outbound branch. Its
`signal()` returned and dropped its listeners, so a second Ctrl+Break
during the stop would have killed the process mid-teardown. This branch's
module is the one kept. The `drain` and `deadline` scenarios below send
extra events during the stop and show both servers ignoring them.

The unix path is cfg-gated and has a unit test
(`shutdown::tests::both_unix_signals_are_received`: SIGTERM, then SIGINT,
then two SIGTERMs while nobody waits, and the process lives on). **It has
never run on Linux:** this machine is Windows, and the test is compiled out
here.

## The stop, step by step

`main.rs` after `signals.recv()`, against `main.go:480-558`. The HTTP
server keeps accepting and answering until `srv.Shutdown`. axum's serve
loop runs in its own task over `linger::LingerListener`, and the stop
drives `linger::Handle`, which is `http.Server.Shutdown` / `Close`. The
`window` scenario checks this.

| Go (main.go) | Rust |
| --- | --- |
| `svcs.LinkPreview.Stop()` | `msgextras.previews.stop().await`: admission closes and flights in the air are cancelled and joined. Their requests, and any later one, answer 503 `PREVIEW_STOPPING`. |
| `svcs.OnlineFriendNotifier.Stop()` | `notifications::online_friends::stop()` |
| "shutting down" | the same line |
| `svcs.MusicBot.StopAll()` | `music.service.stop_all()`: every live bot's queue is kept as a paused session. At this base no bot can be live until the music-audio branch is merged; the call is in Go's position. |
| `musicBridge.Close()` | not ported: the remote music worker bridge does not exist in Rust (`music.md`). |
| `stopRuntimeStats()` | `runtime_stats.stop()` |
| `stopMaintenance()` | the maintenance sweeper's task, cancelled and joined |
| `StopArchiveWorker` (3 min, warning on failure) | `export::archive::installed().stop(180 s)`, same warning |
| `stopAuthMaintenance()` | nothing to stop. Go's refresh-token sweep runs only without the session store, which Rust always has. |
| `stopAccountAssetCleanup()` | the cleanup task, then `status.Running = false` for `/api/health` |
| `stopMessageReminders`, `stopChannelMessageNotifications`, `stopServerEvents`, `stopFriendAnniversaries`, `stopEmailDelivery`, `stopReadiness` | each worker's task, cancelled and joined in this order (`shutdown::Worker`) |
| `stopHubCallbacks()`: `presenceDebouncer.stopAll()`, game activity, voice activity | `hub::stop_callbacks()` (pending offline transitions are dropped), `game::stop()`, `voice::stop_activity_writer()`. The writer closes admission and drains within one 5 s budget. Past it, the writer's context is cancelled. Each write also has its own 5 s context. A statement whose context ends fails with Go's text (`context canceled`, or `timeout: context deadline exceeded` from pgx) and is logged with the repository's prefix. It is cancelled in PostgreSQL with `pg_cancel_backend`, as pgx sends a cancel request, and its connection is closed. Dropped updates are counted and reported as "voice activity updates dropped". |
| `stopVoiceMaintenance()` | `voice::stop_maintenance()`: the orphan sweep and the AFK checker |
| `metricsCollector.Stop()` | `collector.stop()`: its lifecycle is cancelled, a Hetzner request in flight ends at once, and "stopped" is printed where Go prints it (below) |
| `ShutdownVoiceStateFanout()` | `voice::shutdown_fanout()` |
| `hub.Shutdown()` and its "hub shut down" line | `hub::shutdown()`; the line carries `connections_closed` |
| `srv.Shutdown(5 s)`; on error the "HTTP shutdown deadline exceeded" warning and `srv.Close()` | `http.shutdown(5 s)`, the same warning (it reaches app_logs), `http.close()` |
| `stopChannelDelivery`, `stopDMDelivery`, `stopDMUploadCleanup` | the three tasks, in order |
| `stopSessionTouches()` | nothing is queued. A session's last-active time is written inside its request, before the answer (`auth/repo.rs`). |
| `stopVoiceUsageProducers()` | `voice::shutdown_usage_producers()` waits for the usage credits still being written |
| `stopVoiceSessions()` | `voice::shutdown()`: every remaining session is credited and evicted (LiveKit `RemoveParticipant`, one "removeParticipant: …" line each) |
| `stopVoiceUsageDelivery()` | its task |
| `svcs.Backup.Stop()` | `backup.stop()` |
| `h.Diagnostics.Stop()` | `diagnostics.stop()`: no new mail is queued. A send in flight is cancelled: the wait ends, and a guard in `email/resend.rs` `send_until` cancels the exchange's gohttp context, which shuts its socket. It records `diagnostics_email_failed` with `failed to send diagnostics report: Post "<url>": context canceled`. The call returns when every worker has ended. |
| `logx.SetAppSink(nil)` | `logx::clear_app_sink()`: from here records are printed only |
| `svcs.AppLog.Stop()`, `svcs.AuditLog.Stop()` | `app_log.stop()`, `audit.stop()` |
| `svcs.Backup.Shutdown(3 min)` | `backup.shutdown()` |
| `logx.Flush(2 s)` | flushes Sentry, which is not ported; nothing to do |
| `stopOwnerWatch()` | the owner watch's task. Dropping its dedicated session gives the ownership lock back. |
| `db.Close()` | `pool.close()`, bounded at 10 s. sqlx waits for every connection to come back, and a handler that `srv.Close` left running may hold one. Go's Close waits only for the statement in hand. |
| "server stopped gracefully", return from main | the same line, `exit(0)`. Neither server waits for leftover goroutines or tasks. |
| deferred stops after the last line (`stopServiceCacheWorkers`, `limiters.Stop`, `authMw.Stop`, `permMw.Stop`, the queue waker, `stopOwner`) | end with the process. None of them writes anything. |

### http.Server.Shutdown and Close (`src/linger.rs`)

These follow net/http's `Server.Shutdown`:

- The listener closes first.
- Connections are polled from 1 ms, doubling with 10 % jitter up to
  500 ms.
- An idle connection is closed at once.
- A connection that has not sent its first request counts as idle only
  once it is more than five whole seconds old (`StateNew && unixSec <
  now-5`). So Shutdown waits for a younger one, as Go does.
- A connection with a request in hand is waited for. Its answer carries
  `Connection: close` (`doKeepAlives` is false during the shutdown).
- A hijacked connection (a WebSocket) is no longer the server's concern.

`Close` closes the listener and every tracked connection at once, without
an answer. A handler that is still running finishes in its own task.

### The collector's "stopped" line

Go's worker (`metrics_collector.go:140-160`) checks its lifecycle silently
before and after the first collection; only the select of the ticker loop
logs "stopped". Rust prints the line in the same cases:

- a stop before or during the first collection ends the worker without
  the line;
- a stop while waiting for a tick, or during any later collection, prints
  it.

A stop during a collection abandons the step in hand. A Hetzner request
fails with `Get "…": context canceled`, which is logged like any other
"hetzner API error" and reaches app_logs. The instance then gets no row.

## Launcher for the parity script (`contract/parity/tools/ctrlrun.rs`)

Windows cannot signal one process. `GenerateConsoleCtrlEvent` reaches
every process attached to a console, or one process group of it. ctrlrun
handles this as follows:

1. It starts the server in a private, windowless console
   (`CREATE_NO_WINDOW`) that nothing else shares.
2. For each command on its stdin (`break`, `c`, `kill`) it attaches to that
   console, raises the event and detaches.
3. It puts the server in a kill-on-close job, so killing the launcher never
   leaves the server behind.
4. Its exit code is the server's.

`contract/parity/ctrlrun.mjs` builds it with rustc. `harness.mjs` runs it
through `open(exe, port, { wrap })`, and `h.proc().stdin` takes the
commands.

`a5995b65` had `contract/parity/interrupt-launcher.go` for `outbound.mjs`.
It started the server with `CREATE_NEW_PROCESS_GROUP` and sent CTRL_BREAK
to the group. A process created that way has CTRL+C disabled, and
CTRL_C_EVENT cannot be sent to a group, so that launcher could only test
CTRL_BREAK. Go treats CTRL_C and CTRL_BREAK the same way, and Rust must
too. The Go launcher was removed. Its one extra feature, the kill-on-close
job, is now in ctrlrun, and `outbound.mjs` uses ctrlrun for its
PREVIEW_STOPPING phase.

## Parity

`contract/parity/shutdown.mjs` (new). Each scenario starts the server
under ctrlrun, sets up a situation, raises the event and records what the
stop does. Log records are compared by level, component, message and
attributes, in order. Request access lines are left out: whether the last
one is written before exit is a race in both servers. A run of records
with the same message is sorted, because voice sessions are evicted in map
order.

| Scenario | What is compared |
| --- | --- |
| `idle` (CTRL_BREAK and CTRL_C) | exit code 0, the stop's records, every table's row count unchanged, the paused music queue untouched, nothing answering afterwards |
| `ws` | four WebSocket clients, two in a voice channel on a fake LiveKit, one whose offline transition is still pending: each socket's end (no close frame, the connection drops), the frames before it, the LiveKit calls of the stop (`RemoveParticipant` for each identity), the presence rows left, the table counts |
| `window` | a voice activity write held on a row lock of `servers`, so the stop waits in `stopHubCallbacks` with the listener still open. A new connection's link preview answers 503 `PREVIEW_STOPPING` and `/api/health` answers 200. Once the row is released the stop goes on, and the write lands. A server that stopped accepting at the signal would refuse both probes. |
| `windowTimeout` | the same held write kept past its own five seconds. Compared: the error record "failed to update server voice activity" with `failed to update last voice activity: timeout: context deadline exceeded`, its app_logs row, the stop ending within 3 to 7.5 s, no UPDATE still waiting at 8 s, and `last_voice_activity` still NULL after the release. The build before commit a751f558 differed on all of these: no record, no row, a 13.8 s stop, and the UPDATE landed. |
| `drain` | a login whose body is still arriving, with two more events sent during the drain (ignored). Checks: new connections refused, an idle keep-alive connection closed at once, the server still running after 2 s, then the answer once the body completes (`Connection: close`) and the exit right after it |
| `deadline` | a request that never completes: the 5 s bound, the warning record and its app_logs row (flushed by the stop), the connection dropped without an answer |
| `newConn` | a connection that never sent a byte, kept until it is over five seconds old and then closed, without the warning |
| `archive` | a data export archive being built from a 480 MB attachment: the job and reservation rows after the stop, the budget kept consistent, and the job finishing after the next start |
| `collector` | a collection hanging in its first Hetzner request (a proxy that takes the CONNECT and never answers): a quick stop, no "stopped" line (first collection), the cancelled request's error record and its app_logs row, the proxy connection closed |

Result: identical. Go `hichat-go.exe` ran on 9500 and the Rust release
build of the merged branch on 9510, then the outputs were compared with
`diff`. As a negative control, a Rust build that closed the listener at
the signal was run through the same script. It differed only in the
`window` probes (`no connection: ECONNREFUSED` twice), so the script
catches that defect.

### Scripts rerun

All runs below are Go `hichat-go.exe` (rebuilt by the environment at 10:24
from the same source) against this branch's release build, each script
run on its own.

| Script | Result |
| --- | --- |
| `shutdown` (with `windowTimeout`) | identical, final build |
| `lifecycle`, `ws`, `ops main`, `diagnostics` | identical, final build |
| `config-strict` (with this branch's new cases), `notifier`, `messages-extras`, `startup` | identical (merged build, before the voice activity and collector logging changes, which these scripts do not reach) |
| `outbound` (now on ctrlrun) | identical apart from the ALPN list (`h2`), the difference `w9-outbound.md` already lists. The PREVIEW_STOPPING phase matches: 3 x 503, exit 0, nothing cached. One earlier run, in parallel with other scripts, also differed on the 60 s diagnostics timeout row. Go wrote `context deadline exceeded`; Rust wrote `<deadline exceeded or request canceled> (Client.Timeout exceeded while awaiting headers)`. Run alone, it matched. Go cannot give the second text: its client timer starts after the context's deadline. Rust's `gohttp` decides by the clock (`did_timeout`), so a busy machine can tip it. This belongs to the outbound area; see the report. |

## Unit tests added

- `shutdown`: a `Cancel` follows its stop; stopping a `Worker` cancels and
  joins it; the unix signals (unix only, see above).
- `linger`: closeIdleConns' rules; Shutdown closing idle connections and
  waiting for a request (answered with `Connection: close`); the deadline
  and Close dropping the rest; a new connection kept, a hijacked one left
  alone; the request-end hook at the flush, at a kill, at a drop and at a
  hijack.
- `voice::collector`: both sources, Hetzner alone, the scrape deltas, both
  failing; a stop during the Hetzner request; the worker's schedule and
  which stops end it; a stopped worker never collecting.
- `admin::livekit`: the metrics route with Hetzner and LiveKit answering,
  one of them, and a NaN value (500).
- `ops::hetzner`: a request in flight ends when its context is cancelled;
  a token with trailing blanks.
- `ops::runtime_stats`: the purge cutoff wraps like Go's Duration, with
  vectors computed by Go.
- `email::resend`: an abandoned send closes its connection within 2 s.
- `ops::backup`: the signal-name table; `BACKUP_INTERVAL_*` wrapping like
  Go's Duration (vectors from Go); a non-positive interval ending the
  schedule after one cycle.
- `ops::http_stats`: an abandoned request is observed once, when its
  handler ends.
- `hub::presence`: `stopAll` drops pending transitions for good.
- `diagnostics`: Stop cancels and waits for mails in flight; the cancelled
  record's text with the default and a custom `RESEND_BASE_URL`.

## Integer arithmetic checked for debug builds

CI runs the tests in debug mode, where overflow panics. The new arithmetic:

- `ops/runtime_stats.rs` `purge_cutoff`: `wrapping_neg` and `wrapping_mul`
  on i64 (Go's wrap, on purpose), then an i128 sum and `div_euclid`, which
  cannot overflow. The test uses `i64::MAX` days.
- `linger.rs`: `now - 5` on Unix seconds (i64); `base * 2` on a Duration
  capped at 500 ms; the jitter `base / 10`; `random_below` reduces a u128
  modulo a non-zero u64.
- `voice/lifecycle.rs`: the producers counter is incremented before every
  decrement, so it cannot go below zero.
- `ops/backup.rs` signal names: `usize::try_from` plus `get`, with no
  indexing.
- `voice/ops.rs` dropped updates: `usize` to `u64` with `try_from`,
  `saturating_add` inside `AtomicU64::try_update`, and `rx.len() + 1` as
  `saturating_add`.
- `ops/backup.rs` interval: `wrapping_mul` on i64, as Go wraps;
  `u64::try_from` before it becomes a period; `duration::format_go_nanos`
  uses `unsigned_abs`, so `i64::MIN` is safe.

## What still differs

- **The unix signal path has not run on Linux.** It has a unit test (above)
  and no end-to-end run.
- **A cancelled Hetzner exchange keeps its socket** until the process ends
  or its deadline passes. The exchange runs on a blocking thread
  (`email/resend.rs`'s one-shot client), which cannot be interrupted. The
  caller returns at once with Go's `context canceled` error, and the
  process exits without waiting for the thread (`std::process::exit`).
- **Proxies for the Hetzner client:** see `w8-ops.md`. The one-shot proxy
  support in `email/resend.rs` is another agent's area.
- **musicBridge.Close and Sentry's flush:** these components are not
  ported.
- **A Hetzner body that fails partway** reads `Get "<url>": <cause>` in
  Rust (`ops/hetzner.rs` `once`, the `net` wrapper around
  `resend::exchange`). Go returns the bare read error (hcloud-go
  `client_handler_http.go:22-25`, `populateBody`). `resend::exchange`
  returns one error for the head and the body, so telling them apart
  needs a change in `email/resend.rs`, another agent's file.
- **A Hetzner 3xx** is followed by Go's http.Client (hcloud's default
  client). Rust decodes the redirect's own body (`ops/hetzner.rs` `once`,
  where only 400..=599 counts as an error). The Hetzner API does not
  redirect. Following one is left with the move of this client to
  `gohttp`, which has net/http's redirect rules.
