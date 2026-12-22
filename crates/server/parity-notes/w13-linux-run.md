# W13: the merged server on Linux, built, tested and run against Go's Linux build

Branch `server/w13-linux-run`, from 8bd70514. Everything below ran on this
Windows machine in Docker Desktop containers of my own. Their names all
start with `hichat-w13-linux`. No network was used: build containers ran
with `--network none`, and nothing was pulled or downloaded.

## 1. Build and tests on Linux

Setup:
- Container from the local rust image `9181b56c2a21` (Rust 1.99.1, Debian 12
  bookworm), started with `--network none`.
- The host's `~/.cargo/registry/{cache,index}` (420 MB) was copied into the
  volume `hichat-w13-linux-cargo`.
- The source was a `git -c core.autocrlf=false archive` of HEAD, so it had
  LF endings as on CI (the Windows working tree has CRLF). It covered
  `crates/server`, `server`, `contract` and `testdata`.
- Script: `crates/server/tools/linux-run/build.sh`. The other scripts are
  next to it: `debugtest.sh`, `negctl.sh`, `stage3.sh`, and `setup.sh`,
  which holds the PostgreSQL, certificate-volume, Go-build and
  build-container commands.

| Command (crates/server, `--locked --offline`) | 8bd70514 | this branch |
|---|---|---|
| `cargo build --release` | clean, 4 min 26 s | clean |
| `cargo test --release` | 500 passed, 2 ignored | 502 passed, 2 ignored |
| `cargo test` (debug, as CI runs it) | not run | 502 passed, 2 ignored |
| `cargo clippy --release --all-targets -D warnings` | **not run** | **not run** |

Clippy could not run. The local rust image has no clippy component
(`rustup component list --installed` shows only cargo, rustc and rust-std),
and adding one needs the network. The host has no `x86_64-unknown-linux-gnu`
target either, so a cross clippy from Windows was not possible. CI's Linux
job (`.github/workflows/rust-server.yml`) does run clippy.

Every `cfg(unix)` test compiled and passed on Linux, among them:
- `shutdown::tests::both_unix_signals_are_received`;
- `localtime::tests::unix_zone_sources`, `the_process_zone_resolves`,
  `matches_go_zone_vectors`;
- `ops::backup::tests::exit_text_names_signals_as_go_does`,
  `a_killed_child_reads_as_its_signal`, `a_missing_program_reads_like_go`;
- `music::metadata::tests::look_path_and_run_errors_follow_go`;
- `gohttp::transport::tests::os_text_is_gos_errno_text`;
- `media::limits::tests::a_value_that_is_not_utf8_is_quoted_byte_for_byte`.

None failed, so the existing unix code needed no compile or test fix. The
two defects fixed on this branch (section 4) were found by running the
servers.

Windows after the fixes (crates/server, `--offline`):
- `cargo build --release` and `cargo clippy --release --all-targets -D
  warnings`: clean.
- `cargo test --release`: 497 passed, 2 ignored.
- `cargo fmt`: applied.

## Go for Linux

The Go server was built in the local golang image `4fa7c968ba93`:
- `GOTOOLCHAIN=local`, `CGO_ENABLED=0`, `GOPROXY=off`, `-buildvcs=false`;
- the host's module cache mounted read-only;
- `--network none`;
- a plain `go build`, as `hichat-go.exe` was built (`go version -m`: no
  tags, no ldflags).

That image is Go 1.27.4. `go.mod` asks for 1.26.12, so the 1.26.10 and
1.26.8 images refuse it, and there is no local 1.27.5 image. The reference
`hichat-go.exe` is 1.27.5.

The stdlib files these texts come from were compared between the two
versions:
- identical: `syscall/zerrors_linux_amd64.go`, `syscall/syscall_linux.go`,
  `mime/type.go`, `mime/type_unix.go`, `os/exec_posix.go`, `os/signal/*`,
  `time/zoneinfo_unix.go`, `time/zoneinfo_read.go`,
  `net/dnsclient_unix.go`, `net/dnsconfig_unix.go`, `net/net.go`;
