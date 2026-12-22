# W12: first Linux build, and a container image for the Rust server

Branch `server/w12-linux`, from a5995b65. Before this, the crate had been
built and tested on Windows only, so no `#[cfg(unix)]` line had ever been
compiled.

## What was built and run on Linux

The build ran in a throwaway container (`hichat-rustbuild-dev`) from the local
`rust` image `9181b56c2a21` (Rust 1.99.1, Debian 12 bookworm, glibc 2.36), with:
- the worktree mounted at `/src`;
- the host's cargo registry copied into a Docker volume
  (`hichat-rustbuild-target`), which also held `CARGO_TARGET_DIR`.

Every crate was already in the local registry. `--offline` worked and
`Cargo.lock` did not change. The image had no clippy, so `rustup component add
clippy` downloaded it once.

| Command (from crates/server, all `--locked --offline`) | Before the fixes | After |
|---|---|---|
| `cargo build --release` | clean, no warnings | clean |
| `cargo test --release` | 456 passed, 1 ignored | 461 passed, 1 ignored |
| `cargo test` (debug, as CI runs it; overflow panics) | 456 passed | 461 passed |
| `cargo clippy --release --all-targets -- -D warnings` | clean | clean |
| `cargo clippy --all-targets -- -D warnings` (debug, as CI) | not run | clean |

On Windows after the fixes, `cargo build/test/clippy --release --offline` all
pass: 458 tests, 1 ignored. The three tests that exist only on Unix do not
run there.

The Linux binary links only libc, libm and libgcc_s. It is 22.4 MB, or
19.3 MB stripped, without an embedded client.

CI already builds and tests on Linux: `.github/workflows/rust-server.yml` runs
`cargo clippy --locked --all-targets` and `cargo test --locked` on
`ubuntu-latest`. No job was added.

## The server on Linux, against PostgreSQL

- **PostgreSQL:** container `hichat-rustbuild-pg`, from the local image
  `hichat-e2e-pg-8edbcce1d54f61e1:fixture` (postgres 18.6-bookworm), with
  verified mutual TLS.
  - The image carries expired certificates (valid 2026-12-17 to 12-19).
  - Its entrypoint was wrapped so that it copies in the current shared test CA
    and server certificate (`hichat-e2e-pg.idz5BS`, SAN IP:127.0.0.1) before it
    starts.
  - Data lived on tmpfs.
- **Server:** container `debian:bookworm-slim` running
  `/work/target/release/hichat-server`, sharing the PostgreSQL container's
  network namespace. That way `127.0.0.1` matches the certificate, and the
  port was published on 127.0.0.1:9620.
  - Its environment was the parity harness's: `SERVER_HOST`/`SERVER_PORT`,
    `DATABASE_URL` with `sslmode=verify-full` and the client certificate,
    `JWT_SECRET`, `ENCRYPTION_KEY`, empty LiveKit variables,
    `APP_URL=http://localhost:3030/` and `ENVIRONMENT=development`.

Observed:
- Boot: 56 migrations applied, then "listening on http://0.0.0.0:9620".
  yt-dlp and ffmpeg were reported missing, because the slim image has neither.
- `GET /api/health` returned 200, `"status":"ok"`, `database:true`, and
  `readiness_polled:true` after the first poll.
- `POST /api/auth/register` returned `success:true` with the user and tokens;
  `POST /api/auth/login` returned 200 with tokens. `GET /api/users/me` with the token returned 200,
  the same user.
- SIGTERM, three runs, each started fresh against the same database:

| How | Exit code | Signal to exit |
|---|---|---|
| `docker stop -t 60` (run 1) | 0 | not timed (no wall clock); the first shutdown log line came 6 ms before the container's FinishedAt |
| `docker stop -t 60` (run 2) | 0 | 0.68 s wall time for the `docker stop` call |
| `docker kill -s TERM`, then `docker wait` | 0 | 0.87 s wall time, kill to wait returning |

  Each run logged the same three shutdown lines:
  ```
  INFO service.metrics stopped
  INFO service.auditlog audit log service stopped
  INFO service.backup shutdown backup skipped: disabled (HF_TOKEN not set)
  ```

  Recorded for the agent porting the shutdown order, unchanged here. Go's
  `main.go` (lines 480-579):
  - logs `shutting down` after stopping link previews and the online-friend
    notifier;
  - stops the music bots, maintenance, the archive worker, readiness, the hub
    and HTTP (5 s budget), the delivery workers and the backup, in that order;
  - ends with `server stopped gracefully`.

  Rust printed neither `shutting down` nor `server stopped gracefully`. Its
  listen line also differs from Go's `server listening addr=...`
  (`src/main.rs`, not changed here).

