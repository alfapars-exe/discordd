# Wave 8: operational background services

Branch `server/w8-ops` (from `95968634`). Commits:

- `c3c31d0e` server(rust): runtime stats logger and telemetry rollup, backup service, Hetzner metrics
- `feee4ccd` parity: ops script (runtime stats, backup, Hetzner) and backup/telemetry settings in config-strict
- (this notes commit)

Three Go services that had no
Rust counterpart: the runtime stats logger with its `runtime_telemetry`
rollup, the backup service, and the Hetzner Cloud metrics source of the
LiveKit collector and of the admin live-metrics route. All three live in
the new module `crates/server/src/ops/`.

## What was ported

| Go | Rust |
| --- | --- |
| `health.go:314` `startRuntimeStatsLogger`, `repository/sqlite_runtime_telemetry.go` (`Insert`, `PurgeOlderThan`), `config/config.go:263` (`TELEMETRY_RETENTION_DAYS`) | `ops/runtime_stats.rs`. A tick every minute (the first one minute after start): the "runtime stats" line (component `metrics`, Go's attributes in Go's order), then the upsert of the minute's row (`bucket_at` = the UTC minute as `YYYY-MM-DD HH:MM:SS`, 2 s limit), and on every 24th tick the delete of rows older than the retention (2 s limit). A failed insert or purge is a warn record ("runtime telemetry insert failed" / "runtime telemetry purge failed", `err` = `failed to insert runtime telemetry: …`), which reaches `app_logs` through `logx` as in Go; a purge that removed rows prints "runtime telemetry purged" with `count` and `retention_days`. `TELEMETRY_RETENTION_DAYS` defaults to 30; a value that is not a positive integer prints Go's warning and keeps 30. |
| `runtime_telemetry.go` `httpStatsAggregator`, fed by `middleware/request_logger.go:205` | `ops/http_stats.rs`, fed from `web.rs` `entry()` (one call, inside the request's logx scope) with the route pattern logx already holds (`METHOD /pattern`, or `unmatched`). Same window numbers, same 512-route cap, same top 32 plus `other`, same histogram bounds and percentile rule, same JSON. `/ws` and the music-worker socket paths are left out as in Go. |
| `ws/client_dispatch.go` dispatch and rate-limit-drop counters (`hub.Stats()`) | two process counters in `ops/runtime_stats.rs`, raised from `hub/inbound.rs` at the same two points (a frame dropped by the per-op limiter; a known op passed on to its handler). |
| `services/backup_service*.go` as it runs on PostgreSQL, `config/config.go:210-262` | `ops/backup.rs` (see "The backup service on PostgreSQL" below). |
| `services/metrics_collector.go:341` `fetchHetznerMetrics`, `:394` `getVCPUCount`; `services/livekit_admin_service.go:418` and `:450` `fetchHetznerMetricsRT`; hcloud-go v2.53.0's client for the two calls used | `ops/hetzner.rs`: the client (`GET /v1/servers/{id}`, `GET /v1/servers/{id}/metrics?end=…&start=…&type=cpu&type=network`), the collector's reading (`collector_fetch`) and the admin route's (`realtime_fetch`), each with its own vCPU cache as in Go. `voice/collector.rs` and `admin/livekit.rs` call them. |
| `main.go:277-294` start order, `main.go:496-557` stop order | `main.rs`: see "Start and stop". |

### The runtime numbers Go takes from its own runtime

The table has columns named after Go's runtime. What Rust writes in each:

| Column / attribute | Go | Rust | Kind |
| --- | --- | --- | --- |
| `goroutines` | `runtime.NumGoroutine()` | tasks alive on the tokio runtime (`Handle::metrics().num_alive_tasks()`) | closest honest value: both count the server's concurrent units of work; the numbers are not comparable one to one (Go also counts runtime and library goroutines) |
| `heap_alloc_bytes` | `MemStats.HeapAlloc` | bytes currently allocated, counted by a wrapper around the system allocator (`ops/heap.rs`, installed as the global allocator in `main.rs`) | closest honest value: live heap bytes in both; Go's figure includes objects not yet collected |
| `db_open_conns`, `db_in_use`, `db_idle`, `diagnostics.db_max_open` | `sql.DBStats` | the sqlx pool's size, size − idle, idle, and its configured maximum | same meaning |
| `db_wait_count`, `diagnostics.db_wait_count_delta`, `diagnostics.db_wait_duration_ms_delta`, and the log-only `db_max_idle_closed_delta`, `db_max_idle_time_closed_delta`, `db_max_lifetime_closed_delta` | `sql.DBStats` counters | **0** | documented zero: sqlx keeps no wait or close counters |
| `ws_unregister_queue_drops_total`, `ws_unregister_queue_len` (log line only) | the hub's unregister queue | **0** | documented zero: the Rust hub has no such queue |
| everything else (`online_users`, `ws_*_total`, `http_*`, `diagnostics.http_routes`, `diagnostics.app_log`) | | the same sources | same |

**What the admin screen shows:** nothing from this table, in either
server. No handler reads `runtime_telemetry` (`repos.RuntimeTelemetry` is
used only at `main.go:294`); the table is operator history, read with SQL.
The "Goroutines" card of the admin LiveKit panel
(`client/src/components/settings/MetricsPanel.tsx`) is LiveKit's own
`go_goroutines` from `/metrics`, which Rust already returned and still
does. So the zeros above are visible only to someone querying the table or
reading the process log.

### The backup service on PostgreSQL

What it does today, stated plainly: **on PostgreSQL the backup service does
not back up the database.** `database.IsRemoteDatabase` is true for every
PostgreSQL DSN (`database/database.go:42`), and the server starts on
nothing else (`database.New`, `database/database.go:89`). So:

- no restore at boot (`backup_service_restore.go:43`);
- no database snapshot, no integrity check, no daily rotation, no prune
  (`backup_service_snapshot.go:63` returns before all of them);
- no final backup at shutdown (`backup_service.go:232`).

What is left, and what `ops/backup.rs` does:

- Without `HF_TOKEN`: one line, "disabled (HF_TOKEN not set)". Nothing else
  ever runs. At shutdown: "shutdown backup skipped: disabled (HF_TOKEN not
  set)".
