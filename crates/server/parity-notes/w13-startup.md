# w13: startup, process log, ownership lock, pool

Branch `server/w13-startup`. The Go server decides. `server/` paths are Go
sources, `src/` paths are this crate.

## Process output (item 1, 2)

`contract/parity/process-log.mjs <exe> <port> [scenarios]` starts the server
alone and records every stdout/stderr line in order, per stream, with the
time and ids masked (time= values, slog stamps, pids, run ids, ports).
Scenarios: normal start and graceful stop (text and JSON), LOG_LEVEL=warn, a
request (access log), wait-then-take, refused, lost lock, migration failure,
and `config.*`, one per bad value (LOG_LEVEL, LOG_FORMAT, SERVER_PORT,
JWT_SECRET, ENCRYPTION_KEY, POSTGRES_MAX_OPEN_CONNS,
POSTGRES_CONN_MAX_IDLE_SECONDS, TRUSTED_PROXIES, a non-PostgreSQL
DATABASE_URL, sslmode without TLS, HICHAT_BACKEND_OWNER_WAIT,
BACKUP_DAILY_KEEP, ALLOW_LIVEKIT_*, a dead database port, UPLOAD_DIR over a
file), and `portBusy` (another listener holds SERVER_PORT; the bind fails
after the boot). Added at the end of the branch: `providers` (email and
Hetzner enabled), `livekit` (the platform instance seeded, then its
credentials rotated; nothing listens on LIVEKIT_URL), `families` (what
answers on 127.0.0.1 and [::1] for SERVER_HOST 0.0.0.0, empty and
localhost), `maintenance` (HICHAT_MAINTENANCE=1), `minute` (the `runtime
stats` record after one minute), `sweep` (the boot sweep with an old link
preview and an orphaned attachment) and 13 more `config.*` cases (paths,
export storage, TRUSTED_PROXIES forms, port and host values). Go and Rust are run one after the other and the two JSON
outputs are compared scenario by scenario: every scenario is equal (this was
first claimed without a file answer, a certificate failure or an app_logs row
at LOG_LEVEL=error in any of them; `request`, `config` and `appLogs` have them
now, and the build before differs there in 14 of 405 values). The
build before this branch printed `FATAL could not bind SERVER_HOST:SERVER_PORT`
on stderr where Go prints `server listening` and then
`level=ERROR msg="server error" component=server err="listen tcp
127.0.0.1:<port>: bind: <system text>"` on stdout.

How Go prints, and where Rust does the same (`src/logx.rs`):

- Before `logx.Init` (server/main.go:42-62) slog's default handler goes
  through the standard log package to stderr: `2006/01/02 15:04:05
  file.go:N: LEVEL msg k=v`, Info and up, LOG_LEVEL not applied yet.
  `Rec::at("main.go:42")` carries the file:line Go prints (Lshortfile).
  `config.go:255/274/416` are getenv warnings printed this way.
- After Init (pkg/logx/logx.go) records go to stdout. Text:
  `time=<RFC3339 with exactly 3 fraction digits> level= msg= k=v`; JSON:
  RFC3339Nano with trailing zeros trimmed. LOG_FORMAT defaults to text for
  ENVIRONMENT development/dev/local, otherwise json (config.go).
- Quoting is slog's `needsQuoting` + `strconv.Quote`, JSON escaping is
  slog's `appendEscapedJSONString`, lists go through encoding/json with
  HTML escaping off, durations print as `5m0s` in text and nanoseconds in
  JSON. `tests/logx_slog_go_vectors.jsonl` holds 236 records Go's slog
  printed (generator: `.deps/scratch-backup/startup/vec/main.go`, outside
  the repository) and `records_match_go_slog_output` compares them byte for
  byte.
- pkg/logx/pipeline.go: message 1024 bytes, string attributes 4096,
  secret keys `***`, the 6500-byte budget only from Warn up, the app sink
  only from Warn up and never http_access / skip_app_log /
  service.applog* / app_log.*.
