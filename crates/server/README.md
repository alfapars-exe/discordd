# hichat-server (Rust port, Phase 2)

The Go server's port to Rust. It runs the same migrations on the same database,
takes the single-backend ownership lock exactly as Go does and has a handler for
every route of Go's route table. `server/` (Go) stays the server that is
deployed; what still differs is listed in `PARITY.md` (as of 2026-12-22), with the
details and what came later in `parity-notes/`.

```sh
cargo build --offline        # every dependency is already in the local cargo cache
cargo test --offline
cargo clippy --offline --all-targets -- -D warnings
DATABASE_URL=... PORT=9091 target/debug/hichat-server
```

Versions: axum 0.8.9, tokio 1.54, sqlx 0.9.0 (postgres, rustls-ring; sqlx-core
patched in `vendor/`).

### Music audio (webrtc-rs, 2026-12-22)

The music bot publishes ffmpeg's Ogg/Opus pages as Go's bot does, through a
LiveKit client written in pure Rust on webrtc-rs (`src/music/lk/`). Nothing
of libwebrtc is built or linked, and no C or C++ is compiled for it.

- **Pins:** `webrtc = "=0.21.5"` and `rtc = "=0.21.5"` (webrtc-rs is pre-1.0;
  its API moves between minor versions), `tokio-rustls` with `ring` only. The
  crate list and its licences are in `parity-notes/w13-lk-deps.md`.
- **Licence gate:** `node tools/licence-gate.mjs --self-test` and
  `node tools/licence-gate.mjs` (add `--offline` without network). It walks
  the crates linked into the binary for linux-gnu and windows-msvc, accepts
  only permissive licences and refuses aws-lc, openssl, native-tls,
  libwebrtc, webrtc-sys, livekit and opus crates. It also fails when
  `THIRD-PARTY-NOTICES` is not what it would write now. CI runs it before the
  build (`.github/workflows/rust-server.yml`).
- **`THIRD-PARTY-NOTICES`** has the licence text of every crate linked into the
  shipped binary, of the Rust standard library and of the Go code ported by
  hand. After a change of the dependencies or the toolchain write it again with
  `node tools/licence-gate.mjs --offline --notices` and commit it;
  `node tools/licence-gate.mjs --offline --check` only compares.
  Texts no crate brings are in `third-party/`. `Dockerfile.rust` puts the file
  into the image (`/usr/share/doc/hichat-server/`).
- **TURN over TLS** is checked against the system's roots, as in Go
  (`SSL_CERT_FILE` and `SSL_CERT_DIR` work). An image without
  `ca-certificates` has no `turns:`; the server says so once a connection.
- **State:** the bot joins, publishes its encrypted track, plays and leaves
  as Go's does, and a lost connection is resumed or joined again on the
  SDK's schedule. What is in place, what was compared and what differs is in
  `parity-notes/music.md`.
- **The test tools are a crate of their own**, `tools/music-audio/`
  (stand-ins for yt-dlp and ffmpeg, and a LiveKit listener on the server's own
  `src/music/lk/` modules, compiled in by path). It needs cmake for libopus
  (opus2), which encodes and decodes the test signal and is never part of the
  server. Build with `cargo build --release` there, test with `cargo test
  --release` and lint with `cargo clippy --release --lib --bins --test
  listener --test pagelog --test stretch` (`--all-targets` would compile the
  server's unit tests into it).
- `contract/parity/music-audio.mjs` runs the bot against a LiveKit server of
  your own, `contract/parity/music-join.mjs` its join when the media
  cannot connect, and `contract/parity/music-failures.mjs` everything else
  that fails. `music-shutdown.mjs` stops the server under a playing bot, and
  `tools/ice-lab.sh` runs `music-ice.mjs` on Docker networks where the media
  has to take a TURN relay, or a lossy path. `parity-notes/music.md` says what
  they cover.

## Kept identical to Go

| Rule | Go source | Here |
|---|---|---|
| `sslmode=verify-full` + `sslrootcert`/`sslcert`/`sslkey`, DSN never echoed | `database/postgres.go` | `src/db.rs` |
| `application_name=hichat`, `timezone=UTC` | `database/postgres.go` | `src/db.rs` |
| `pg_try_advisory_lock(7341982,30)` on a connection outside the pool | `database/singleton.go` | `src/owner.rs` |
| `idle_session_timeout` 30 s on the owner session | same | same |
| busy: retry 5 s; terminate an idle `hichat` holder unchanged for 60 s | same | same |
| probe ownership every 1 s (5 s timeout); exit 1 when lost | `database/singleton.go`, `main.go` | `src/owner.rs`, `src/main.rs` |
| wait limit `HICHAT_BACKEND_OWNER_WAIT`: Go duration ("3m", "1m30s"), default 3m, max 30m, warn on invalid | `backend_owner_wait.go` | `src/main.rs`, `src/duration.rs` |
| give up at the deadline without a further attempt | `database/singleton.go` | `src/owner.rs` |

## The ownership lock, verified (2026-12-17, disposable local PostgreSQL 18)

1. Go running on a database: Rust waits, logs the holder (`hichat`, idle), does not
   serve. Over an overlap past 80 s (beyond the 60 s reclaim threshold) Go stayed
   healthy and the lock holder pid never changed: Go's 1 s probe keeps its session
   fresh, so Rust never terminates a live Go owner.
2. With `HICHAT_BACKEND_OWNER_WAIT=100s` Rust gave up after 20 attempts with
   "another backend owns this database: ... held by pid N (application "hichat" ...)".
3. Go stopped: Rust takes the lock within ~4 s and serves health.
4. Rust's lock session terminated: Rust exits 1 with "backend ownership lost".
5. Since then `contract/parity/lock-handover.mjs` runs the hand-over in both directions
   (Go > Rust > Go and Rust > Go > Rust) and the reclaim of an orphaned idle owner session;
   no difference on 2026-12-22 (`parity-notes/w13-startup.md`).

Not yet verified: a server process that is really frozen while it owns the database,
and any of this in the separate test environment the plan requires before cutover.