- With `HF_TOKEN`: "enabled" with bucket and interval; the first cycle five
  minutes after start, then one every `BACKUP_INTERVAL_HOURS` (default 1,
  below 1 → 1; `BACKUP_INTERVAL_MINUTES` ≥ 15 wins). A cycle:
  1. app_logs info row "backup cycle started" `{"db_only":"false"}`;
  2. `BACKUP_WORKDIR` (default `/tmp/hichat-backup`) is created, mode 0750;
     if that fails: error row "backup step failed" `{step:"workdir mkdir",
     error}` and the cycle ends there;
  3. the line "db snapshot skipped: remote DSN, upstream is already
     persistent" (`dsn=***`: Go's log pipeline masks every attribute named
     `dsn`, so the redacted DSN it computes is never printed);
  4. `hf sync <UPLOAD_DIR> hf://buckets/<HF_BUCKET>/latest/uploads`, with
     `HF_TOKEN` and `HF_XET_HIGH_PERFORMANCE=1` added to the child's
     environment only, a 60 minute limit, stdout and stderr captured
     together, never `--delete`. A missing uploads directory skips the
     command and counts as success. A failure is the error row "backup step
     failed" `{step:"hf sync uploads", error:"hf sync: <err> (output:
     <first 1024 bytes>)"}` (the text passes the secret redaction and the
     512 byte cut Go applies);
  5. info row "backup cycle complete" `{bucket, db_only:"false",
     duration_seconds}`, written even when the sync failed.
- Files: only the work directory is created; nothing is written into it on
  PostgreSQL. Rows: only the app_logs rows above; the service has no table.
  Admin endpoints: none.
