# Phase 2 gate (wave 4): parity notes

Branch `server/w4-gate`, based on 650650bd. This wave covers three gate checks run locally:
- the backend-owner lock handover;
- a Go vs Rust load comparison;
- the Playwright suite run against either server.

## Ported or fixed

### Backend ownership (`owner.rs`, `main.rs`, `duration.rs`)
These now follow `singleton.go` and `main.go`:
- `HICHAT_BACKEND_OWNER_WAIT=0` exits 1 with `err="context deadline exceeded"`, like Go, whose `db.Conn` gets an already expired context. Before this, Rust served.
- The acquire is bounded by the deadline (`timeout_at`). The holder lookup is bounded by min(2 s, deadline).
- Boot records match Go's slog records: level, `component=boot`, message and attribute names. Rust prints them as `LEVEL boot message key=value`, with values quoted like slog text.
  - `WARN boot backend ownership busy; waiting for previous instance to release it`. Attributes: `max_wait` (Go `Duration.String`), `holder_pid`, `holder_app`, `holder_client`, `holder_state`, `holder_since`, `holder_last_change`.
  - `WARN boot terminated orphaned backend owner session`. Attributes: `holder_pid`, `holder_client`, `holder_last_change`. Before this, Rust had no record for the reclaim.
  - `ERROR boot another backend owns this database err=...`. The error now carries `since`/`last change` the way Go's does. It was `FATAL`.
  - `ERROR boot backend ownership lost; stopping service`. It was `FATAL`.
  - The extra `INFO backend ownership acquired` record was removed, because Go has none.

### Broadcast audiences (`servers/overrides.rs`, `hub.rs`, `hub/inbound.rs`)
- `resolve_channel_bulk` is a port of `ResolveChannelPermissionsBulk`. It runs three queries: the policy channel (a thread uses its parent), the roles of all candidate users, and the channel overrides. The rules are the same as the single-user resolver: admin bypasses overrides, then the effective channel permissions.
- Channel delivery (`channel_readers`, `channel_to_viewers`) and typing now use it, where they used to resolve per user.
- The per-user path made fan-out far too slow. With 100 receivers and 20 senders, the base build delivered 28 900 of 198 700 events, with p50 at 28 s.

## Evidence

- `contract/parity/lock-handover.mjs` (new; the final run of the orphan scenario has no differences): `node contract/parity/lock-handover.mjs <go-exe> <rust-exe> <base-port> [waitSeconds] [only]`.
  - Chains, each on a fresh database: go>rust>go, rust>go>rust, go>go>go and rust>rust>rust.
  - Per-binary scenarios: refuse, zero, lost and orphan.
  - The script compares behaviour shapes and prints every field that differs.
  - Holder checks are scoped to the run's database.
- Results with a 65 s wait, fixed build:
  - **Chains:** every takeover took 5.4–5.8 s and fell in the 0–9 s window. Each wait produced 13 busy records. The waiting server holds 10–12 `hichat` sessions, the owner is never killed, and the attributes are identical.
  - **refuse:** both exit 1 at 7.1–7.7 s with the same error shape.
  - **zero:** both exit 1 with "context deadline exceeded".
  - **lost:** both exit 1. Go takes 0.5–0.6 s and Rust 0.9–1.3 s; the window is 2.5 s.
  - **orphan:** this depends on the shared cluster (see "Known differences").
    - Clean samples, where no other database's owner was named: Go reclaimed at 61.8–62.2 s and Rust at 61.9 s.
    - In runs where other owners were named first, both still reclaimed right after a busy record naming the orphan: Go at 61.8 s, Rust at 66.9 s. In other runs the reclaim came late (Go 72–97 s, Rust 72–102 s), always right after a busy record naming the orphan, or never came because no busy record named the orphan (Rust once, inconclusive).