- different: only `net/http/transport.go`. 1.27.5 stops offering h2 to an
  HTTP proxy, which no script here reaches.

## The run environment (items 2 to 4)

- **PostgreSQL:** `hichat-w13-linux-pg`, from the fixture image
  `hichat-e2e-pg-8edbcce1d54f61e1:fixture` (PostgreSQL 18.6).
  - Data on tmpfs.
  - The image's own certificates have expired. Its entrypoint was wrapped
    to copy in the current shared test CA, server certificate and
    `pg_hba.conf`, with the key at mode 0600, through the volume
    `hichat-w13-linux-certs`.
  - verify-full mutual TLS, as the server requires
    (`server/database/postgres.go:59`).
  - `--dns 127.0.0.1`, so the namespace's resolv.conf is `nameserver
    127.0.0.1`. Nothing outside it can answer a lookup.
  - Ports 9940-9959 are published on 127.0.0.1.
- **The servers:** each Linux binary is mounted into
  `hichat-primary-qa:20261024-fatal-logging`, which is Go's own runtime
  image built from `./Dockerfile` (debian bookworm-slim with Go's apt set).
  So tzdata, `/usr/share/mime/globs2`, `/etc/mime.types` and the CA files
  are production's.
  - The binary runs as PID 1 through `sh -c 'exec bin 2>&1'`, so stdout and
    stderr are one ordered stream.
  - It shares the PostgreSQL container's network namespace, because the
    server certificate names 127.0.0.1 only.
- **The harness:** `contract/parity/linux-docker.mjs`, the docker
  counterpart of `harness.mjs`. It makes a fresh database per run and
  offers the same `q`/`call`/`register`/`restart`/`log`, plus `signal()`
  (`docker stop -t 60`, or `docker kill -s SIG`) and `exec()`.
  - Requests reach the server through Docker Desktop's port forwarder.
    That is why `TRUSTED_PROXIES=0.0.0.0/0` is set, and why the Windows
    script's connection-level checks are not repeated: a refused connect,
    or how a socket ended, would describe the forwarder.

## 2. The image: not built

`docker image inspect` on the exact references `Dockerfile.rust` names:

| Reference | Local? |
|---|---|
| `node:26-alpine` (stage 1) | missing |
| `golang:1.27.5-bookworm` (stage 2) | missing (only an untagged 1.27.4) |
| `rust:1.99.1-bookworm` (stage 3) | missing as a tag; the untagged `9181b56c2a21` is that toolchain, but `FROM` would pull |
| `denoland/deno:bin-2.9.8@sha256:b507…` | missing |
| `debian:bookworm-slim` (stage 4) | local |

The build would also need the network for npm, Go modules, `cargo fetch`,
apt, pip and yt-dlp. So `docker build` and `docker build --check` were not
run, the tag `hichat-w13-linux:test` does not exist, and no image size was
measured.

What was run instead, offline. **These are substitutes, not the image.**
- **Stage 3, step by step** (`crates/server/tools/linux-run/stage3.sh`), in
  `9181b56c2a21`:
  - the `/app/crates/server` layout;
  - `Cargo.toml` and `Cargo.lock` with the stub `main.rs`, then `cargo
    fetch --locked --target <host>` (with `--offline` added). It passed, so
    the manifest and lock are fine with the stub;
  - the migrations copied to `/app/server/database/postgres_migrations`;
  - the crate copied over;
  - `HICHAT_EMBED_FRONTEND_DIR` set to a two-file stand-in for the client
    dist, plus `CARGO_PROFILE_RELEASE_STRIP=symbols`, then `cargo build
    --release --locked --offline` and `install`.

  Result: a 19,462,192-byte stripped binary, built in 4 min 4 s.
- **Stage 4's runtime contract:** that binary ran in Go's runtime image
  with `Dockerfile.rust`'s `ENV` (SERVER_HOST, SERVER_PORT=7860,
  UPLOAD_DIR, DATA_EXPORT_DIR, DATABASE_PATH) and its `HEALTHCHECK`, given
  as `--health-cmd 'curl -fsS http://localhost:${SERVER_PORT}/api/health ||
  exit 1'` with interval 30 s, timeout 5 s, start period 60 s and 3
  retries. `--health-start-interval 5s` was added to shorten the wait.
  - It turned **healthy** on the third check.
  - `/api/health` answered 200: `status ok`, `database true`,
    `readiness_polled true`.
  - `GET /` served the embedded stand-in `index.html`.
  - `/data/uploads` and `/data/exports` were created.
  - `docker stop`: exit 0 in 1.7 s, ending `server stopped gracefully`.