## Unix-only code read against Go

Every `#[cfg(unix)]`, `#[cfg(not(windows))]`, `cfg!(unix)` and
`target_os = "linux"` branch (`git grep`), read against Go 1.27.5's sources.

- **`src/localtime.rs` (`init_unix`, `init_local`): matches
  `zoneinfo_unix.go` `initLocal`.**
  - TZ unset reads `/etc/localtime`.
  - `""`, `":"` and `"UTC"` give UTC.
  - A leading `:` is stripped, and an absolute path is read as is.
  - Any other name is tried in the four `platformZoneSources` with
    `source + "/" + name`.
  - A file that fails to parse moves on to the next source.
  - The 10 MiB `readFile` limit is kept.
  - Go's embedded tzdata is not linked: the Go server imports no
    `time/tzdata`. `$GOROOT/lib/time/zoneinfo.zip` is unreachable in a
    `-trimpath` build without GOROOT set, so Rust is right not to read either.
  - The unit tests for `init_unix` and the Go vectors ran on Linux.
- **`src/shutdown.rs`: SIGINT and SIGTERM, as in Go's
  `signal.Notify(done, os.Interrupt, syscall.SIGTERM)`.** Confirmed live above.
- **`src/ops/backup.rs` `exit_text`: fixed.**
  - Go's `ProcessState.String()` names every signal from syscall's Linux table
    (1-31), else `signal N`, plus ` (core dumped)`. Only 8 were named.
  - The whole table is now ported.
  - Test: `exit_text_names_signals_as_go_does` (Unix).
- **`src/ops/backup.rs` `os_text`, `mkdir_all` (0o750), `not_a_directory`:
  match.** Test: `a_missing_program_reads_like_go`.
- **`src/music/metadata.rs`: fixed.**
  - `run_bounded` turned every signal death into `signal: killed`. It now uses
    `exit_text`, so a SIGSEGV or SIGTERM in yt-dlp reads as in Go, and on
    Windows a large code is hexadecimal as in Go.
  - A failed spawn read `exec: <Rust error>`. It now reads `fork/exec <path>:
    <errno>`, which is the `*PathError` os.StartProcess returns and cmd.Run
    passes through.
- **`src/music/metadata.rs` `look_path`: fixed.** Go's `findExecutable`:
  - stats the path and refuses only a directory. Rust refused anything that
    was not a regular file. Windows' `chkStat` also refuses only directories.
  - asks `unix.Eaccess(file, X_OK)`, falling back to the mode bits on ENOSYS or
    EPERM. Rust looked only at the bits.
  - Now Linux calls glibc `faccessat(AT_FDCWD, path, X_OK, AT_EACCESS)`, with
    the same fallback. This is a declared `extern "C"`; no crate was added.
  - Test: `look_path_and_run_errors_follow_go` (Unix). It covers a 0644 file,
    a directory, a 0755 script that dies by SIGUSR1 (`signal: user defined
    signal 1`) and a missing program.
- **`src/uploads/multipart.rs` `create_temp`: matches `os.CreateTemp`.** Mode
  0o600 and a decimal random u32 name.
- **`src/gohttp/transport.rs` `os_text`: matches.** It lower-cases strerror's
  first letter.
  - Checked once for every errno: glibc 2.36's `strerror` for 1-133, with its
    first letter lowered, against Go's `errors` table in
    `zerrors_linux_amd64.go`.
  - They differ only where neither side will plausibly show it:
    - errnos 41 and 58 are unused;
    - 133 (EHWPOISON) has no entry in Go, so Go prints `errno 133`;
    - errno 73 is `RFS specific error` in Go, where lowering gives
      `rFS specific error`.
  - Test: `os_text_is_gos_errno_text`.
- **`src/msgextras/fetch.rs` (link preview dial): fixed.**
  - It stripped ` (os error N)` but kept glibc's capital letter. Go prints
    `dial tcp a:443: connect: connection refused`, and that text is the err
    of the request's diagnostic record (component `link_preview`, app_logs)
    on a 5xx preview failure.
  - It now uses the transport's `os_text`.
- **`src/admin/forms.rs` `path_error`: matches.**
- **`src/media/limits.rs`: fixed.**
  - A value that is not UTF-8 was quoted after lossy decoding, which gives
    U+FFFD. Go quotes the variable's own bytes, so `\xff`.
  - It now quotes the bytes with strconv.Quote's rules (`go_quote_bytes`,
    made `pub(crate)`).
  - Test: `a_value_that_is_not_utf8_is_quoted_byte_for_byte` (Unix).