- Stop ends the schedule, kills a running `hf` and waits for the cycle.
  Shutdown then only prints "shutdown backup skipped: remote DSN, already
  persistent".
- `BACKUP_INTERVAL_HOURS` and `BACKUP_INTERVAL_MINUTES` that are not
  integers stop the server at boot (`failed to load config: invalid
  BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing "x": invalid syntax`); a bad
  `BACKUP_DAILY_KEEP` only warns (the setting has no effect on PostgreSQL).

So what is "backed up" is the uploads directory, one way, without
deletions. The database's durability is whatever the PostgreSQL deployment
provides. This is the same in both servers; it is a product gap, not a
port gap.

### Hetzner metrics

- Without `HETZNER_API_TOKEN` nothing changes (no client, no request; the
  parity run shows no outbound attempt).
- With it: "Hetzner Cloud API enabled" at start. For an instance with a
  `hetzner_server_id`, the collector takes CPU (% of the instance: last CPU
  value ÷ vCPUs) and bandwidth (last `network.0.bandwidth.in/out` values)
  from Hetzner; LiveKit's `/metrics` still gives rooms, participants,
  memory, goroutines and byte counters. A Hetzner failure is the error
  record "hetzner API error" (`instance_id`, `hetzner_server_id`, `err`),
  which reaches app_logs; the counter-delta fallback is used only when
  Hetzner failed and LiveKit answered; the row is "unavailable" only when
  both failed. The admin route `GET
  /api/admin/livekit-instances/{id}/metrics` sets `cpu_pct`, `bw_in_bps`,
  `bw_out_bps`, `hetzner_avail: true` and `available: true` on success and
  ignores a failure, as Go does. The collector caches a vCPU count only
  when the server exists; the admin route caches 1 for a missing server
  (both as in Go).
- Requests are byte-for-byte what hcloud-go v2.53.0 writes (`User-Agent:
  hcloud-go/2.53.0`, `Accept: application/json`, `Authorization: Bearer …`,
  `Accept-Encoding: gzip`), recorded by running hcloud-go itself against a
  local listener. Error texts (`<message> (<code>)`, with the correlation
  id when present; `hcloud: server responded with status code N`), the
  `not_found` rule, and the retry policy (codes `conflict`,
  `rate_limit_exceeded`, `bad_gateway`, `timeout` and plain 502/504; five
  retries; exponential backoff with jitter capped at 60 s) are hcloud-go's.