- **Sizes:**
  - Go image `hichat-primary-qa:20261024-fatal-logging`: 1.45 GB. Layers:
    the Go binary with the client 94.2 MB, the same again from `chown -R
    /app`, apt/pip/yt-dlp 684 MB.
  - Rust binary: 19.5 MB stripped, with a stand-in client; 22.5 MB
    unstripped without a client (the plain `cargo build --release`).
  - The Rust image's size stays unmeasured. It would be Go's layers with
    the Go server replaced by the Rust one plus the real client (and the
    same `chown` copy), and with the four Go helper binaries added.
  - That image predates the current `./Dockerfile`: its `ENV` has no
    `DATA_EXPORT_DIR`, which today's `./Dockerfile:240` and
    `Dockerfile.rust` both set.

No defect was found in `Dockerfile.rust` or its `.dockerignore`. The ignore
file keeps everything stage 3 reads: `crates/server` except `target`, and
`server/database`.

## 3. Stopping on Linux: `contract/parity/shutdown-linux.mjs`

Both runs used the same port (9940), each alone. In each scenario the
servers ran Go's 1.27.4 Linux build and this branch's Linux release build.

| Scenario | What happens |
|---|---|
| `term` | `docker stop -t 60` (SIGTERM) |
| `int` | `docker kill -s INT` |
| `second` | `docker stop`, then `kill -s INT` 0.4 s later and a second SIGTERM 0.3 s after that, during the drain |
| `deadline` | `docker stop` with a request that never completes |

In `term` and `int`, these were in place when the signal came:
- a paused music queue row;
- four WebSocket clients, two of them in a voice channel on a fake LiveKit;
- one client already gone, with its offline transition pending;
- a login whose body was still arriving, completed 1 s after the signal.

Compared:
- the exit code;
- the time to exit, in bands (after the held request's body for
  term/int/second, and in total for deadline);
- the answer to the request in flight;
- the stop's log records, in order;
- the complete log stream from boot to exit;
- the close frames and frames each socket got;
- the LiveKit calls;
- the presence rows before and after;
- the music rows;
- every table's row count before and after;
- for `deadline`, the app_logs row.

Result:
- **Identical** for every field but the complete stream:
  - exit 0;
  - the exit 0-1 s after the held request's body, and the `deadline` stop
    within 4.5-8 s;
  - `401` with `Connection: close` to the request in flight;
  - the same 10 stop records in the same order (`shutting down`, `stopped`,
    `hub shut down connections_closed=3`, four `removeParticipant`,
    `audit log service stopped`, `shutdown backup skipped`, `server stopped
    gracefully`);
  - no close frame on any socket;
  - four `RemoveParticipant` calls;
  - presence rows left `online`, the pending transition dropped;
  - the music row untouched;
  - the table counts equal;
  - in `second`, both later signals ignored, the server still alive at
    2 s, then the answer and the exit;
  - the `HTTP shutdown deadline exceeded` warning and its app_logs row
    (`err: context deadline exceeded`).
