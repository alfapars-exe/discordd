# w9-export-time: export archives, local time, %q, the user lookup

Branch `server/w9-export-time`, from `7da25cb7`. Go 1.27.5 (the version of
both Dockerfiles) is the reference for the standard-library behaviour ported
here.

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
  skipped; nothing found is UTC.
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
step; the step in flight rolls back and is not counted, as in Go.

### `%q` (`src/strconv_print.rs`, generated; `src/social/mod.rs`)

`go_quote` now takes printability from a table generated out of
`strconv.IsPrint` by `tools/gen-strconv-print.go` (741 ranges, Unicode 17).
`voice::state::go_quote`, a reduced copy that also quoted a query value
(`invalid period %q`), calls the same function. Every caller is affected:
the "user … not found" text, the invalid-period text, and the audit metadata
of channels, roles, member roles, moderation, nicknames and message deletes.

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
(a cancelled step is dropped and its transaction rolls back); the rename is
done on the worker's thread so the "renamed" flag cannot trail the file.
`main.rs` calls it after the music stop and before `hub::shutdown()`, and
logs Go's warning through `logx`.

## How it was verified

`cargo build --release --offline`, `cargo test --release --offline` (277
tests pass), `cargo clippy --release --offline --all-targets -- -D warnings`
and `cargo fmt --check` are clean.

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
- `initLocal`'s choice of file is tested with a made-up file system.
- `quote-vectors.go` → `quote_go_vectors.txt`: `strconv.Quote` at every edge
  of `strconv.IsPrint` (one input holding the code point before, at and
  after each change) and 19 hand-picked strings.
- `zip64-vectors.go` → `zip64_go_vectors.txt` (8.5 KB): eight archives made
  by `archive/zip` at the boundaries: an entry of 4 GiB + 1, of exactly
  4 GiB - 1, of one byte less; a second entry starting exactly at 4 GiB - 1
  and one byte earlier; 65534 and 65535 entries. The stream is recorded with
  its runs of zeros counted, and compared whole where it is short, by its
  SHA-256, its length and its last 98 bytes everywhere.
- The worker: `Work` (own flag, parent flag, deadline, a waiting step
  returning at once), `stop` with no worker, and `stop` on a worker whose
  claim query hangs on a socket that never answers (the loop ends at once,
  the state is cleared, a short wait times out because the last look for
  pending work is not cancellable in Go either, a second stop returns, and
  `kick` starts nothing).

Parity scripts, Go binary against the Rust binary, output identical. This
machine runs at +03:00, so local time and UTC are told apart:

| Script | What it shows |
|---|---|
| `localtime.mjs` (new) | an edit's `edited_at` is `+03:00` and the same instant as the stored row; create, list and an emoji's `created_at` are `Z`; the cleanup times are `+03:00`; the 24 h history reaches 21 hours back and the 7 d history 3 hours less than seven days |
| `uploads-cleanup-bound.mjs` (new) | with the second of three rows locked by another session for 50 s, the status after the bound is `Removed: 1`, one failure, no success time, the warning logged |
| `quote-snapshot.mjs` (new) | `%q` over twelve kinds of input in "user … not found", in `invalid period`, and in stored channel and role audit metadata; the gate, login and audit snapshots for user rows Go cannot scan |
| `export`, `uploads-cleanup`, `uploads-expressions`, `messages`, `voice`, `friends`, `moderation`, `roles`, `member-roles`, `channels`, `mutes`, `users`, `account`, `lifecycle`, `admin`, `startup`, `applog-http`, `mfa-login` | unchanged, identical |

## Already matching: an expression's `created_at`

The task and `uploads.md` item 4 say Go prints an emoji's or sticker's
`created_at` in local time. It does not. `sqlite_emoji.go:25-50,83-88` scans
the column into a string and passes it through `dbTextToRFC3339`
(`sqlite_notification.go:176-182`), and the value comes from the database in
UTC (`postgres_dialect.go:24`). `localtime.mjs` shows `Z` from the Go binary
on this +03:00 machine, the same as Rust
(`src/uploads/expressions.rs`, `rfc3339_nano`). Nothing was changed.

## What still differs, and why

1. **The Unix wrapper was not compiled here.** Only the
   `x86_64-pc-windows-msvc` target is installed, so the 15 lines under
   `#[cfg(unix)]` in `localtime.rs` (read `TZ`, read a file capped at
   10 MiB) have never been through a compiler. The rules they feed are
   compiled and tested on Windows through `init_unix`. The first Linux build
   will show whether they compile.
2. **Go's last zone sources are not read.** After the four system
   directories Go tries the embedded `time/tzdata` (not linked into this
   server) and `$GOROOT/lib/time/zoneinfo.zip`. The second matters only on a
   machine with `GOROOT` set, a named `TZ`, and no system zone database; Go
   finds the zone there and Rust falls back to UTC. Production: the images
   install `tzdata` and set no `TZ` (`Dockerfile`, `server/Dockerfile`,
   `docker-compose.yml`, `deploy/`), so `/etc/localtime` is UTC and every
   local form above equals the UTC one.
3. **Not parity-scripted.** The quota month and the reset-day count differ
   from UTC only near a month boundary or across a daylight saving change,
   and the app log cutoff only across such a change; this machine's zone has
   none. They rest on the Go vectors for `time.Date` and `AddDate` and on
   unit tests. `int(Hours()/24)` was ported by reading, not from a vector.
4. **The shutdown path was not run end to end.** The harness stops servers
   with `taskkill /F`, and both servers shut down only on a console control
   event, which cannot be sent to one process here without reaching others
   on the same console. The failure codes a cancelled job gets were ported
   by reading and are covered only as far as the unit tests above go; no
   test cancels a build in progress against a real database.
5. **Shutdown order.** Go stops the archive worker before it drains HTTP;
   Rust's `main` drains HTTP first (existing structure, not changed here),
   so the worker is stopped a little later in the sequence. Relative to the
   music stop and the hub shutdown the position is Go's.
6. **zip64 through the server was not exercised.** Reaching it needs
   `DATA_EXPORT_MAX_ARCHIVE_BYTES` above 4 GiB and that much attachment
   data; 65535 entries cannot be reached (10,000 attachments at most). The
   writer itself is the one the unit test compares with Go.
7. **A step cut off mid-commit.** Go's driver and sqlx both leave it unknown
   whether a commit that was interrupted reached the database. Both treat
   the publish as ambiguous and the claim as lost to lease recovery; which
   of the two outcomes happens in a given run can differ.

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
- `src/social/mod.rs`, `src/voice/state.rs`: `go_quote`.
- `src/audit.rs`: the snapshot deadline.