- Proxies (corrected in wave 11): `HTTPS_PROXY` / `NO_PROXY` are honoured
  only in part. Rust's one-shot client (`email/resend.rs` `proxy_for`) takes
  a plain `http://` proxy without credentials and NO_PROXY host suffixes.
  Go's default transport, which hcloud-go uses, also takes proxies with
  credentials, `https://` and `socks5` proxies, and CIDR or port entries in
  NO_PROXY. With any of those, every Hetzner call fails in Rust ("hetzner
  API error") and the collector falls back to the LiveKit deltas. The
  CONNECT also lacks Go's `User-Agent: Go-http-client/1.1`. Not fixed: the
  proxy code belongs to the e-mail client's owner (see "What still
  differs").
- `HETZNER_API_TOKEN` with trailing blanks: the header writer trims them,
  as Go's `textproto.TrimString` does (wave 11).

### Start and stop

Start (`main.go:277-294` → `main.rs`): the Hetzner client and the metrics
collector, then (after the app and audit log writers) `Backup.Start`, then
the runtime stats logger, then the remaining workers. The backup and
telemetry settings are read in `config.Load`'s position. As corrected in
wave 11, that is after the port, the JWT expiries and the upload and export
limits, and before the JWT_SECRET and ENCRYPTION_KEY checks and LOG_LEVEL /
LOG_FORMAT. DATABASE_URL is checked after `config.Load` returns. So with
JWT_SECRET missing and a bad backup interval, both servers name the
interval, and the telemetry and keep warnings are printed before the
JWT_SECRET failure. `config-strict.mjs` has cases for these.

Stop: the whole sequence of `main.go:480-558`, now on SIGINT, SIGTERM and
the Windows console events, is in `w11-shutdown.md`. The parts from this
wave:

- runtime stats stop before the HTTP drain;
- the collector's stop cancels a Hetzner request in flight, and prints
  "stopped" only where Go's worker does;
- `Backup.Stop` (cancels and joins) and `Backup.Shutdown` last.

`contract/parity/shutdown.mjs` compares the stop with Go's.

## Parity

Go has no setting for the Hetzner endpoint (`hcloud.Endpoint` is a
constant and HiChat passes only the token), so neither server can be
pointed at a fake API. The scripts therefore set `HTTPS_PROXY` to a local
proxy that records each `CONNECT` and refuses it: that shows what each
server tries to reach and how it reports the failure, without leaving the
machine. The answers of a working API are covered by unit tests against a
local fake (below), with expectations recorded from hcloud-go.

| Script | Result |
| --- | --- |
| `contract/parity/ops.mjs main` (new). Without tokens: the first telemetry row after a fixed set of requests and WebSocket frames (columns, bucket format, `online_users`, `ws_dispatch_total` 7, `ws_rate_limit_drops_total` 5, `http_requests`, `http_5xx`, every route key with its counts, the diagnostics and app-log keys, `db_max_open`), the "disabled" line, the two config warnings, no proxy attempt, the live-metrics route for four instances. With tokens: the collector's rows and its `CONNECT api.hetzner.cloud:443` attempts (two: the instance with a non-numeric id never dials), the "hetzner API error" app_logs rows (transport cause masked), the live-metrics answers and their attempts, the upsert replacing a seeded minute row, a refused insert ("runtime telemetry insert failed" row with PostgreSQL's text) and the recovery after it, and one whole backup cycle (rows, `hf` arguments and environment, work directory, log lines, token never printed) | identical |
| `ops.mjs hf-fail` (`hf` exits 3: the "backup step failed" row with the captured output and its masked token, "cycle complete" still written) | identical |
| `ops.mjs no-source` (uploads directory removed: `hf` not run, cycle succeeds) | identical |
| `ops.mjs workdir` (work directory under a file: the cycle ends at "workdir mkdir") | identical |
| `ops.mjs no-hf` (no `hf` on PATH: `exec: "hf": executable file not found in %PATH%`) | identical |
| `ops.mjs purge` (`TELEMETRY_RETENTION_DAYS=2`, rows 72 h, 49 h, 47 h and 24 h old: all kept through tick 23, the two older ones deleted on tick 24, "runtime telemetry purged" count 2) | identical |
| `contract/parity/config-strict.mjs` (extended: 31 cases for `BACKUP_INTERVAL_HOURS`, `BACKUP_INTERVAL_MINUTES`, `BACKUP_DAILY_KEEP`, `TELEMETRY_RETENTION_DAYS`: exit code, which setting is named, the error and warning texts, the quoted value, and the order against the earlier settings) | identical |

Each scenario was run once against the Go binary and once against the
release build of this branch (ports 9860-9879), and the two JSON outputs
compared with `diff`. The backup scenarios wait out the real five-minute
delay and `purge` the real 24 ticks, so the schedule itself is part of
what is compared. The `purge` run and the reruns of the existing scripts
below used the build from just before the last source change (the 500 for
a non-finite Hetzner value in `admin/livekit.rs`, which none of them can
reach); every other run used the final build.

Existing scripts rerun because the change touches their area (request
path, hub inbound, collector, admin LiveKit routes, start-up):
`voice`, `voice-gaps`, `admin`, `applog-http`, `applog-copy`, `diagnostics`,
`ws`, `startup`, `maintenance`, `lifecycle`, `hub-rest`, `music`,
`messages`: all identical (Go against Rust, no diff lines). Several older
scripts mask `runtime_telemetry` in their table counts because Rust wrote
no rows; the masks are now only about timing (how many minutes a run
lasted) and were left alone.