- Raw times (ms):

  | Server | term | int | second | deadline |
  |---|---|---|---|---|
  | Go | 1947 | 1480 | 2479 | 5340 |
  | Rust | 1537 | 1527 | 2403 | 5355 |

  Each includes the 1 s (or 2 s) the script waits before completing the
  body.
- **The complete stream differs.** It is not a Linux difference, and it is
  outside this task's files:
  - Go prints slog text records: its two `log` lines at start, `structured
    logging initialised`, `yt-dlp/ffmpeg version detected`, `foreign key
    enforcement enabled`, the i18n lines, `CORS allowed origins
    configured`, `server listening addr=…`, one `http request` access
    record per request, `ws.hub client connected`, `user connected with
    status from pref_status`, `voice user joined voice channel` and `ws.hub
    user fully disconnected`;
  - Rust prints `LEVEL component message` lines, and it has none of the
    records above, on any platform. `git grep` finds no `"http request"`,
    `client connected` or `user joined voice channel` in `crates/server/src`.
    These are missing records, not only a different layout. `shutdown.mjs`
    drops access lines from its comparison, so the Windows parity never
    showed it. Rust prints `music bot dependency found` and `listening on
    http://…` instead;
  - each server's stream is in its JSON output (`stream`).

## 4. Linux-only texts: `contract/parity/linux-texts.mjs`

### errno, through the failed diagnostics e-mail's app_logs row

| Case | Go (Linux) | Rust before | Rust now |
|---|---|---|---|
| refused (`127.0.0.1:<closed>`) | `dial tcp 127.0.0.1:P: connect: connection refused` | same | same |
| no route (`172.17.255.250`, an unused bridge address) | `dial tcp 172.17.255.250:80: connect: no route to host` | same | same |
| reset by peer (a fake that reads, then sends RST) | `read tcp 127.0.0.1:E->127.0.0.1:P: read: connection reset by peer` | `read: connection reset by peer` | **same as Go** |
| NXDOMAIN (a fake resolver at 127.0.0.1:53) | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: no such host` | `dial tcp: lookup nosuch.hichat.test: no such host` | **same as Go** |
| no resolver listening | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: read udp 127.0.0.1:E->127.0.0.1:53: read: connection refused` | `dial tcp: lookup nosuch.hichat.test: no such host` | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: no such host` (**differs**) |

Also, the link preview of `https://nosuch-preview.hichat.test/x`: both
answer 502 `PREVIEW_UPSTREAM`, and both write the `server error` app_logs
row with `err: "PREVIEW_UPSTREAM: DNS lookup failed: lookup
nosuch-preview.hichat.test on 127.0.0.1:53: no such host"`. The base build
wrote it without ` on 127.0.0.1:53`. That base build differs from Go in 4
places; this build differs in 1, the unanswered resolver.

E is the kernel's ephemeral port, masked. The fakes
(`contract/parity/tools/linux-netfakes.mjs`) run in a `node:22-bookworm-slim`
container in the servers' namespace.

**Fixed: the reset text** (`src/gohttp/transport.rs`, `Conn::cause`).
- Go builds `net.OpError{Op: "read", Net: "tcp", Source: laddr, Addr:
  raddr}` from the addresses the netFD stored at connect (`net/fd_posix.go`
  setAddr, `net/net.go` OpError.Error).
- Rust asked the socket for its peer name when the error came. On Linux a
  reset socket has none (`getpeername` gives ENOTCONN), so it fell back to
  `read: …`.
- The addresses are now taken once at the dial (`Conn.addrs`).
- On Windows nothing changes: there the peer name survives a reset.
- Checks:
  - unit test `gohttp::transport::tests::a_reset_names_both_ends` (RST
    through SO_LINGER 0). With the old line put back, it fails on Linux
    (run in the container: `FAILED … transport.rs:1934`);
  - the `reset by peer` case of `linux-texts.mjs errno` (the base build
    differs, this build matches).

