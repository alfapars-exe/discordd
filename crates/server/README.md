# hichat-server (Rust port, Phase 2)

Scaffold only. It connects to PostgreSQL with the Go server's rules, takes the
single-backend ownership lock exactly as Go does, and serves `GET /api/health`.
It runs no migrations and has no other routes. `server/` (Go) stays the server.

```sh
cargo build --offline        # every dependency is already in the local cargo cache
cargo test --offline
cargo clippy --offline --all-targets -- -D warnings
DATABASE_URL=... PORT=9091 target/debug/hichat-server
```

Versions (checked against current docs, 2026-12-17): axum 0.8.9, tokio 1.54,
sqlx 0.9.0 (postgres, rustls-ring). `livekit-api` 0.10.0 is cached for later.

## Kept identical to Go

| Rule | Go source | Here |
|---|---|---|
| `sslmode=verify-full` + `sslrootcert`/`sslcert`/`sslkey`, DSN never echoed | `database/postgres.go` | `src/db.rs` |
| `application_name=hichat`, `timezone=UTC` | `database/postgres.go` | `src/db.rs` |
| `pg_try_advisory_lock(7341982,30)` on a connection outside the pool | `database/singleton.go` | `src/owner.rs` |
| `idle_session_timeout` 30 s on the owner session | same | same |
| busy: retry 5 s; terminate an idle `hichat` holder unchanged for 60 s | same | same |
| probe ownership every 1 s (5 s timeout); exit 1 when lost | `database/singleton.go`, `main.go` | `src/owner.rs`, `src/main.rs` |
| wait limit `HICHAT_BACKEND_OWNER_WAIT`, default 3 min, max 30 min | `backend_owner_wait.go` | `src/main.rs` (seconds) |

## Verified (2026-12-17, disposable local PostgreSQL 18)

1. Go running on a database: Rust waits, logs the holder (`hichat`, idle), does not
   serve and does not terminate Go (Go's 1 s probe keeps it fresh).
2. Go stopped: Rust takes the lock within ~4 s and serves health.
3. Rust's lock session terminated: Rust exits 1 with "backend ownership lost".

Not yet verified: Rust -> Go handoff, a frozen-owner reclaim after 60 s, and any of
this in the separate test environment the plan requires before cutover.
`HICHAT_BACKEND_OWNER_WAIT` takes whole seconds here; Go takes a duration ("3m").