Unit tests (`cargo test --release --offline`, 288 passed), for what the
scripts cannot reach:

- `ops::hetzner` (17): the two requests as hcloud-go writes them; decoding
  of server and metrics answers, including the type-error and missing-field
  texts recorded from hcloud-go; API error objects, plain status errors,
  the correlation id; `not_found`; the retry policy (which answers are
  retried, the count, nothing past the deadline) and the backoff bounds; a
  token that cannot be a header value; the proxy `CONNECT`; id parsing;
  the collector's and the admin route's caches and their arithmetic
  (CPU ÷ vCPUs, last values, a server without series).
- `ops::backup` (14): settings and their fatal texts; the truncation; a
  cycle's command, environment and rows; a failed sync (redaction, the 512
  and 1024 byte cuts); a missing uploads directory; a work directory that
  cannot be made; the disabled service; start-once and the terminal stop;
  stop cancelling a running sync and waiting for the cycle; stop before
  the first cycle; the real runner (both streams, exit status, missing
  program, kill on cancel and at the limit); `MkdirAll`'s results.
- `ops::http_stats` (5), `ops::runtime_stats` (5), `ops::heap` (1): window
  reset, the route cap and "other", percentile buckets, the JSON; the
  bucket format, the retention parsing, the log line, the counters; the
  allocator's count across threads.

## What still differs, and why

- **`goroutines`, `heap_alloc_bytes`**: Rust values of the same meaning,
  not the same numbers (table above). **`db_wait_count` and the `db_*_delta`
  values are 0**; **`ws_unregister_queue_*` are 0** in the log line.
- **The pool numbers** describe each server's own pool (Go's `database/sql`
  pool and the sqlx pool open and close connections on different rules), so
  `db_open_conns` / `db_idle` differ in value. The parity script checks that
  they are positive and add up.
- (Fixed in wave 11.) The HTTP window now observes a request when the last
  byte of its response is on the socket, as RequestLogger does after
  `next.ServeHTTP` returns, so streamed bodies count their write time. A
  request the client abandoned is counted when its handler, which runs to
  completion in its own task, ends (`ops/http_stats.rs`, unit-tested).
- **Process log layout**: Go writes slog lines (`msg=… key=value`), Rust
  writes `LEVEL component message key=value` as the rest of the Rust server
  does. Messages, attribute names and values are the same; the scripts
  compare those. Info lines never reach app_logs in either server.