**Fixed: the server in "no such host"** (`src/gohttp/transport.rs`
`no_such_host` and `first_nameserver`, used by `default_dial`; the
link-preview lookup in `src/msgextras/fetch.rs` uses it too).
- Go's pure resolver returns `DNSError{Server: server}` for NXDOMAIN
  (`net/dnsclient_unix.go:328-332`, `tryOneName`). `DNSError.Error` adds
  ` on <server>` (`net/net.go:719-728`). The server is the first
  `nameserver` of `/etc/resolv.conf` whose address `netip.ParseAddr` takes,
  joined with `:53`, or `127.0.0.1:53` when there is none
  (`net/dnsconfig_unix.go:51-59,138-140`, `net/dnsconfig.go:26`).
- On Unix Rust now reads resolv.conf the same way; elsewhere the text is
  unchanged.
- An empty host keeps `lookup : no such host` without a server, as
  `net/lookup.go:313-315` returns before asking any.
- Only names Go sends to a server get one (settled after review, below).
- Checks:
  - unit test `first_nameserver_follows_dns_read_config`, with cases from
    `dnsReadConfig`'s rules: comments, a refused address, a leading zero,
    IPv6 with and without a zone, no server. Go 1.27.4 on Linux named the
    same server for each text: each was mounted as `/etc/resolv.conf` in a
    `--network none` container and a valid name looked up, which prints
    `lookup x on S: dial udp S: ...`. For the three without a server Go
    tries defaultNS in order, `127.0.0.1:53` then `[::1]:53`; offline both
    fail and the text names the last, `[::1]:53`. An NXDOMAIN from the
    first names `127.0.0.1:53`, which is Rust's fallback;
  - the `no such host` case of `linux-texts.mjs errno`, for `default_dial`
    (the base build differs, this build matches);
  - the `link preview, no such host` case, for `fetch.rs` `lookup` (the
    base build differs, this build matches).
- cgo: the Linux Go build here is `CGO_ENABLED=0`, but production's
  `./Dockerfile:81` builds the server with `CGO_ENABLED=1`. Go still picks
  its own resolver for `hosts: files dns` and a resolv.conf it understands
  (`net/conf.go:232` hostLookupOrder). To check, the cgo binary was copied
  out of `hichat-primary-qa:20261024-fatal-logging` (go1.27.2,
  `CGO_ENABLED=1`) and run through `linux-texts.mjs errno`. Its five
  diagnostics texts matched the 1.27.4 build. Only the link preview case
  differed, because that older build predates the preview's correlation
  id and record.

**Fixed after review: names Go refuses before asking a server**
(`src/gohttp/transport.rs` `lookup_host`, `refused_before_dns`,
`is_domain_name`; `default_dial` and `src/msgextras/fetch.rs` `lookup`, which
also serves the CheckRedirect lookup on the host as written).
- The fix above added ` on <server>` to every failed lookup. Go adds it only
  after a DNS exchange. `goLookupIPCNAMEOrder` returns
  `newDNSError(errNoSuchHost, name, "")` when `!isDomainName(name)`, before
  any server is asked (`net/dnsclient_unix.go:657-660`). `isDomainName`
  (`net/dnsclient.go:89-146`) refuses: empty labels; a '-' after a dot or
  before one, or at the end; labels over 63 bytes; names over 253 bytes
  (254 with a final dot); any byte outside `[A-Za-z0-9_.-]`, so any
  non-ASCII name; and all-digit names. `DNSError.Error` prints ` on S` only
  when `Server != ""` (`net/net.go`).
- The previous Rust build, on Linux: `lookup a..b on 127.0.0.1:53: no such
  host` in the diagnostics row and in the link preview's `server error` row.
  Go and the base build print `lookup a..b: no such host`.