- Parity scripts against Go, all identical: `config-strict`, `ownership`, `startup`, `lifecycle`, `bots`, `e2ee` (ownership and boot), and `ws`, `hub-rest`, `messages`, `messages-core2`, `overrides`, `channels`, `server-events`, `applog-copy` (bulk audiences).
- Unit tests:
  - `owner::tests::busy_error_reads_like_go`
  - `zero_wait_fails_before_connecting`
  - `log_lines_quote_like_slog_text`
  - `duration::tests::formats_like_go_duration_string`
  - `overrides::tests::bulk_effective_matches_the_single_user_rule`
- Load: `loadtest/node-compare.mjs`. Results are in `implementation/verification/phase2-load-2026-12-21.{json,md}`.
- E2E: `HICHAT_E2E_SERVER=rust` in `e2e/scripts/start-server.mjs`, with the production client on chromium.
  - **Main suite (18 tests):** two full runs each.
    - Go: 17/1 and 17/1.
    - Rust: 16/2, then 17/1.
    - The steady failure on both is `data-export-archive`, which waits for a response to a URL pinned to `localhost:3030`; these runs use client port 9561.
    - Rust's extra failure in its first run was `concurrent-message-mutations` "offline session heals". With `--repeat-each=4`, that test failed 1 of 4 times on Go and 1 of 4 on Rust, with the same assertion (the revised text missing after reconnect). It is flaky on both.
  - **`crypto-recovery` (2 tests):** pass on both.
  - **`preferences-isolation`:** passes on both.
  - **Not run:**
    - `recovery-mail`: its fake mail server is fixed on port 19387, outside the allowed range, and it pins the 3030 origin.
    - The `webkit-smoke` project: Playwright 1.65 needs WebKit 2388, and only 2370 is installed. The same spec passed under chromium.

## Known differences (not fixed)

- **HTTP throughput.** On this branch Rust served about half Go's rate: about 580 against 1150 req/s, p50 56 ms against 25 ms, with 32 workers. Go's auth-user and permission caches were then ported (`perf.md`). After that Rust serves 835–956 req/s at p50 about 36 ms; steady Go serves 1185–1229 req/s at p50 24 ms. The gap is smaller and still open. The load document ("After w5-perf") points at time waiting for a pool slot.
- **Fan-out latency.** On this branch Rust was about 1.5× Go at p50 (38 ms against 26 ms) and about 2× at p95. After w5-perf the undisturbed runs match Go (p50 25–33 ms, p95 40–80 ms). Three runs on a shared PostgreSQL (one Go, two Rust) had multi-second plateaus that did not reproduce; the cause is not settled. Everything is delivered.
- Rust uses less memory and CPU: peak RSS about 46 MB against 67 MB, and about 102 s against 138 s of CPU (this branch's runs).
- **Lost ownership.** Rust exits after 0.9–1.3 s; Go exits after 0.5–0.6 s. Both are within the budget.
- **Mid-query deadline.** When the deadline expires during the query, Go says `backend ownership check failed: context deadline exceeded`. Rust always says `context deadline exceeded`.
- **Shared with Go; Go bug, left for parity.** `lookupBackendOwnerHolder` and `reclaimStaleBackendOwner` do not filter `pg_locks.database`, and both servers use `LIMIT 1` with no `ORDER BY`.
  - Advisory locks are per database, so on a cluster with several HiChat databases a waiting server can name another database's live owner and keep waiting on it.
  - The orphan reclaim then comes later than 60–67 s, or not at all within the run.
  - It can also terminate another database's orphaned owner.
  - Both servers did this on the shared test cluster. The orphan scenario now judges by log order and calls a run "inconclusive" when no busy record named the orphan.
  - Fix it in both servers by adding `AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())`.
- **Not tested:** a graceful-shutdown handover (SIGTERM). These runs are on Windows, where only hard kills are possible.

## Shared files touched

`hub.rs`, `hub/inbound.rs`, `servers/overrides.rs`, `main.rs`, `duration.rs`, `owner.rs`.
