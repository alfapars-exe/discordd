# w9-export-time: export archives, local time, %q, the user lookup

Branch `server/w9-export-time`, from `7da25cb7`, and the review fixes on
`server/w11-export-time`, from `e1006b40`. Go 1.27.5 (the version of both
Dockerfiles) is the reference for the standard-library behaviour ported
here, pgx v5.12.0 (`server/go.mod`) for the driver's.

## What changed

### Local time (`src/localtime.rs`, new)

Go keeps a `time.Now()` in `time.Local` unless the code says `.UTC()`. The
database never brings a zone back: every time column is `timestamptz`, the
session runs with `timezone=UTC` and pgx scans into UTC
(`server/database/postgres_dialect.go:22-24`). So local time shows only where
an in-memory `time.Now()` is printed, split into a date, or moved by calendar
arithmetic. Those places, found by reading every `Format`, `Date`, `Year`,
`Month`, `AddDate` and JSON-marshalled `time.Time` in `server/`:

| Go | What it does in local time | Rust now |
|---|---|---|
| `repository/sqlite_message.go:362-388` | a message edit answers with `edited_at = time.Now()` | `messages/service.rs`, the edit answer only |
| `services/account_asset_cleanup.go:69-77` | `last_checked_at`, `last_success_at` of the cleanup status | `uploads/cleanup.rs` |
| `repository/sqlite_metrics_history.go:205-217` | the history cutoff, formatted without a zone and compared as UTC | `voice/localtime.rs` |
| `services/livekit_admin_service.go:530,574`, `services/voice_token.go:294,307`, `services/voice_state.go:619`, `repository/voice_access.go:41` | the quota year and month | `voice/localtime.rs` |
| `services/livekit_admin_service.go:604-621` | days until the quota reset: two local midnights, `int(Hours()/24)` | `voice/localtime.rs` |
| `services/app_log_service.go:198,373` | the app log retention cutoff, `AddDate(0,0,-7)` then `.UTC()` | `admin/applog.rs` |

`localtime.rs` is a port of the parts of Go's `time` package behind
`time.Local`, with no new crate:

- **Unix** (`zoneinfo_unix.go`): `TZ` unset reads `/etc/localtime`; `TZ=""`
  and `TZ="UTC"` are UTC; a leading `:` is dropped; an absolute path is read
  as a TZif file and nothing else is tried; any other name is looked up in
  `/usr/share/zoneinfo/`, `/usr/share/lib/zoneinfo/`, `/usr/lib/locale/TZ/`
  and `/etc/zoneinfo`; a file over 10 MiB or one that does not parse is
  skipped. What was asked for and not found there (`localtime`, the path,
  or the name) is then looked up in `$GOROOT/lib/time/zoneinfo.zip` when
  `GOROOT` is set and not empty, by a port of `loadTzinfoFromZip`
  (`zoneinfo_read.go:403-509`): the end record in the last 22 bytes, the
  central directory walked for the exact name, a stored entry only, the
  local header checked against the directory. Nothing found is UTC.
- **Windows** (`zoneinfo_windows.go`): `GetTimeZoneInformation`, and
  `initLocalFromTZI`'s table: one zone when there is no daylight rule
  (`-Bias`, `StandardBias` ignored), otherwise this year's rule laid over the
  hundred years before and after. `TZ` is ignored, as in Go. The earlier code
  asked only for the bias in force now and applied it to every instant.
- **TZif** (`zoneinfo_read.go`): versions 1, 2 and 3, the 64-bit block, the
  POSIX rule footer, and the cache Go fills for the moment of loading.
- **Lookups** (`zoneinfo.go`): `lookup` with `lookupFirstZone`, and
  `tzset` with its name, offset, rule and Zeller's-congruence helpers for
  instants past the last transition.
- **`time.Date` and `AddDate`**: field normalization and Go's choice of
  offset in a daylight saving gap or repeated hour.
- **Printing**: `MarshalJSON`'s RFC 3339 form (`Z` only at offset zero,
  otherwise `±hh:mm`) and `Format("2006-01-02 15:04:05")`.

Two corrections came with it. The history cutoff used today's offset for an
instant up to 30 days back; it now uses the offset of that instant. The days
until the quota reset were counted as whole calendar days; Go measures hours
between two local midnights and truncates, so a spring daylight saving change
inside the span gives one day less (unit-tested on the US Pacific rule).

### Cleanup pass at its 30 s bound (`src/uploads/cleanup.rs`)