- **`src/landing.rs` `load_os_types` (non-Windows): fixed.**
  - It matches `mime/type_unix.go` (globs2 first; any globs file that opens
    ends the search; otherwise the four `mime.types` files).
  - The one difference was that a file that was not UTF-8 counted as
    unreadable. Both files are now read as bytes.
  - What `TypeByExtension` returns depends on which of these files the runtime
    image has. That is why the image installs exactly Go's package list (see
    below).
- **`src/gohttp/roots.rs`, `src/uploads/klipy_net.rs`: match.** On Linux the
  system roots come from `SSL_CERT_FILE`/`SSL_CERT_DIR`, else Go's file and
  directory lists, which the image's `ca-certificates` provides.
- **`src/frontend.rs`, `src/uploads/mod.rs`, `src/media/multipart.rs`,
  `src/landing.rs` (path checks): match.** Only `/` is a separator, there are
  no volumes, and every valid name is local, as in Go's Unix `filepath`.

Not fixed:
- **`UPLOAD_DIR` is read with `to_string_lossy`** (`src/uploads/mod.rs:55`).
  Go keeps a non-UTF-8 path byte for byte (`server/config/config.go`,
  `getEnv("UPLOAD_DIR", ...)`). Fixing it means carrying the directory as
  `OsString`/`PathBuf` through every uploads reader, which is outside this
  task. A non-UTF-8 upload directory is not a configuration anyone uses.
- **`os_text` lower-cases only the first ASCII letter.** errno 73 is the one
  place where Go's table differs, as listed above.

## Arithmetic checked for the debug build

The only new arithmetic is the signal-table index in `exit_text`:
`usize::try_from(signal)` followed by `checked_sub(1)`, then `get`. It cannot
wrap or panic. The debug test run on Linux passed.

## Parity scripts (Windows, Go binary against the Rust release build)

These cover the code paths that changed on Windows too: look_path, the
metadata run errors, backup, and link preview dial:

| Script | Result |
|---|---|
| `music.mjs` | identical |
| `ops.mjs` | identical |
| `messages-extras.mjs` | identical |

The Unix-only changes are covered by the unit tests above, run in the Linux
container. No parity script runs a Linux Go binary.

## The image: `Dockerfile.rust`

Files: `Dockerfile.rust` and `Dockerfile.rust.dockerignore` at the root.
BuildKit reads `Dockerfile.rust.dockerignore` for this build only, so the
meaning of `.dockerignore` does not change.
- The ignore file is the root `.dockerignore` plus `crates/**/target`,
  `contract`, `artifacts` and `implementation`.
- Nothing existing changed: not the Go Dockerfiles, `docker-compose.yml`, the
  Space files or any workflow.

Stages:
1. **frontend:** a line-for-line copy of `./Dockerfile` stage 1: node:26-alpine
   on `$BUILDPLATFORM`, npm ci, the Electron contracts, the root package.json,
   and the `VITE_SENTRY_DSN`/`VITE_UI_SHELL_V2` args and Sentry secrets.
2. **go-helpers:** `golang:1.27.5-bookworm` builds `hichat-pgprobe`,
   `hichat-media-exec`, `hichat-music-worker` and `hichat-js-exec` with
   `./Dockerfile`'s flags. These are separate Go programs, not the server, and
   none of them was ported:
   - `hichat-pgprobe --build-preflight` validates PostgreSQL TLS when HF mounts
     the secrets.
   - `hichat-music-worker` and `hichat-js-exec` make up the split music worker
     (`deploy/music-worker/`).
   - `hichat-media-exec` is used by Go's remote yt-dlp executor. The Rust
     server does not port that executor (parity-notes/music.md), so no Rust
     code calls this binary.

   Keeping all four makes the image hold every program the Go image holds.
3. **backend:** `rust:1.99.1-bookworm`, the toolchain CI pins, on the
   runtime's Debian release.
   - `cargo fetch --locked` runs for the host target, then `cargo build
     --release --locked --offline`.
   - `HICHAT_EMBED_FRONTEND_DIR=/app/client/dist` embeds the client, as
     `//go:embed all:dist` does.
   - `CARGO_PROFILE_RELEASE_STRIP=symbols` strips symbols, as Go's `-s -w`
     does.
   - The target directory is removed in the same layer.
   - Migrations come from `server/database/postgres_migrations` (build.rs).