- `logx.Fatal` (pkg/logx/fatal.go:21) logs at Error and exits 1:
  `logx::fatal` with `.at("fatal.go:21")` for the pre-Init case.
- The access log (server/middleware/request_logger.go:212-226): one
  `http request` record per request with event_kind, route, request_id,
  method, path, status, bytes, duration_ms, ip. Debug for /api/client-log,
  /api/version, /api/health, /api/ready and */music/state below 400, and
  Info after 2 s whatever the path (accessLogLevel). `bytes` is what the
  handler wrote (statusRecorder.Write, request_logger.go:100-107): see "Bytes
  in the access log".

Boot lines fixed (reviews/w12-linux.json for_other_agents): `starting`
(main.go:42), `config loaded` with a raw port (main.go:49),
`structured logging initialised` (main.go:64), the database line, the
ownership busy/reclaim/refused/lost records (singleton.go), the FK probe
records (database/integrity.go), the i18n records (en 75, tr 75 keys,
checked against server/pkg/i18n/locales), the music dependency records
(music/bootstrap.go:28-47), email disabled, the audit and collector
records, pprof/frontend/CORS after the services start, `server listening
addr=host:port` before the bind (main.go:474), a bind failure as
`server error err="listen tcp ...: bind: <os text>"` (main.go:476),
`shutting down` (main.go:487), `hub shut down connections_closed=N` and
`server stopped gracefully` (main.go:579).

Library lines. In every scenario above Go's output holds no line from a
library: pgx is opened through its stdlib driver without a tracer or
logger; the LiveKit server SDK prints nothing (the scenarios run with
LIVEKIT_URL empty, as the harness does); net/http's server has no ErrorLog,
and the standard logger would carry only `http: panic serving` and TLS
handshake errors, which these scenarios do not cause. Rust prints no
library line either: sqlx, hyper and the other crates log through the
`log`/`tracing` facades, and no logger or subscriber is installed. A handler
panic was not compared.

Legacy `msg k=v` lines (voice/collector.rs, ops/backup.rs)
go through `logx::line`, which splits the message from the attributes; an
unquoted `err=` takes the rest of the line. Its attributes are bounded and
its error redacted like a record's. Runtime
lines outside these scenarios that other modules still print with
`eprintln!` in the older `LEVEL component msg` form were not converted.

Known difference: Rust prints one extra stderr line (BOOT_NOTE) when pprof
is requested, because there is no pprof in Rust.

### Bytes in the access log

A body of known length counts at once, a streamed one as it is written
(`logx::count_body`, called in `web::entry`); the record is made at the end of
the response. Every file (`servecontent::file_body`) logged `bytes=0` before.
What a handler writes and this server's answer does not carry is reported by
the handler (`logx::handler_wrote`): net/http takes the writes to a HEAD and
drops them (chunkWriter.Write), and a CONNECT's body follows on the bare
connection. http.ServeContent writes nothing to a HEAD, so that is 0.

Checks: `the_access_log_counts_streamed_bodies` (logx),
`the_access_log_counts_what_a_handler_wrote` (frontend), `request` in
process-log.mjs, and `accessLog` in landing, export, ranges, uploads-serve and
frontend (`METHOD path status bytes` of every matching request, sorted;
`h.accessLog` in harness.mjs). Left in frontend's: `/%77s`, which Go's
RequestLogger passes through as `/ws` and this branch logs (2 records), and an
absolute-form target without a path, which Go logs with an empty path and
this server as `/` (3). `server/w13-web` changes the first in web.rs and marks
the second (`linger::EmptyPath`), which the record's path could then read. The
profiles
under /debug/pprof/ differ by design.

### LOG_LEVEL and app_logs

pipelineHandler.Enabled (server/pkg/logx/pipeline.go:84-86) follows the
configured level, so a warning at LOG_LEVEL=error reaches neither stdout nor
the app sink. `Rec::handle` checked the level only when printing and still
wrote the app_logs row; it returns first now. `appLogs` in process-log.mjs
compares the rows of a boot with an orphaned attachment at warn (one row) and
error (none).