Rust wrapped the pass in a timeout and reported an empty result when it
fired. Go's `RunOnce` returns the counts so far with the context's error. The
pass now counts into a result owned by the loop, which survives the abandoned
step; the step in flight is not counted, as in Go.

The statement the pass was waiting on is cancelled on the server when the
bound fires (see "A statement its bound or context abandons" below). Before,
it stayed queued for the lock with the advisory lock every pass takes first
(`7341982002`), so each later pass stopped there with all counts at zero and
one more pool connection pinned, for as long as the other session held its
row. The same lock is taken by export creation, account anonymization,
ownership transfer, the music session writes and (shared) the message
notification worker and server deletion, which all queued behind the dead
pass. Go's next pass gets the advisory lock, counts the URLs ordered before
the held row again and waits on the row in its turn; Rust now does the same.

### A statement its bound or context abandons (`src/export/pgcancel.rs`, new)

Go hands the context to pgx. When it ends while a statement waits for the
server, pgconn closes the connection in the background (`asyncClose`,
`pgconn/pgconn.go:830-866`): a CancelRequest for that backend on a new
connection, then Terminate, then the socket, all inside fifteen seconds. The
statement ends at once, its transaction rolls back and its locks are free.
sqlx sends nothing when a query future is dropped, and returns the
connection to the pool through a ping that first waits for the abandoned
statement's answer.

`pgcancel::Session` is the connection of one bounded piece of work. Its
statements run on `conn()`; when the bound or the context ends first,
`abort()` (or `settle(None, session)`) cancels the backend, reads the
connection dry and closes it, in the background, inside the same fifteen
seconds. It is used by:

- the cleanup pass (30 s, `account_asset_cleanup.go:63-64`);
- `cleanupSupersededArchive` (5 s, `sqlite_data_export_archive.go:964-981`);
- the archive worker: `StartPendingArchives`' recovery (5 s), the look for
  pending work after the loop (5 s), the thirty-second recovery of the idle
  loop (5 s), `failArchive` and `releaseArchiveReservation` (5 s each, not
  bound to the worker), and under the worker's or the job's context the
  claim, the look for a building archive, the budget reservation, the
  publish and the lease renewal. `PurgeExpired` has no bound in Go and has
  none here.

The lease renewal changed with it: the heartbeat task was aborted when the
job ended; it now ends as Go's goroutine does, on the job's end or the
context's, and the job's context is cancelled last, after the reservation is
released (the order of `processPendingArchive`'s deferred calls).

### `%q` (`src/strconv_print.rs`, generated; `src/social/mod.rs`)

`go_quote` now takes printability from a table generated out of
`strconv.IsPrint` by `tools/gen-strconv-print.go` (741 ranges, Unicode 17).
`voice::state::go_quote`, a reduced copy that also quoted a query value
(`invalid period %q`), calls the same function. Every caller is affected:
the "user … not found" text, the invalid-period text, and the audit metadata
of channels, roles, member roles, moderation, nicknames and message deletes.

`strconv.Quote` writes a byte that is not UTF-8 as `\xhh`
(`strconv/quote.go:40-47`). `go_quote_bytes` is the byte form with that
rule; `go_quote` calls it. Two callers can hold such bytes in Go and now
pass them on: the `period` query value of both metrics history routes
(`metrics_history_service.go:37,55`; read with the new
`auth::handlers::query_get_bytes`, the raw unescaped value), and on Unix an
environment value in `strconv.ParseInt`'s error text (`media/limits.rs`; on
Windows Go has already decoded the UTF-16 value, an unpaired surrogate
becoming U+FFFD, and so does Rust). Every other caller takes a value read
from the database or decoded from a JSON body, which Go has made valid
UTF-8 before `%q` sees it.

### The user lookup and audit snapshots (`src/auth/user.rs`, `src/audit.rs`)

`userRepo.GetByID` and `GetByUsername` (`sqlite_user_lookup.go:17-44`) scan
`platform_ban_reason`, `platform_banned_by` and `platform_banned_at`; Rust's
shared column list stopped before them. They are read now, with Go's scan
rules: NULL in either text column or an infinite `platform_banned_at` makes
the row unreadable. Seen from outside: such a user gets 401 "user not found"
at the gate and 500 at login, and an audit row naming that user has a NULL
snapshot. The actor and target snapshots of one audit row now share one
two-second deadline (`audit_log_service.go:330-337`); each had its own.

### Export archives (`src/export/archive.rs`, `src/main.rs`)

