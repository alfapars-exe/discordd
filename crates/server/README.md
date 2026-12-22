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

### libwebrtc (the music bot's audio, 2026-12-22)

The music bot publishes its audio with the `livekit` crate (0.10.0), which
links a prebuilt libwebrtc (tag `webrtc-a545de4`). What the archive contains
and under which licences is in `LICENSE-MUSIC-AUDIO`.

- **Fetch it first, and always build with `LK_CUSTOM_WEBRTC`:**

  ```sh
  export LK_CUSTOM_WEBRTC="$(node tools/fetch-libwebrtc.mjs)"
  cargo build --release
  ```

  `tools/fetch-libwebrtc.mjs` downloads the archive of this machine
  (`webrtc-win-x64-release.zip` or `webrtc-linux-x64-release.zip`, from the
  releases of github.com/livekit/rust-sdks), checks it against the SHA-256
  in `libwebrtc.sha256`, unpacks it into `.libwebrtc/` and prints the
  directory. `--dest` chooses another place, `--zip` takes an archive that
  is already on disk; a second run finds the unpacked directory and
  downloads nothing.
- **Without `LK_CUSTOM_WEBRTC` the build reaches the network.** The build
  script of `webrtc-sys-build` downloads the archive by itself, without any
  integrity check, whenever `LK_CUSTOM_WEBRTC` is unset *or names a
  directory that does not exist*; `cargo --offline` does not stop it.
  `contract/with-rust-server.mjs` therefore refuses to build without it.
- When `Cargo.lock` moves to another `webrtc-sys-build`, the tag changes:
  renew the tag and the hashes in `libwebrtc.sha256` (the script stops until
  they match the lock file).
- **Windows:** the archive uses the static MSVC runtime, so
  `.cargo/config.toml` sets `+crt-static` (without it the link fails with
  LNK2038). Only release builds were made (`cargo build --release`); a debug
  build was not tried.
- **Linux (untested):** clang++ 21 or later (`CXX`), pkg-config and the glib
  headers (`libglib2.0-dev`); see `.github/workflows/rust-server.yml`.
- **The test tools are a crate of their own**, `tools/music-audio/` (stand-ins
  for yt-dlp and ffmpeg, and a LiveKit listener), with its own `Cargo.lock`.
  Building, testing and linting the server needs neither cmake nor libopus;
  the tools do (`cmake`, for libopus):

  ```sh
  cd tools/music-audio && cargo build --release   # same LK_CUSTOM_WEBRTC
  ```

  In a deep checkout on Windows cmake runs into the 260-character path
  limit (the compiler check fails with C1083). Use a short target directory
  (`CARGO_TARGET_DIR=C:/t/music-tools`, then `MUSIC_AUDIO_TOOLS` for the
  scripts) and, with the Visual Studio generator, `CMAKE_GENERATOR=Ninja`
  with ninja on PATH.
- `contract/parity/music-audio.mjs` runs the bot against a LiveKit server of
  your own and `contract/parity/music-join.mjs` its join when the media
  cannot connect; `parity-notes/music.md` says what they cover and how the
  LiveKit container is started.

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

## Verified (2026-12-17, disposable local PostgreSQL 18)

1. Go running on a database: Rust waits, logs the holder (`hichat`, idle), does not
   serve. Over an overlap past 80 s (beyond the 60 s reclaim threshold) Go stayed
   healthy and the lock holder pid never changed: Go's 1 s probe keeps its session
   fresh, so Rust never terminates a live Go owner.
2. With `HICHAT_BACKEND_OWNER_WAIT=100s` Rust gave up after 20 attempts with
   "another backend owns this database: ... held by pid N (application "hichat" ...)".
3. Go stopped: Rust takes the lock within ~4 s and serves health.
4. Rust's lock session terminated: Rust exits 1 with "backend ownership lost".

Not yet verified: Rust -> Go handoff, reclaim of a really frozen owner, and any of
this in the separate test environment the plan requires before cutover.

## Not at parity yet

`/api/health` here is a placeholder. It does not pass the recorded contract
exchange: it lacks the security headers (`x-content-type-options`,
`x-frame-options`, `referrer-policy`, `vary: Origin`) and the body fields
`livekit_configured`, `readiness_polled`, `last_checked_seconds_ago`,
`account_asset_cleanup`. No contract exchange passes against this crate today.