4. **runtime:** `debian:bookworm-slim` with exactly `./Dockerfile`'s contents:
   - the same apt upgrade and package list (ca-certificates, tzdata, ffmpeg,
     python3, pip, sqlite3, curl, wget, openssl, libssl3, bash, procps, git,
     git-lfs) and the same dpkg version floors;
   - huggingface_hub 1.26.0 (wheels only), yt-dlp 2026.10.21 checked against
     SHA2-256SUMS, and deno 2.9.8 by digest;
   - the same `--version` checks and libopus smoke test, and the pgprobe
     preflight;
   - `chown -R 1000:1000 /app` with root at run time; `ENV SERVER_HOST`,
     `SERVER_PORT=7860`, `UPLOAD_DIR`, `DATA_EXPORT_DIR` and `DATABASE_PATH`;
   - `EXPOSE 7860`, the same `HEALTHCHECK` on `/api/health`, and
     `CMD ["/app/hichat-server"]`.

   The Rust server reads `SERVER_HOST`/`SERVER_PORT` as Go does
   (`src/main.rs`).
- **Music audio:** clearly marked, and not added.
  - libwebrtc, a 500 MB download, is on an unmerged branch.
  - The note sits after stage 3, and there is a marker line in stage 4 for its
    run-time libraries.
  - Until that branch merges, playback behaves as music.md describes for a
    build without WebRTC publishing.
- **Pinning:** follows the existing Dockerfiles. Builder and base images are
  pinned by tag (golang, rust, node, debian), deno by digest, yt-dlp by
  version and checksum, and huggingface_hub by version.
  - The local `rust` image (`9181b56c...`) is untagged: Rust 1.99.1 on Debian
    12. Its digest is not the tag's current index, which is
    `sha256:e6f2cff3...`, so a build would pull the tag.

`docker build --check -f Dockerfile.rust .` reports no warnings. All five base
tags resolve.

### Image build: not run

`df -h /c` showed 3.6 GB free when the build was due; the limit is 8 GB. The
build was not started. It would pull rust:1.99.1-bookworm (the local copy is
a different digest), golang:1.27.5-bookworm and node:26-alpine (neither is
local), npm and Go modules, and the apt packages.

Size estimate, unverified:
- The local `hichat-primary-qa:20261024-fatal-logging` image, built from
  `./Dockerfile` with the Go server only, has:
  - a 94.2 MB layer for `/app/hichat-server` (Go with the client embedded);
  - another 94.2 MB layer from `chown -R /app`;
  - a 684 MB apt/pip/yt-dlp layer;
  - deno at 96.1 MB and the debian base at 85.3 MB;
  - 1.45 GB of disk use in all.
- The Go Dockerfiles and CI state no image size. The only figure is "~30MB
  larger than alpine" in `./Dockerfile`.
- The Rust binary is 19.3 MB stripped without a client. With a client of
  60-80 MB embedded it should be about as large as the Go binary.
- The helpers add what `./Dockerfile`'s current image also carries.

Still to verify, once disk allows:
1. `docker build -f Dockerfile.rust -t hichat-server-rust:w12 .`
2. Run it with `--network container:<pg>` and the TLS `DATABASE_URL`, and
   check that the HEALTHCHECK turns healthy.
3. Compare `docker history` with the Go image.
4. Remove the image and its build-cache records (by id from `docker buildx du
   --verbose`, never an unfiltered prune).

## What the cutover still needs

- The image built and run once: health, register/login, the HEALTHCHECK
  state, `docker history` sizes. SIGTERM to the binary as PID 1 is already
  shown above (debian container, exit 0); only the run in the image itself
  remains.
- Go's full shutdown order and its `shutting down` and `server stopped
  gracefully` lines (another agent's task: src/main.rs, src/shutdown.rs).
- Music audio (libwebrtc) merged, with its build step and run-time libraries
  added at the marked places.
- The remote yt-dlp executor (`HICHAT_MUSIC_WORKER_TOKEN`), if production uses
  it. Its Go helper binaries are already in the image.
- arm64: `./Dockerfile` is built multi-arch on release tags
  (build-desktop.yml). Building the Rust stage under qemu works but is slow.
  Cross-compiling would need a target toolchain in stage 3. Not tried.
- A Linux run of the parity scripts against a Linux Go build, for the texts
  that only Linux prints (errno, signals, MIME from `/etc/mime.types`). Today
  they are covered by unit tests only.
- The owner's decision to switch `publish-server-image.yml`, the HF Space and
  `docker-compose.yml` to `Dockerfile.rust`. None of them was changed.