**zip64**, as `archive/zip/writer.go` of Go 1.27.5 writes it for a stored
entry with a data descriptor:

- the local header never changes (version 20, sizes zero);
- the data descriptor has 64-bit sizes when the entry is over 4 GiB - 1;
- a central directory entry whose size or offset reaches 4 GiB - 1 gets
  reader version 45 and a zip64 extra field after the timestamp field,
  holding only the values that reach the limit, in the order size,
  compressed size, offset; its 32-bit fields are capped at `0xFFFFFFFF`;
- the zip64 end record and locator are written when any entry needed a zip64
  field, or the entry count reaches 65535, or the directory's size or offset
  reaches 4 GiB - 1; the classic end record is capped.

**Worker stop.** `StopArchiveWorker` (`sqlite_data_export_archive.go:515-529`,
called from `main.go:498-505` with a three minute context):

- *What Go waits for*: the worker goroutine's end, which is the loop's exit
  plus the last five-second look for pending work. On timeout it logs
  `data export archive worker shutdown failed` (component `boot`, `err`).
- *What it leaves behind*: `workerStopping` stays set, so nothing starts a
  worker again in this process (the maintenance sweep's
  `StartPendingArchives` still recovers leases). A job cancelled before or
  during the estimate is `failed`/`worker_interrupted`; from the build on it
  is `failed`/`archive_failed`, its temporary file removed; either way the
  reservation is released under fresh five-second contexts. A commit cut off
  after the rename is ambiguous: file and reservation stay.
- *What a restart does*: failed jobs are not retried. Pending jobs nobody
  claimed are started by `StartPendingArchives`. A job the process died with
  (or the ambiguous case) is found by its expired lease and becomes
  `failed`/`worker_interrupted`, its reservation `abandoned`.

Rust mirrors this: `Archive::stop` sets the stopping flag, cancels the
worker and waits for it; `kick` refuses once stopped; every database step of
the loop, the reservation and the publish is bound to the worker's context
(a cancelled step is dropped and its statement cancelled on the server, as
described above); the rename is
done on the worker's thread so the "renamed" flag cannot trail the file.
`main.rs` calls it after the music stop and before `hub::shutdown()`, and
logs Go's warning through `logx`.

## How it was verified

`cargo build --release --offline`, `cargo test --release --offline`
(402 tests pass, one ignored), `cargo clippy --release --offline
--all-targets -- -D warnings` and `cargo fmt --check` are clean.

Unit tests against bytes and values written by Go (each tool is under
`tools/`, its output under `tests/`):

- `localtime-vectors.go` → `localtime_go_vectors.txt`: 12 zones from Go's
  own `zoneinfo.zip` and 21 TZif files built for the purpose (Julian,
  day-of-year, reversed, default and quoted rules, a footer Go rejects, a
  last transition ten days old so the load-time cache matters, version 1, a
  file with no transitions, and five files Go refuses). For each: offsets on
  a grid from 1900 to 2110 and at every change of offset to the second, the
  JSON and SQL text forms, `time.Date` across gaps and repeated hours and
  with fields out of range, and `AddDate`. About 6,000 checks, all equal.
- The Windows table is checked against Go's offsets for `America/Los_Angeles`
  and `Australia/Sydney` from 2009 to 2035, built from the rule values of
  Go's own test zones (`usPacific`, `aus` in `zoneinfo_windows.go`), and for
  a zone without daylight time.
- `initLocal`'s choice of file is tested with real files under a temporary
  directory that stands for `/`, through the function the Unix build calls
  (`init_unix`): `TZ` unset, empty, `:`, `UTC`, a name, `:name`, an
  absolute path, no zone database at all, the order of the four
  directories, a file that is not a zone file or is a directory, a file of
  exactly 10 MiB and of one byte more.
- `localtime-zip-vectors.go` → `localtime_zip_go_vectors.txt`: two archives
  built with `archive/zip` (entries with a data descriptor, with sizes in
  the local header, with a local extra field, a deflated entry, entries that
  are not zone files; the second archive with a comment). The tool runs
  itself again with `GOROOT` set to a directory holding the archive, so
  `time.LoadLocation` reads it with `loadTzinfoFromZip`; 22 lookups, 5 that
  Go loads (offsets at eight instants) and 17 it refuses, all equal. A
  second test places the archive among the sources: after every directory,
  for each kind of `TZ`, only under a `GOROOT` that is set and not empty.