- It was worse for numeric names. glibc `getaddrinfo` reads `2130706433`,
  `127.1` or `0x7f.1` as IPv4 addresses (inet_aton; `getent ahosts` in
  `debian:bookworm-slim` gives 127.0.0.1 for all three). For `2130706433`:
  - Go: `dial tcp: lookup 2130706433: no such host`, and the link preview
    answers 502 `PREVIEW_UPSTREAM`;
  - Rust, this branch before and the base alike: dialled 127.0.0.1:80
    (`connect: connection refused`), and the preview answered 403
    `PREVIEW_BLOCKED` with no app_logs row.
- Now, on Unix only, `lookup_host` applies Go's `isDomainName` before
  getaddrinfo is called. A refused name gets `lookup H: no such host` with
  no server and no lookup; any other name keeps the resolv.conf server on
  failure. An IPv6 literal with a zone is an address to Go
  (`netip.ParseAddr`, `net/lookup.go:316`), so it still goes to
  getaddrinfo. Windows is unchanged: Go asks `GetAddrInfoW` for any name
  there (`net/lookup_windows.go:93-118`, hostLookupCgo unless `netdns=go`),
  as Rust does.
- Checks:
  - unit test `is_domain_name_matches_go`: 45 names, with the answers Go
    1.27.5 gave through `//go:linkname isDomainName net.isDomainName`
    (allowed; `dnsclient.go:85-88`), among them `.`, `a..b`,
    `foo-.example`, `-x.example`, `çiçek.example`, `1234567`, `127.1`,
    `0x7f.1`, `_srv.example`, `foo.onion`, 63/64-byte labels and
    253/254/255-byte names with and without a final dot. The program is
    `$SP/w13-linux-run-settle/vec/main.go`;
  - unit test `names_go_refuses_name_no_server` (cfg(unix)): ten names with
    the texts Go 1.27.4 printed on Linux (`LookupIPAddr` in a `--network
    none` container). Negative control on Linux
    (`tools/linux-run/negctl-lookup.sh`, which takes the gate out): it
    FAILS with `left: "lookup a..b on 192.168.65.7:53: no such host"`;
    with the gate restored it passes;
  - unit test `an_empty_name_is_no_such_host` (every platform);
  - `linux-texts.mjs errno`, new cases: diagnostics with
    `RESEND_BASE_URL=http://a..b/` and `http://2130706433/`, and link
    previews of `https://a..b/x`, `https://foo-.example/x` and
    `http://2130706433/x`. The previous build differs from Go on all five;
    this build matches on all five.
- Not followed, with the reason:
  - a non-domain name listed in `/etc/hosts`: Go's resolver reads the files
    before the check (`dnsclient_unix.go:639-655`). Rust refuses it;
  - `hosts: files` alone in nsswitch.conf: Go asks no server for any name
    and prints none. Rust still names the server;
  - an nsswitch `hosts` line with an `mdns*` source (a `.local` name) or
    `myhostname` (the machine's own name): production's cgo build gives
    such names to libc (`net/conf.go:395-415`, hostLookupCgo), whose
    error names no server. Debian bookworm-slim, the base of both images,
    ships `hosts: files dns`, so this does not arise there;
  - `0x7f.1`, `0x7f000001` and other inet_aton forms that are domain names:
    Go sends them to DNS (`lookup 0x7f.1 on S: ...`), while glibc reads them
    as 127.0.0.1. Matching this needs a DNS client or an inet_aton
    classifier. The base build has the same difference;
  - `*.onion`: Go's `nameList` drops the name (`avoidDNS`,
    `dnsclient_unix.go:518-524`), so `LookupIPAddr` returns no addresses and
    a nil error. Go's link-preview dialer then reads `ips[0]` of an empty
    list (`server/services/link_preview_service.go:91-102`): an index
    panic in the transport's dial goroutine, which has no recover
    (`net/http/transport.go:1692-1700`). That was read, not run. Rust does
    not copy a crash: getaddrinfo fails and the text is `lookup x.onion on
    S: no such host`. This is outside this branch.