### Startup repair records

startup.rs builds its records with `logx::Rec`: the driver's text as pgconn
prints it (`ERROR: ... (SQLSTATE 23503)`), the os.Remove and SafeJoin errors
(`file_errors_read_like_go`), the quoted username and user_id of the admin
bootstrap (startup_repair.go:93-101 quotes them itself) and its created_at as
a time. startup.mjs compares every `component=startup` record whole and in
order; the build before differs in 7 of them.

### Records of the running process

- `runtime stats` (server/health.go:347-376), one per minute, was an
  `INFO metrics ...` line on stderr. It is a record on stdout now;
  `http_routes` is a map (`logx::Val::Map`): `map[route:map[...]]` in text,
  an object in JSON. `maps_print_like_go` compares two lines Go printed
  (`tests/logx_map_go_vectors.txt`), and `minute` compares the record. Its
  numbers are masked (they are the runtime's own); sqlx has no counterpart
  for the db wait and closed counters, which stay 0.
- The sweep's records (server/maintenance.go), the queue waker's warning,
  the export purge, `email service enabled` and the Hetzner record.
- `readiness degraded` / `readiness recovered` (server/health.go:247-257)
  did not exist in Rust. `readiness_logs_only_its_transitions`.

## Listener, maintenance mode, storage, signals

- Listening (`src/listen.rs`). Go's `net.Listen("tcp", host:port)` opens one
  dual-stack socket for an empty, 0.0.0.0 or :: host. Rust answered only on
  IPv4 for the default SERVER_HOST=0.0.0.0. Names use their first IPv4
  address. Error texts are net's (`listen tcp: address 70000: invalid
  port`). An IPv4 peer of the dual-stack socket is unmapped, so client
  addresses read as before. `a_wildcard_host_listens_on_both_families`,
  `listen_errors_read_like_go`, `families`. Not checked: the text of a
  failed host name lookup.
- HICHAT_MAINTENANCE=1 (server/main.go:53-58, maintenance_mode.go):
  `src/maintenance_mode.rs`, `only_the_health_check_is_answered`.
- EnsureDataExportStorage at boot (main.go:158-161): a bad DATA_EXPORT_DIR
  is fatal at boot. The directories are made with Go's modes (upload 0750,
  export 0700).
- TRUSTED_PROXIES addresses: `src/netip.rs`, a port of netip.ParseAddr with
  43 vectors from Go 1.27.5 (`tests/netip_go_vectors.jsonl`).
- SIGTERM or SIGINT before the stop handlers are installed, as PID 1:
  the kernel ignores a default action for PID 1, and Go's dieFromSignal
  (runtime/signal_unix.go:963-996) then exits with 128+signal.
  `die_from_signal_as_init` (`src/main.rs`) does the same. Run in a Linux
  container without network, HICHAT_MAINTENANCE=1, both binaries: PID 1
  SIGTERM 143, SIGINT 130; under `--init` SIGTERM 143. Equal. There is no
  automatic check for this one; a build that exited 2 was caught by this
  run.

## Left as it is

- About 200 `eprintln!` lines of other modules (runtime errors, not in any
  scenario above) still print `LEVEL component msg` on stderr where Go logs
  a record on stdout. They are outside this branch's files.
- Go refuses a dial to a dead loopback port at once on Windows (net turns
  SYN retransmission off for it), Rust after about 2 s. A stop within those
  2 s therefore cuts the metrics collector's first collection in Rust, which
  ends without `stopped`, as Go's does when it is cut there.
- HICHAT_MUSIC_WORKER_TOKEN's bridge is not ported.

## Startup database work

- `pingPostgresWithRetry` (database/postgres.go, postgres_connect_error.go):
  three attempts, a retry only for network_timeout, network_connection and
  server_unavailable, with the Warn `PostgreSQL startup connection retry
  attempt=N category=C` and waits of 500 ms, 1 s. Rust dials the ping with
  its own `PgConnection` (10 s): sqlx's pool would retry a refused connect
  until its acquire timeout and report PoolTimedOut (network_timeout, then
  a kill by the harness), where Go reports network_connection at once.
  `ping_retries_only_transient_failures` and
  `a_dead_port_reads_as_network_connection` fail without it.
- The categories (postgresConnectFailureCode). sqlx returns a handshake
  failure as an io::Error that holds the rustls error. InvalidCertificate
  (unknown authority, wrong host name, expired) is `tls_certificate`, never
  retried; the server's alert is a net.OpError in Go, so
  `network_connection`, retried; any other handshake error, a server without
  TLS (`Error::Tls`) and a hang-up (io.EOF) are `connection_unknown`. The
  host name is looked up on its own first: the system's lookup error comes
  in the system's language and looks like any other afterwards.
  `tls_and_lookup_failures_have_gos_categories`; process-log.mjs `config`:
  wrongCa, wrongHost, wrongClient, noTlsServer, hangUp, noSuchHost. (sqlx
  also trusts the public web roots next to sslrootcert, Go only
  sslrootcert: a server certificate from a public authority would pass here.
  Not changed.)
  Difference: Go's ping connection goes back into the pool and becomes the
  owner's; Rust closes it, so Rust opens one more session at boot.
- The FK probe (database/integrity.go) binds expires_at as
  `$4::timestamptz`: sqlx sends the text parameter in binary with OID 0,
  which PostgreSQL rejects for a timestamptz column (22P03).

## Ownership lock (item 3)

Go (database/singleton.go): `db.Conn(ctx)` checks a connection out of the
pool for good; `SELECT pg_try_advisory_lock(7341982,30)` (:50),
`set_config('idle_session_timeout','30000',false)` (:60), busy retry 5 s
(:77), stale reclaim of an idle `hichat` holder after 60 s (:113-139), and
`Watch`: `time.NewTicker(1s)` (:187) running
`SELECT EXISTS(SELECT 1 FROM pg_locks ... pid=pg_backend_pid() ...)` (:196)
with a 5 s timeout (:177).

Rust (`src/owner.rs`) now does the same on a pool connection (`acquire`
is `pool.acquire()` detached), with the same statements, the 1 s
`interval_at(now+1s)` probe with `MissedTickBehavior::Skip` (a ticker
drops ticks, it does not burst) and the same error texts.

`lock-handover.mjs` measures, per binary, besides the chains, refusal,
zero wait, lost lock and orphan reclaim, a `probe` scenario: the owner
session sampled every 50 ms for 8 s.

Run 2026-12-22 (`lock-handover.mjs <go> <rust> 9910 65`): `differences: []`
over the four chains, refuse, zero, lost, orphan and probe.

| | Go | Rust |
| --- | --- | --- |
| statements on the owner session while serving | `set_config('idle_session_timeout', $1, false)` once, then the pg_locks EXISTS probe | the same two |
| probe intervals (ms) | 1012 990 999 1001 1000 1002 1000 998 (spread 22) | 1009 997 998 998 1011 1003 996 998 (spread 15) |
| owner is the server's oldest session | yes | yes |
| owner session killed while serving | exit 1 after 526 ms, `level=ERROR msg="backend ownership lost; stopping service" component=boot`, lock free | exit 1 after 509 ms, same line, lock free |

A second run on the final build (`... 9910 65 refuse,zero,lost,probe`):
`differences: []`; probe intervals Go 1003 998 1001 999 1000 1000 1001 999,
Rust 1019 999 989 1000 997 1005 1008 996; lost exit after 664 ms (Go) and
468 ms (Rust). Its first run showed the one-time set_config for Go only
(the sampling began before Go's first probe and after Rust's), so
`statements` now lists what repeats and `firstStatementSeen` the first.

No keep-alive statement besides the probe on either side: the 1 s probe
keeps the session well inside its own 30 s idle_session_timeout.

## Pool (item 4)

| setting | Go database/sql | Rust sqlx 0.9.0 |
| --- | --- | --- |
| POSTGRES_MAX_OPEN_CONNS (8, 2..256) | SetMaxOpenConns: hard cap, owner included | max_connections, owner included |
| POSTGRES_MAX_IDLE_CONNS (= open) | SetMaxIdleConns: putConnDBLocked (sql.go:1547-1576) gives a returned connection to a waiting request; with none waiting it closes it when the idle list is full; 0 keeps none | `capped_pool`: every connection goes back, then `close_excess` closes the idle ones beyond the cap. Was ignored before this branch. |
| lifetime 30 min | SetConnMaxLifetime: checked when a connection is handed out and by the cleaner; no jitter | max_lifetime: checked on release and by the reaper; no jitter |
| POSTGRES_CONN_MAX_IDLE_SECONDS (300, 1..1800) | SetConnMaxIdleTime: the cleaner runs every min(lifetime, idle) and closes connections idle longer | idle_timeout: the reaper runs every min(lifetime, idle) and closes connections idle longer |

Neither side has lifetime jitter, so a burst of connections opened
together expires together on both. Both close an idle connection between
idle-time and about twice idle-time after its release (the cleaner's and
the reaper's period). sqlx hands out the longest-idle connection and
database/sql the most recently returned one: under light load Go keeps
reusing one connection and lets the others age out, Rust rotates through
them and keeps them all warm. This is sqlx's queue and is not changed
here. `crates/server/tools/statement-log.mjs`, run for both on the final
build: the statement shapes of all 16 samples are equal; the backends a
request ran on:

| request | Go | Rust |
| --- | --- | --- |
| servers, history, historyAround, me (cold and warm) | 1 | 1 |
| channels (cold, warm) | 1, 1 | 2, 2 |
| bans (cold, warm) | 1, 1 | 2, 2 |
| send (cold, warm) | 2, 2 | 6, 6 |
| sendKeyed (cold, warm) | 2, 1 | 6, 2 |

Go checks out per statement and gets the connection it just returned;
sqlx gives each checkout the longest-idle one, so Rust's count is its
number of checkouts.

`pool-conn.mjs` now runs with POOL_OPEN=3 for both servers (both keep the
owner in the pool) and adds `idle`: open 8, idle 2, idle time 3 s, six
requests parked on a table lock, then the server's sessions counted every
500 ms for 7 s (owner included). The script compares a shape (every
sample at most 3 sessions, the owner held) and prints the raw counts on
stderr: the order differs (below) and a Go run against a Go run differs
too (`before` read 2 or 3 depending on when an idle connection aged out).

First run 2026-12-22, `POOL_OPEN=3 node contract/parity/pool-conn.mjs <exe> <port>`
(raw series then still compared): every step equal except `idle`. With the
shape, on the final build: no difference; raw series Go
`3 3 3 3 2 2 2 2 3 3 3 3 3 3 3`, Rust `3 3 3 3 3 3 3 3 3 3 3 3 3 3 3`.
Rust before the fix below fails the shape (8 sessions after the burst).

| | before | 6 parked (sessions) | after the lock goes, every 500 ms |
| --- | --- | --- | --- |
| Go | 3 | 8 | 3 3 3 3 2 2 2 2 2 2 3 3 3 3 2 |
| Rust before the fix below | 3 | 8 | 8 5 5 4 3 3 3 3 3 3 3 3 3 3 3 |
| Rust | 3 | 8 | 3 3 3 3 3 3 3 3 3 3 3 3 3 3 3 |

The first version of this branch decided in `after_release` and closed
connections that requests were waiting for, which cost a TLS and SCRAM
handshake each. sqlx does not say whether anyone waits, but its semaphore
hands a released permit to the longest waiting request first, so
`try_acquire` returns nothing while someone does. `close_excess` uses that:
after each return it looks at the pool's own idle count (at 1, 2, 4 ... ms,
because sqlx queues the connection only after a ping) and closes what
`try_acquire` gives it beyond the cap. No count is kept beside the pool's, so
none can go stale; with idle = open (the default) nothing is installed. With a
cap of 0 and a connection still to be opened nobody can be waiting, and
`after_release` closes at once.

`waiters` in pool-conn.mjs: open 4, 300 requests from 30 clients, sessions
opened (pg_stat_database.sessions). Compared: at most 40.

| sessions opened | Go | Rust, decided on release | Rust |
| --- | --- | --- | --- |
| idle 1, 30 clients | 8-10 | 50 | 2-3 |
| idle 0, 30 clients | 11-16 | 310 | 7-9 |
| idle 1, 60 requests one by one | 0 | 30 | 4-7 |
| idle 0, 60 requests one by one | 72-76 | 71 | 65-67 |

Unit tests against a stand-in server that counts sessions:
`waiting_requests_get_a_returned_connection_before_the_idle_cap`,
`at_most_max_idle_connections_stay_after_a_burst`,
`an_earlier_return_does_not_delay_the_idle_cap`,
`a_reaped_connection_frees_its_idle_place`,
`no_idle_connection_is_reused_with_a_cap_of_zero`.

What is left is the queue order: Go lets one of its two idle connections
age out at about 2 s (it reuses the most recently returned one, so the
other sits unused) and opens one again when the workers need it; sqlx
hands out the longest-idle connection, so the workers' polling keeps both
in use and Rust stays at 3. Not changed: sqlx has no option for it.

## Paths (item 5)

UPLOAD_DIR is read with `var_os(..).to_string_lossy()`
(`src/uploads/mod.rs` `upload_dir_from`). Every value that is valid UTF-8
(all values on Windows, where Go also decodes the UTF-16 environment)
reaches the filesystem unchanged:
`a_utf8_upload_dir_reaches_the_filesystem_unchanged` makes the directory
from the kept String and reads the file back through the original OsString.
On Unix a value with bytes that are not UTF-8 is replaced with U+FFFD
(`a_non_utf8_upload_dir_is_not_kept`), so Rust would use another
directory where Go uses the bytes as they are. The other path settings
(DATA_EXPORT_DIR in `src/export/mod.rs`, HICHAT_FRONTEND_DIR in
`src/frontend.rs`, SSL_CERT_FILE/SSL_CERT_DIR) are read with
`std::env::var(..).ok()`: a non-UTF-8 value reads as unset there and the
default is used. Carrying OsString/PathBuf through the upload, export,
frontend and TLS code would touch every path join and is outside this
branch's files; not done. Windows is not affected.

## Test fixes from reviews/w12-linux.json (item 6)

- `a_missing_program_reads_like_go` (src/ops/backup/tests.rs) runs
  `run_command` on an absolute missing path. `run_command` now resolves the
  program as exec.Command does (`command_path`): a bare name through
  LookPath; on Windows an absolute path without an extension through
  lookExtensions, giving `exec: "<path>": executable file not found in
  %PATH%`, and `<path>.exe` as `fork/exec <path>.exe: <ERROR_FILE_NOT_FOUND
  text>`; on Unix `fork/exec <path>: no such file or directory`.
- `look_path_and_run_errors_follow_go` (src/music/metadata.rs) adds a FIFO
  with x bits, which findExecutable accepts through Eaccess (a
  regular-file check would refuse it), writes the script, fsyncs and closes
  it before running it, retries on `text file busy` as Go's own exec tests
  do, and removes its directory from a drop guard.
- `a_refused_dial_reads_like_go` (src/msgextras/fetch.rs): the safe
  dialer's dial, factored out, against a closed loopback port:
  `dial tcp 127.0.0.1:N: connect: connection refused` (`connectex:` and
  the system text on Windows).
- `a_mime_types_file_with_stray_bytes_loads` (src/landing.rs): loadMimeFile
  on a file with 0xE9/0xFF/0xFE bytes still loads its entries.

The whole suite was run in a Linux container (local `rust` image,
`--network none`, the offline registry mounted read-only): 519 passed, 0
failed, 2 ignored. An earlier run was filtered to the eight tests of this branch's items 4-6
(`look_path_and_run_errors_follow_go`, `a_non_utf8_upload_dir_is_not_kept`,
`a_missing_program_reads_like_go`, `a_refused_dial_reads_like_go`,
`a_mime_types_file_with_stray_bytes_loads`,
`a_utf8_upload_dir_reaches_the_filesystem_unchanged`,
the idle cap's test of that build,
`legacy_lines_split_into_message_and_attributes`): 8 passed.

## Parity runs of the first pass

2026-12-22, Go then Rust, one script at a time, while other parity runs
loaded the same machine and PostgreSQL cluster. Every script in
contract/parity was run; no differing line except:

- `outbound` 3 lines (ALPN `h2`), `forms` 8 lines and `frontend` 112 lines
  (`none`: 146, Go's API-only build): the known differences of those
  scripts. The frontend output is identical to that of the build before
  this branch, in both modes.
- `path-ids` 4 lines, 8 in a second run: only the seconds left in `please
  wait N second(s)`, one apart in either direction. `dms` showed one such
  pair in its first run and none in the second.
- `shutdown`: in its first run Go printed two more records after `server
  stopped gracefully` (`data export archive worker recovery failed` and
  `link preview sweep failed`, `sql: database is closed`). Go does not wait
  for a sweep that is still running when it stops (maintenance.go:239);
  Rust aborts it. Two reruns: no difference. The stop sequence is not this
  branch's.
- `lock-handover` (65 s, all scenarios): no difference in the chains,
  refuse, zero, lost and probe. `orphan` could not be compared in one run:
  singleton.go's holder lookup is not scoped to the database, so both
  servers mostly saw the live owners of other runs. Go reclaimed the orphan
  after 62.7 s in the full run; Rust after 61.9 s in two of four reruns and
  after 157 s in a third, always right after the busy record naming it.
  The script used to call a server that saw the orphan only before its 60 s
  a difference; it now calls that inconclusive.

`mfa-login` (Go and Rust) and `reverse` (both directions) are equal.
Negative control: the build before the last conversion differs in `minute`
and `sweep`.

## Parity runs after the settled findings

2026-12-22 and 23, Go then Rust, one script at a time; other runs used the
same PostgreSQL cluster. No differing line in process-log, pool-conn (two
runs), startup, config-strict, applog-copy, applog-http, landing, export,
ranges, uploads-serve, uploads-cleanup, timeouts, gate-body, ops, server-core
and messages; `lock-handover` 65 s refuse, zero, lost, probe: no difference
(chains and orphan not run again). Otherwise:

- `frontend` (big) 143 lines: the 112 known ones and 31 of the new
  `accessLog` (see "Bytes in the access log").
- `export-bound`: one pair of reservations in another order, three times. The
  script sorts them by their random job id.
- `shutdown`: `writeHeld` 1 and 2 in one run (the query counts waiting
  statements of the whole cluster, not of this database), and in a rerun one
  more Go record of a maintenance sweep cut by the stop, as
  above. A third run: no difference.

## Merging

Against server/phase2-contracts at 871a3ae0 there are two conflicts, both in
main.rs:

- the start of `main`: keep that branch's `fn main` with its runtime builder
  and `async fn run()`, and begin `run` with this branch's `early_signals` and
  `HiChat server starting` record in place of the eprintln;
- the hub's shutdown: keep that branch's `let closed = hub::shutdown().await;`
  and this branch's `hub shut down` record.

A trial tree resolved like that passes clippy and the unit tests (648).
server/w13-pg-pem (db.rs, main.rs, migrate.rs, owner.rs), server/w13-web
(linger.rs, logx.rs, ops/http_stats.rs, web.rs) and
server/w13-linux-run-settle (export/archive.rs, uploads/mod.rs) conflict with
this branch as well; w13-web makes an access line of its own, w13-pg-pem maps
the same TLS categories and also the unreadable certificate files this branch
leaves alone.