- `localtime-callers-vectors.go` → `localtime_callers_go_vectors.txt`: the
  quota date (`now.Date()`), `daysUntilNextReset` (the Go function copied
  into the tool), the app log cutoff (`AddDate(0,0,-7)`) and the history
  cutoff text, in twelve zones, around every change of offset of 2026 (from
  five weeks before to three days after, at clock times inside the skipped
  and the repeated hour) and around each month's end. 5,688 checks, all
  equal; over 1,500 of them fail for a server that reads UTC, and the test
  asserts that.
- `quote-vectors.go` → `quote_go_vectors.txt`: `strconv.Quote` at every edge
  of `strconv.IsPrint` (one input holding the code point before, at and
  after each change), 19 hand-picked strings, and 31 inputs that are not
  UTF-8 (lone and cut-short lead bytes, continuation bytes, surrogates,
  overlong forms, values past U+10FFFF, each next to text and escapes).
- `zip64-vectors.go` → `zip64_go_vectors.txt` (8.5 KB): eight archives made
  by `archive/zip` at the boundaries: an entry of 4 GiB + 1, of exactly
  4 GiB - 1, of one byte less; a second entry starting exactly at 4 GiB - 1
  and one byte earlier; 65534 and 65535 entries. The stream is recorded with
  its runs of zeros counted, and compared whole where it is short, by its
  SHA-256, its length and its last 98 bytes everywhere. The layout does not
  depend on the bytes of an entry, so the test that runs with every
  `cargo test` tells the writer how many zeros an entry holds
  (`put_zeros`) and takes the CRC of that many zeros from a matrix power
  (`crc32_of_zeros`, itself checked against the byte-wise CRC); it compares
  the same eight streams in well under a second. The variant that writes
  all 21 GiB is `#[ignore]`d (`cargo test --release -- --ignored zip64`; it
  passed, 8.4 s in release).
- The worker: `Work` (own flag, parent flag, deadline, a waiting step
  returning at once), `stop` with no worker, and `stop` on a worker whose
  claim query hangs on a socket that never answers (the loop ends at once,
  the state is cleared, a short wait times out because the last look for
  pending work is not cancellable in Go either, a second stop returns, and
  `kick` starts nothing). The socket is on a port the system picks.

Parity scripts, Go binary against the Rust binary, output identical. This
machine runs at +03:00, so local time and UTC are told apart:

| Script | What it shows |
|---|---|
| `localtime.mjs` (new) | an edit's `edited_at` is `+03:00` and the same instant as the stored row; create, list and an emoji's `created_at` are `Z`; the cleanup times are `+03:00`; the 24 h history reaches 21 hours back and the 7 d history 3 hours less than seven days |
| `uploads-cleanup-bound.mjs` (new) | four URLs due, the first still referenced, the third's row locked by another session across two passes. Pass 1 at its bound: `Removed: 1, Referenced: 1`, one failure, no success time, the warning logged, no session of the server left waiting for a lock and the pass's advisory lock free (one advisory lock stays held throughout: the server's ownership lock). Pass 2 a minute later: the referenced URL counted again (`attempts=2`), waiting on the held row, then `Referenced: 1`, two failures. Pass 3 after the release: everything done. The Rust binary of `e1006b40` differs from Go in nine lines (sessions left waiting, two holders of the advisory lock, the second pass with `Referenced: 0` and `attempts=1`) |
| `export-bound.mjs` (new) | with the archive budget row locked by another session: replacing an export answers 201 after about five seconds and leaves no session waiting for the lock; the archive worker's thirty-second look for expired leases waits, and eight seconds later nothing waits. The Rust binary of `e1006b40` leaves one session waiting each time |
| `quote-snapshot.mjs` (new) | `%q` over twelve kinds of input in "user … not found", in `invalid period`, and in stored channel and role audit metadata; ten `period` values that are not UTF-8 on both history routes, the answer compared byte for byte (the Rust binary of `e1006b40` differs in all twenty); the gate, login and audit snapshots for user rows Go cannot scan |
| `export`, `uploads-cleanup`, `uploads-expressions`, `localtime`, `messages`, `voice`, `media`, `friends`, `users`, `account`, `lifecycle`, `admin`, `w8-admin`, `config-strict`, `maintenance`, `startup`, `applog-http` | unchanged, identical |

## Already matching: an expression's `created_at`

The task and `uploads.md` item 4 say Go prints an emoji's or sticker's
`created_at` in local time. It does not. `sqlite_emoji.go:25-50,83-88` scans
the column into a string and passes it through `dbTextToRFC3339`
(`sqlite_notification.go:176-182`), and the value comes from the database in
UTC (`postgres_dialect.go:24`). `localtime.mjs` shows `Z` from the Go binary
on this +03:00 machine, the same as Rust
(`src/uploads/expressions.rs`, `rfc3339_nano`). Nothing was changed.

## What still differs, and why

1. **The Unix build of `localtime.rs` was type-checked, not run.** What
   needs a Unix target is now seven lines: `TZ` and `GOROOT` read as bytes
   (`OsStringExt::into_vec`) and a path made from Go's path bytes
   (`OsStr::from_bytes`). Everything else, file reading included
   (`read_file`, `read_at`, `zip_entry`, `init_unix`), is the same code on
   every platform and is tested on Windows with real files. The pinned
   toolchain (1.99.1) has no Linux standard library installed here; the
   module and its tests were type-checked with `rustc 1.93.1 --target
   x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and
   `x86_64-apple-darwin` (`--emit=metadata`, no linker), and a line broken
   on purpose inside the `cfg(unix)` block failed that check and passed the
   Windows one. The APIs used are stable since Rust 1.0. Not shown by any
   of this: a run on Linux (the real `/etc/localtime`, usually a symbolic
   link; a zone directory read as a file, which fails at `open` on Windows
   and at `read` on Linux, both giving the next source); the whole crate
   compiling and linking for Linux (its C dependencies cannot be built
   here); and Go's own behaviour for each `TZ` case on Unix, which was read
   from `zoneinfo_unix.go` and cannot be run on Windows, where Go ignores
   `TZ`. The archive reader is the exception: Go ran it here.
2. **Go's zone sources that are not ported.** `time/tzdata` is not linked
   into the Go server (no import, no `timetzdata` tag), so there is nothing
   to port. `runtime.GOROOT()` falls back to the GOROOT of the build when
   the variable is unset; both Dockerfiles build with `-trimpath`, which
   makes that value empty, and Rust reads only the variable. A Go server
   built without `-trimpath` would also look under its build machine's
   GOROOT path. A central directory cut short inside an entry makes Go
   panic (`zoneinfo_read.go:459-466` slices without checking); Rust takes
   the archive as unusable and falls back to UTC.
3. **Local time's callers are covered by Go vectors, not by a parity run.**
   The quota month, the reset-day count and the two cutoffs differ from UTC
   only near a month's end or across a daylight saving change; this
   machine's zone (+03:00, no change) reaches neither, and Go on Windows
   cannot be given another zone. They are compared with Go in twelve zones
   by `localtime_callers_go_vectors.txt` (above), through the functions the
   handlers call (`days_until_reset_in`, `Zone::fields`, `add_days_in`,
   `sql_text_in`), not through HTTP.
4. **The shutdown path was not run end to end.** The harness stops servers
   with `taskkill /F`, and both servers shut down only on a console control
   event, which cannot be sent to one process here without reaching others
   on the same console. The failure codes a cancelled job gets were ported
   by reading and are covered only as far as the unit tests above go; no
   test cancels a build in progress against a real database.
5. **Shutdown trigger, order and bound** (`main.rs`, not changed on this
   branch; the shutdown work owns it). Go starts its shutdown on
   `os.Interrupt` and `SIGTERM` (`main.go:471`), stops the maintenance
   sweep and the archive worker, and later drains HTTP for five seconds at
   most (`main.go:497-505,524-530`). Rust at `e1006b40` waits for Ctrl-C
   only, drains HTTP first and without a limit, and then stops the worker.
6. **zip64 through the server was not exercised.** Reaching it needs
   `DATA_EXPORT_MAX_ARCHIVE_BYTES` above 4 GiB and that much attachment
   data; 65535 entries cannot be reached (10,000 attachments at most). The
   writer itself is the one the unit test compares with Go.
7. **A step cut off mid-commit.** Go's driver and sqlx both leave it unknown
   whether a commit that was interrupted reached the database. Both treat
   the publish as ambiguous and the claim as lost to lease recovery; which
   of the two outcomes happens in a given run can differ.
8. **How the cancel reaches the server.** pgx sends a CancelRequest packet
   with the backend's secret key on a new connection. sqlx 0.9 keeps that
   key private (`sqlx-postgres-0.9.0/src/connection/mod.rs:51,56`), so
   `pgcancel` runs `SELECT pg_cancel_backend(pid)` on another connection of
   the pool instead; the server signals the same backend either way. It
   costs one `SELECT pg_backend_pid()` when a session takes its connection,
   and it needs a free pool connection at that moment: with the whole pool
   busy for ten seconds (`acquire_timeout`) the cancel is not sent and the
   statement runs on, as it did before. A step abandoned between two
   statements has its connection closed here, where Go rolls back and keeps
   the connection.
9. **Other timeouts.** Only the bounds named above run on a `Session`.
   Other places where Rust drops a query future at a deadline (the audit
   snapshot's two seconds, request deadlines elsewhere) still leave the
   statement to finish on the server; Go cancels there too.
10. **Other `%q` ports.** Places that format a Go `%q` with Rust's `{:?}`
    or decode lossily before quoting are outside this area and unchanged:
    `hub/conn.rs:130` (the Origin header, `ws/handler.go:120`),
    `music/metadata.rs:884-898` (`music_url_guard.go:151,158`),
    `ratelimit.rs:244,249` (`pkg/ratelimit/ratelimit.go:51,62`),
    `uploads/mod.rs:168` (`pkg/safepath.go:46`), `startup.rs:902`.
11. **The music bot's `started_at`** prints UTC where Go prints local time
    (`music/service.rs:256-262`, `music_bot_clock.go:38,57,78-83`); the
    music work owns it.

## Lines that are now false

`PARITY.md`, "Open differences":

- "- A message edit's `edited_at` in the response is in UTC; Go prints local
  time. (this file)"
- "- `%q` in "user … not found" keeps unassigned code points; Go escapes
  them. (this file)"
- "- An audit snapshot reads fewer user columns than Go. (this file)"
- "- The cleanup status times and an expression's `created_at` print in UTC;
  Go uses local time. (`uploads.md`)"
- "- A cleanup pass that hits its 30 s bound reports an empty `last_result`.
  (`uploads.md`)"
- "- Export archives have no zip64 (4 GiB limit), and the archive worker is
  not stopped on shutdown. (`w2-misc.md`)"
- "- Voice history cutoff and quota month use UTC outside Windows; Go uses
  local time. (`voice.md`)" (replace with items 1 and 2 above if a line is
  wanted)

`PARITY.md`, "Differences not visible in the contract":

- the bullet "**Audit snapshots** read the user with the auth repository's
  column list, …"
- the bullet "**A message edit's `edited_at` in the response** is Go's
  in-memory `time.Now()`, …"
- the bullet "**`%q` in "user … not found"** escapes what `unicode.IsPrint`
  rejects; …"

`parity-notes/uploads.md`:

- "4. **Times.** The `last_checked_at` and `last_success_at` fields of the
  cleanup status, and the expression `created_at`, print in UTC. Go uses the
  process's local zone." (the cleanup times are ported; the expression part
  was never true)
- "5. **Cleanup timeout.** A pass that hits its 30 s bound reports an empty
  `last_result` in Rust. Go reports the partial counts. Both count it as a
  failure."

`parity-notes/w2-misc.md`:

- "  - There is no zip64, so archives over 4 GiB are not supported."
- "  - The worker is a process-wide `OnceLock`, and `StopArchiveWorker` is
  not mirrored on shutdown." (it is still a process-wide `OnceLock`; the
  stop is mirrored)

`parity-notes/voice.md`:

- "- **Local time**: the history cutoff and the quota month use Go's
  `time.Local`. On Windows Rust asks the system for the current bias;
  elsewhere it takes UTC (the server containers run in UTC)."

`contract/parity/messages.mjs` (comment above `sumEdit`): "An edit answers
with the process clock in its local zone (Go) or UTC (Rust), to the
nanosecond: only its presence is compared." Both now answer in the local
zone; the script was left as it is.

## Shared files touched

- `src/main.rs`: `mod localtime;`, `mod strconv_print;`, and eight lines in
  the shutdown sequence that stop the archive worker.
- `src/messages/service.rs`: one expression in the edit answer.
- `src/admin/applog.rs`: the two retention cutoffs.
- `src/auth/user.rs`: three columns in `user_columns!` and their scan.
- `src/social/mod.rs`, `src/voice/state.rs`: `go_quote`, `go_quote_bytes`.
- `src/audit.rs`: the snapshot deadline.
- `src/auth/handlers.rs`: `query_get_bytes`, which `query_get` now calls.
- `src/admin/livekit.rs`: the `period` value of the two history routes.
- `src/media/limits.rs`: `%q` of an environment value that is not Unicode.