- **Hetzner transport errors**: the text after `Get "https://…": ` is the
  HTTP stack's own (Go: `Forbidden` from the proxy, dial and TLS texts;
  Rust: its own wording). Go's client also retries a dial or TLS-handshake
  timeout; Rust has only the caller's deadline and, for the collector, its
  stop. That stop ends a request in flight at once with Go's `Get "…":
  context canceled`. The blocking exchange's socket stays open until its
  deadline or the end of the process.
- **Hetzner answers are checked only for the fields HiChat reads**
  (`server.server_type.cores`; `metrics.time_series.*.values`). hcloud-go
  decodes the whole schema, so a malformed field elsewhere in the answer
  is an error in Go and ignored in Rust. A syntax error in the body has a
  generic text (`invalid character in JSON input`), not encoding/json's
  position-specific one.
- **The admin live-metrics route bounds its Hetzner calls at 15 s.** Go
  passes the request's context, which has no deadline of its own (the
  server's 15 s write timeout ends the response, not the call); with
  hcloud-go's retries a throttled API could hold the Go handler for
  minutes after the client has gone. The collector's bound is Go's (the
  60 s collection pass).
- **Hetzner value strings**: hexadecimal floats and digit-separating
  underscores, which `strconv.ParseFloat` also reads, count as unreadable
  (the value stays 0). A "NaN" or "Inf" value makes the admin route answer
  500 as Go's JSON encoder does (`json: unsupported value: NaN`). Since
  wave 11 a unit test drives the route against the local fake for this
  case, for both sources answering and for each source alone
  (`admin::livekit::tests`). The collector's measurement has the same
  tests (`voice::collector::tests`).
- **`mkdir` failure text on Windows** is the system's message for the code
  Go maps `ENOTDIR` to; both servers print it in the system's language. On
  Linux it is "not a directory".
- **A `hf` that cannot be started for another reason than "not found"**
  (for example not executable) has the operating system's text without
  Go's `fork/exec <path>: ` prefix.
- (Fixed in wave 11.) **Graceful shutdown** is covered by
  `contract/parity/shutdown.mjs`, which stops both servers with a console
  event: the stop's records in order, "stopped", "shutdown backup skipped"
  and the drain. The backup service's stop and shutdown (a sync killed by
  Stop) are unit-tested.
- (Fixed in wave 11.) **TELEMETRY_RETENTION_DAYS above 106751** wraps as
  Go's `time.Duration(days) * 24 * time.Hour` does. For example, 999999
  puts the cutoff in the future, so a purge deletes every row, as in Go.
  Unit test with vectors from Go. `BACKUP_INTERVAL_HOURS` and
  `BACKUP_INTERVAL_MINUTES` wrap the same way (they used to saturate):
  - the "enabled" line prints Go's Duration string, negative ones included;
  - a wrapped positive value is the schedule;
  - a zero or negative value ends the periodic loop after its first cycle,
    with logx.Go's "goroutine panic recovered" record (`panic_type`
    `*errors.errorString`; Go's goroutine stack has no Rust equivalent and
    is left empty).
- (Fixed in wave 11.) **A killed `hf`'s signal** is named from Go's full
  table (`zerrors_linux_*.go`; macOS has its own), for example "bus error"
  or "illegal instruction". Before, eight signals had names and the rest
  read "signal N".
- (Fixed in wave 11.) **The collector's own failures** ("failed to list
  instances", "purge failed", "insert failed", "insert unavailable snapshot
  failed") are error records, as Go's `metricsLogger.Error` calls are. They
  now reach app_logs with the repository's wrapped text. Before, they were
  printed only. No script triggers them; the change follows the existing
  "hetzner API error" record.

## Changes to shared files

- `crates/server/src/main.rs`: `mod ops`; the global allocator; the two
  settings loads after `media::limits::load()`; the Hetzner client, the
  collector handle, the backup service and the runtime stats logger at
  Go's start position; the stop calls in Go's order.
- `crates/server/src/web.rs`: one call in `entry()`
  (`ops::http_stats::observe`).
- `crates/server/src/hub/inbound.rs`: two counter calls.
- `crates/server/src/logx.rs`: `Request::elapsed()`.
- `crates/server/src/email/resend.rs`: `proxy_for` and `header` made
  `pub(crate)` (no behaviour change).
- `crates/server/src/voice/collector.rs`, `crates/server/src/admin/livekit.rs`:
  the Hetzner source and the collector's stop.

No new crates.

## "Open differences" lines that can now be removed

From `crates/server/PARITY.md` (as on `server/w6-docs`):

```
- **The runtime stats logger and its `runtime_telemetry` rollup.**
  (`admin.md`)
- **The backup service.** (`admin.md`)
- **Hetzner metrics.** `HETZNER_API_TOKEN` is ignored. (`voice.md`)
```

The sentence further down the same file ("Go jobs with no Rust
counterpart: the runtime stats logger with its telemetry rollup, the backup
service (`parity-notes/admin.md`), the music worker bridge …") should lose
its first two items, and item 4 of the plan list ("Not yet: … the runtime
stats logger and telemetry rollup, … the backup service, the LiveKit
metrics collector …") its mentions of these. In the notes: `admin.md`'s two
"Background jobs" bullets, `voice.md`'s "`runtime_telemetry` in the table
counts" and "Hetzner metrics are not read" are superseded by this note.