Not fixed:
- **A resolver that does not answer.** Go's own DNS client reports the UDP
  exchange's error, including the ephemeral source port. Rust resolves
  through glibc `getaddrinfo`, which says only EAI_AGAIN or EAI_NONAME, so
  it cannot tell "refused" from "timed out" from "no such host". Matching
  this needs a DNS client in the crate.
- **`options rotate`** in resolv.conf moves Go to the next server from
  query to query. Rust always names the first.
- **The GIF client** (`src/uploads/klipy_net.rs`) and the one-shot Hetzner
  client (`src/email/resend.rs` `connect`) still format resolver failures
  their own way (`lookup X: <Rust error>`, or Rust's io::Error text). They
  are not cfg(unix) code; see w12-linux.md and w11-shutdown.md.

### MIME types: `/static/landing/f<ext>`

Upload serving (`/api/uploads/...`) never consults the system table. Go
sets Content-Type from `http.DetectContentType` refined by
`pkg.RefineMIME` (its own table, `server/pkg/sniff.go:110`), then calls
`ServeContent` with an empty name (`server/handlers/upload_download.go:398-431`).
The table from globs2 or mime.types is read where `http.FileServer` serves
by extension:
- `/static/landing/` (`server/routes_static.go:33-41`, Rust
  `landing.rs`);
- the client (Rust `frontend.rs`).

So landing is where it shows.

The extension list was every extension of the image's `globs2` and
`/etc/mime.types`, plus an upper-case variant of each: 4114 names.
- First with `/usr/share/mime/globs2` present.
- Then with `--tmpfs /usr/share/mime`, so Go and Rust fall back to
  `/etc/mime.types` (`mime/type_unix.go` initMimeUnix). 3313 answers
  differ between the two tables, so both paths were exercised.

**Identical** for all 8228 requests (status and Content-Type).

### Time zones: the local times in `/api/health`

`checks.account_asset_cleanup.last_checked_at` and `last_success_at` were
read under these settings:
- TZ unset, with the image's `/etc/localtime` (UTC): `Z`;
- TZ unset, with `/etc/localtime` linked to Asia/Kolkata: `+05:30`;
- `TZ=`: `Z`;
- `TZ=UTC`: `Z`;
- `TZ=Europe/Istanbul`: `+03:00`;
- `TZ=:Asia/Tokyo`: `+09:00`;
- `TZ=/usr/share/zoneinfo/America/New_York`: `-05:00`;
- `TZ=Not/AZone`: `Z`.

**Identical** for all eight.

### Signal names (`exit_text`)

A backup cycle whose `hf`, first on PATH, kills itself with SIGUSR1 (about
6 minutes, the first cycle's delay). Both servers wrote the row `backup
step failed` with `error: "hf sync: signal: user defined signal 1 (output:
)"`, `step: "hf sync uploads"`, then `backup cycle complete`.
**Identical.**

The MIME, TZ and signal runs used the base build (8bd70514). This branch
does not touch that code.

## Parity scripts run (Go and Rust, each alone, on my ports)

| Script | Where | Result |
|---|---|---|
| `shutdown-linux.mjs` (new) | Linux, 9940 | identical except `stream` (the log format, above) |
| `linux-texts.mjs errno` (new) | Linux, 9940 | 1 difference: the resolver that does not answer (above); the base build had 4 |
| `linux-texts.mjs mime tz` (new) | Linux, 9940 | identical |
| `linux-texts.mjs signal` (new) | Linux, 9945/9955 | identical |
| `messages-extras` | Windows, Go 9960 / Rust 9970 | identical |
| `diagnostics` | Windows | identical |
| `email` | Windows | identical |
| `outbound` | Windows | 3 lines: Go offers ALPN `h2`, the difference w9-outbound.md lists |
| `verification-provider` (dummy RESEND_*, HTTPS_PROXY at a closed port) | Windows | identical |
| `shutdown` | Windows | identical. A first run differed on `writeHeld` (1 against 2) in `window` and `windowTimeout`; it counts waiting UPDATEs in `pg_stat_activity` of the shared database, where other agents' runs were active. Rerun alone, identical. |

The Windows runs used `hichat-go.exe` and this branch's Windows release
build. Ports 9940-9959 were published by my PostgreSQL container, so the
Windows runs used 9960 (Go) and 9970 (Rust).

### After review (the isDomainName fix, commit after a2bfa246)

Rebuilt from scratch in the same setup (`tools/linux-run/setup.sh` steps
1 to 4, then `negctl-lookup.sh`), with Go's 1.27.4 Linux build from the
first run, because `server/` is unchanged.

| Check | Where | Result |
|---|---|---|
| `cargo build --release --locked --offline` | Linux | clean, 4 min 9 s |
| `cargo test --release --locked --offline` | Linux | 505 passed, 2 ignored |
| `negctl-lookup.sh` (gate taken out) | Linux | `names_go_refuses_name_no_server` FAILED; passes again with the gate restored |
| clippy | Linux | not run (no clippy component, as before) |
| `cargo build/test/clippy --release --offline`, `cargo fmt` | Windows | clean; 499 passed, 2 ignored; clippy clean |
| `linux-texts.mjs errno` | Linux, 9940 | 12 cases. Go against this build: 1 difference, the resolver that does not answer (as before). Go against the previous build: 6 differences, that one and the 5 new cases. |
| `messages-extras` | Windows, 9960/9970 | identical |
| `diagnostics` | Windows | identical |
| `email` | Windows | identical |
| `outbound` | Windows | 3 lines: Go offers ALPN `h2` (as listed) |
| `verification-provider` (env as above) | Windows | identical |
| `shutdown` (its `window` scenario previews `https://example.com/window`) | Windows | identical |

Not rerun after review:
- `shutdown-linux.mjs` and `linux-texts.mjs mime tz signal`.
  `lookup_host` serves only the Resend client (`email/resend.rs`, through
  `default_dial`) and the link preview (`msgextras/fetch.rs`). Those
  scripts send no e-mail and fetch no preview by host name; the fake
  LiveKit is an IP literal.
- `admin-delete`, `campaign` and `w8-admin`: their Resend fakes are at
  `http://127.0.0.1:<port>/`, an IP literal that never reaches
  `lookup_host`.

## Not run

- clippy on Linux (no clippy in the local rust image; see section 1).
- `docker build -f Dockerfile.rust` and the image itself: four base images
  are not local, and the build needs the network (section 2). There is no
  measured image size and no `docker history` of a Rust image. The arm64
  build was not tried either.
- `Dockerfile.rust` stages 1, 2 and 4 as written: npm, the Go helpers,
  apt, pip, yt-dlp and deno. Stage 4's run-time contract was checked on
  Go's runtime image, an older build of the same package list.
- Go 1.27.5 for Linux: there is no local image, so Go 1.27.4 was used (the
  stdlib files compared are identical, above).
- The Windows `shutdown.mjs` connection-level checks (a refused connect, an
  idle keep-alive closed, a socket's FIN or RST) on Linux: Docker Desktop's
  port forwarder sits in between.
- The `archive` and `collector` scenarios of `shutdown.mjs` on Linux: they
  do not depend on the signal path.

## Leftovers

Containers, volumes and the image list are back as they were; the report
lists what was removed. Scratch files are in `$SP/w13-linux-run/`: the
scripts, the Linux binaries and the JSON outputs. The review round's are
in `$SP/w13-linux-run-settle/`: the Go vector program (`vec/`), the
Linux build log, the Linux binary (`rs/`) and the errno and Windows
outputs. No secrets: the test
database's certificates were only copied into a volume, which is removed.
