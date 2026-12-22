# W13: the merged server on Linux, built, tested and run against Go's Linux build

Branch `server/w13-linux-run-settle` (from `server/w13-linux-run`, from
8bd70514). Everything ran on this Windows machine in Docker Desktop
containers of my own, named `hichat-w13-linux*`. The network was used for
`rustup component add clippy` and inside the two `docker build`s (npm, Go
modules, crates.io, Debian, PyPI, yt-dlp, as the Dockerfiles say), nothing
else.

What the branch changes in the server:
1. a reset connection's error names both ends (section 4);
2. `no such host` names the resolver's server, names Go refuses before
   asking one are refused the same way, and a lookup that failed is `server
   misbehaving`, not `no such host` (section 4);
3. **directories and files get Go's permission bits** (section 5).

`Dockerfile.rust` needed no change: it built as it was.

The commands are in `crates/server/tools/linux-run/`: `setup.sh` (source,
build container, images, PostgreSQL), `build.sh` (build, tests, clippy),
`image.sh` (an image as it ships), `debugtest.sh`, and the negative controls
`negctl.sh`, `negctl-lookup.sh` and `negctl-modes.sh`.

**Second settlement round** (after the verifier's review of 6f85351d):
commits 9ff01371 and later. What it ran again is said where it applies; the
images, `shutdown-linux`, `mime`, `tz` and `signal` were not run again. It
used no network: the build container ran with `--network none`, so clippy
was not run on Linux for its changes (they are `cfg!(unix)`, which clippy on
Windows also checks), and both servers ran in the local image
`hichat-primary-qa:20261024-fatal-logging`, the harness's default, because
the two images of section 2 had been removed.

## 1. Build, tests and clippy on Linux

Container from `rust:1.99.1-bookworm`, the host's cargo registry copied into
a volume, `rustup component add clippy`, then disconnected from the network.
The source is a `git archive` of HEAD with LF endings, as CI has it.

| Command (crates/server, `--locked --offline`) | 8bd70514 | this branch |
|---|---|---|
| `cargo build --release` | clean | clean |
| `cargo test --release` | 500 passed, 2 ignored | 510 passed, 2 ignored (second round) |
| `cargo clippy --release --all-targets -- -D warnings` | not run | clean, no finding in `cfg(unix)` code |
| `cargo test` (debug, as CI runs it) | not run | 507 passed, 2 ignored |

The clippy and debug rows are the first round's. Windows (`--offline`,
second round): build and clippy clean, 502 passed, 2 ignored, `cargo fmt`
applied.

Every `cfg(unix)` test passes on Linux, among them
`shutdown::tests::both_unix_signals_are_received`, the `localtime` zone
tests, the `exit_text` signal names, `look_path` and `os_text`.

## 2. The image, built and run

`docker build -f Dockerfile.rust -t hichat-w13-linux:test` and `docker build
-f Dockerfile -t hichat-w13-linux:go`, both from the same `git archive`
directory, both without `--pull` and without secrets. Both succeeded at the
first try, so all four stages of `Dockerfile.rust` ran as written, with its
checks (package floors, yt-dlp checksum, tool versions, the libopus encode,
`hichat-pgprobe --build-preflight`, which skips without secrets).

`image.sh` runs each as it ships: its own `CMD`, port 7860 and
`HEALTHCHECK`, with only the database URL, secrets and empty LiveKit
settings given.

| | Rust | Go |
|---|---|---|
| Health status | healthy at the first check, 6 s | the same |
| `/api/health` | 200, `status ok`, `database true`, same fields in the same order | the same |
| `/` and its first script (367,779 bytes) | same bytes, `Content-Type` and `Cache-Control` | the same |
| `docker stop` | exit 0, `server stopped gracefully` | the same |
| Image config (`.Config`: ENV, CMD, HEALTHCHECK, ports) | equal | equal |
| Size, `docker image ls` DISK USAGE | **1.58 GB** (1,577,400,175 bytes) | **1.65 GB** (1,653,985,290) |
| Size, CONTENT SIZE (compressed) | 440 MB | 458 MB |
| `/app/hichat-server` with the client embedded | 97.0 MB | 126.2 MB |

The rest of the two images is the same: Debian 85 MB, deno 96 MB, apt, pip
and yt-dlp 682 MB, the helper programs 66 MB. Each server binary counts
twice, because `chown -R /app` copies it into another layer (as in
`./Dockerfile`).

Not covered: arm64; a build with the Hugging Face secrets mounted (the
preflight against a real database); a real LiveKit, music or backup run in
the image.

## The run environment (sections 3 to 5)

- **The servers** are `/app/hichat-server` copied out of each image, so Go
  is 1.27.5 with `CGO_ENABLED=1`, as production builds it, and each runs in
  its own image (`LINUX_IMAGE`). The first round used Go 1.27.4 with
  `CGO_ENABLED=0`; every script below was run again with these binaries.
- **PostgreSQL:** `hichat-w13-linux-pg`, from the fixture image (18.6), data
  on tmpfs, verify-full mutual TLS with the shared test certificates copied
  into a volume. `--dns 127.0.0.1`, so nothing outside answers a lookup.
- **Network:** the servers share the PostgreSQL container's namespace,
  because the server certificate names 127.0.0.1 only. Host requests come
  through Docker Desktop's port forwarder; that is why `TRUSTED_PROXIES` is
  set, and why connection-level facts are observed inside the namespace.
- **The harness:** `contract/parity/linux-docker.mjs`, the docker
  counterpart of `harness.mjs`, with `signal()` and `exec()`.

## 3. Stopping on Linux: `contract/parity/shutdown-linux.mjs`

| Scenario | What happens |
|---|---|
| `term` | `docker stop -t 60` (SIGTERM), four WebSocket clients (two in voice on a fake LiveKit, one just gone), a paused music queue, a login whose body arrives 1 s after the signal |
| `int` | the same with `docker kill -s INT` |
| `second` | `docker stop`, then INT and a second TERM during the drain |
| `deadline` | a request that never completes |
| `sockets` | `tools/linux-stop-probe.mjs`, a node process **inside the namespace**, holding the connections of a drain, of the five second bound, and one that never sent a byte |
| `window` | the voice activity write held on a locked row: the server still serves between the signal and the drain |
| `windowTimeout` | the same write held past its own five seconds |
| `archive` | a 480 MB data export being built when the signal comes, and the next start |
| `collector` | a metrics collection hanging on a proxy that never answers |

**Identical** in every field but the complete log stream (each server alone,
port 9940, nothing else running in Docker). Among them:
- exit code 0 in all scenarios; the time to exit in the same band;
- the stop's records in the same order;
- the presence rows (left `online`), the music row (untouched), every
  table's row count, the export job (`failed`, `archive_failed`, no
  reservation left, not picked up again), the app_logs rows;
- the four `RemoveParticipant` calls;
- both later signals ignored;
- seen by the probe: a new connect during the drain gets `ECONNREFUSED`; a
  keep-alive connection, a connection that never sent a byte and one with
  half a request line (both over five seconds old) get FIN at about 0.1 s;
  WebSocket clients get FIN at about 0.1 s with no close frame; the request
  in flight gets `401` with `Connection: close`, then FIN; a request past
  the bound gets FIN at 5.1 s and no answer; a young silent connection is
  closed when it is five seconds old. No RST anywhere, on either server.

Raw times to exit (ms, signal sent to container gone):

| Server | term | int | second | deadline | drain | deadline (probe) | fresh | window | windowTimeout | archive | collector |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Go | 1938 | 1961 | 2470 | 5328 | 2987 | 5381 | 2464 | 1587 | 3997 | 549 | 323 |
| Rust | 1950 | 1951 | 2478 | 5289 | 2988 | 5286 | 2387 | 1534 | 3816 | 990 | 310 |

They include what the script waits before it completes a body or releases
the lock.

**The complete stream differs** (another group's work; only listed here). It
is not a Linux difference. Go only: `structured logging initialised`,
`yt-dlp version detected`, `ffmpeg version detected`, `foreign key
enforcement enabled`, i18n `loaded translation keys`, `CORS allowed origins
configured`, `server listening`, one `http request` per request, `ws.hub
client connected`, `user connected with status from pref_status`, `voice user
joined voice channel`, `ws.hub user fully disconnected`. Rust only: `music
bot dependency found`, `listening on http://...`. Layout and component differ
for the PostgreSQL and the e-mail line. With the image's defaults Go writes
JSON records, Rust `LEVEL component message` text.

## 4. Linux-only texts: `contract/parity/linux-texts.mjs`

### errno, through the failed diagnostics e-mail's app_logs row

| Case | Go (Linux) | Rust before | Rust now |
|---|---|---|---|
| refused (`127.0.0.1:<closed>`) | `dial tcp 127.0.0.1:P: connect: connection refused` | same | same |
| no route (`172.17.255.250`, an unused bridge address) | `dial tcp 172.17.255.250:80: connect: no route to host` | same | same |
| reset by peer (a fake that reads, then sends RST) | `read tcp 127.0.0.1:E->127.0.0.1:P: read: connection reset by peer` | `read: connection reset by peer` | **same as Go** |
| NXDOMAIN (a fake resolver at 127.0.0.1:53) | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: no such host` | `dial tcp: lookup nosuch.hichat.test: no such host` | **same as Go** |
| no resolver listening | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: read udp 127.0.0.1:E->127.0.0.1:53: read: connection refused` | `dial tcp: lookup nosuch.hichat.test: no such host` | `dial tcp: lookup nosuch.hichat.test on 127.0.0.1:53: server misbehaving` (**differs**) |
| the resolver answers SERVFAIL, REFUSED or NOTIMP | `dial tcp: lookup servfail.hichat.test on 127.0.0.1:53: server misbehaving` | `dial tcp: lookup servfail.hichat.test: no such host` | **same as Go** |
| two resolvers, both answer SERVFAIL | `... on 127.0.0.2:53: server misbehaving` (the last) | `...: no such host` | **same as Go** |
| two resolvers, NXDOMAIN | `... on 127.0.0.1:53: no such host` (the first) | `...: no such host` | **same as Go** |
| the resolver answers without an address (NOERROR) | `... on 127.0.0.1:53: no such host` | `...: no such host` | **same as Go** |
| the resolver answers FORMERR | `... on 127.0.0.1:53: server misbehaving` | `...: no such host` | `... on 127.0.0.1:53: no such host` (**differs**) |

The "Rust before" cells of the last five rows follow from the code; the
binary run as "before" for them was the first round's, which prints ` on
127.0.0.1:53` as well.

Also, the link preview of `https://nosuch-preview.hichat.test/x`: both
answer 502 `PREVIEW_UPSTREAM`, and both write the `server error` app_logs
row with `err: "PREVIEW_UPSTREAM: DNS lookup failed: lookup
nosuch-preview.hichat.test on 127.0.0.1:53: no such host"`. The base build
wrote it without ` on 127.0.0.1:53`. With SERVFAIL both now write `lookup
servfail.preview.hichat.test on 127.0.0.1:53: server misbehaving`.

Of the 19 cases this build differs from Go in 2: the resolver that does not
answer, and FORMERR.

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
`no_such_host` and `nameservers`, used by `default_dial`; the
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
  - unit test `nameservers_follow_dns_read_config`, with cases from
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
- cgo: production builds Go with `CGO_ENABLED=1` (`./Dockerfile:81`). Go
  still picks its own resolver for `hosts: files dns` and a resolv.conf it
  understands (`net/conf.go:232` hostLookupOrder), and the image's cgo binary
  prints the same texts as the `CGO_ENABLED=0` build of the first round.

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

**Fixed after the second review: a failed lookup is not a missing name**
(`src/gohttp/transport.rs` `lookup_host`, `lookup_failed`,
`server_misbehaving`, `system_nameservers`).
- An earlier version of this note said getaddrinfo cannot tell the two
  apart, and that the unanswered resolver was the only errno difference.
  Both were wrong. With SERVFAIL Go prints `server misbehaving` and Rust
  printed `no such host`, because `lookup_host` threw the getaddrinfo error
  away.
- Go: `checkHeader` (`net/dnsclient_unix.go:222-252`) turns every code but
  success and NXDOMAIN into `server misbehaving` (`:46`, `:53`).
  `tryOneName` (`:297-352`) then goes on to the next server and keeps the
  last error, so the text names the **last** server. NXDOMAIN and an empty
  answer end the lookup at the server that sent them. Three servers at most
  (`net/dnsconfig_unix.go`, `len(conf.servers) < 3`).
- glibc in `debian:bookworm-slim`, asked against the same fake resolver:

  | Answer | getaddrinfo |
  |---|---|
  | NXDOMAIN | EAI_NONAME |
  | NOERROR, no address | EAI_NODATA |
  | SERVFAIL, NOTIMP, REFUSED | EAI_AGAIN |
  | FORMERR | EAI_NONAME |
  | none (nothing listening) | EAI_AGAIN |

- Rust's std keeps no code, only `gai_strerror`'s text, so `lookup_failed`
  compares the text (glibc's; the server never calls setlocale). EAI_AGAIN
  is `server misbehaving` with the last server. EAI_FAIL is read the same
  way; no answer tried here produced it.
- Checks:
  - `linux-texts.mjs errno`, eight new cases and a second fake resolver on
    127.0.0.2. The first round's binary differs from Go in six of them
    (servfail, refused, notimp, formerr, two resolvers with servfail, the
    link preview with servfail); this build differs in formerr only;
  - unit tests `a_failed_lookup_is_not_a_missing_name` (std's text for each
    code) and `nameservers_follow_dns_read_config` (new: more than one
    server, three at most).

Not fixed:
- **A resolver that does not answer.** Go's own DNS client reports the UDP
  exchange's error, including the ephemeral source port. `getaddrinfo`
  gives EAI_AGAIN for this as for SERVFAIL, so Rust says `server
  misbehaving`. Matching this needs a DNS client in the crate.
- **A FORMERR answer.** Go: `server misbehaving`; glibc reports EAI_NONAME,
  as for NXDOMAIN, so Rust says `no such host`.
- **Several servers that answer differently**, for example SERVFAIL from
  the first and NXDOMAIN from the second: Go names the one that ended the
  lookup, Rust the first for `no such host` and the last for `server
  misbehaving`. Read in the code, not run.
- **`options rotate`** in resolv.conf moves Go to the next server from
  query to query. Rust does not follow that.
- **Windows.** Go prints `getaddrinfow: <system text>` for a failure other
  than a missing name (`net/lookup_windows.go:31-37`); Rust says `no such
  host` there, before and after this branch. Read, not run.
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

All of section 4 was run again with the two images' binaries (Go 1.27.5,
`CGO_ENABLED=1`), with the results above.

## 5. File modes: `linux-texts.mjs modes`

Found by looking into the running images: Go's `/data/exports` was
`drwx------` and `/data/uploads` `drwxr-x---`, Rust's were both
`drwxr-xr-x`. Rust used std's defaults (0777 and 0666 less the umask) at
every place but the multipart temp files and the backup directory, so any
other local account could read export archives, avatars and DM files.

| Made by | Go | Rust before | Rust now |
|---|---|---|---|
| upload directory (`main.go:156`) and its `soundboard`, `entrance`, `emojis`, `stickers`, `badges` (`services/soundboard_service.go:152`, `entrance_service.go:114,179`, `emoji_service.go:114`, `sticker_service.go:105`, `handlers/badge.go:244`) | 0750 | 0755 | 0750 |
| export directory (`repository/sqlite_data_export_archive.go:149-163`), also one that was there before (chmod) | 0700 | 0755 | 0700 |
| export archive (`:239`, os.CreateTemp) | 0600 | 0644 | 0600 |
| avatar, banner, wallpaper, server icon (`handlers/avatar.go:463`) | 0600 | 0644 | 0600 |
| emoji, sticker, badge (`services/expression_files.go:41`, `handlers/badge.go:269`, os.CreateTemp, then rename) | 0600 | 0644 | 0600 |
| staged DM file (`services/dm_upload_service.go:110`) | 0600 | 0644 | 0600 |
| channel, group, feedback, report, soundboard, entrance files (os.Create) | 0644 | 0644 | 0644 |

The code is `src/gofs.rs` (`mkdir_all`, `private_file`, `write_private`),
used by `uploads/{mod,avatar,expressions}.rs`, `admin/badge_icon.rs`,
`media/{mod,entrance}.rs`, `dms/uploads.rs` and `export/archive.rs`. On
Windows the modes do nothing, in Go as here.

The three handlers that make their directory per request (badge icon,
entrance sound, emoji and sticker) call `mkdir_all_async`, which runs on the
blocking pool: the first version of this fix had put a blocking call where
`tokio::fs` was. The result is the same. Checks (both fail with the direct
call put back): `gofs::tests::a_handlers_mkdir_runs_on_the_blocking_pool`,
with the pool's only thread taken, and
`upload_handlers_do_not_make_directories_on_the_worker`, which reads the
three sources. Everything else that uses `gofs` in a request already ran on
the blocking pool or at startup, except `export/archive.rs`, which was
synchronous before the branch.

Files an earlier Rust run made keep their modes, except the export
directory. Go does not repair them either.

Checks:
- `linux-texts.mjs modes`: the tree's modes after a start, after a start
  with an export directory of 0755, and after one upload of each kind (all
  but report and group files) and an export. Go and this build are
  identical; the build before the fix differs in every directory and in
  seven of the eleven files.
- `cfg(unix)` unit tests: `gofs::tests::modes_are_gos`,
  `uploads::avatar::tests::an_avatar_is_its_owners_file_only`, and mode
  assertions in `publish_file_renames_into_place`,
  `staged_write_reports_a_file_it_cannot_create` and
  `storage_must_be_separate`. Negative control `negctl-modes.sh` (the mode
  calls taken out): the first four FAIL. `storage_must_be_separate` still
  passes there, because the chmod alone gives 0700.

## Parity scripts run (Go and Rust, each alone)

Linux (Go 1.27.5 cgo and Rust, each from and in its own image):

| Script | Result |
|---|---|
| `shutdown-linux.mjs` (9 scenarios) | identical except the log stream |
| `linux-texts.mjs errno` (19 cases, second round) | 2 differences: the resolver that does not answer, and FORMERR |
| `linux-texts.mjs tz` | identical |
| `linux-texts.mjs mime` (4114 names, twice) | identical |
| `linux-texts.mjs signal` | identical (both servers at once, ports 9945 and 9955; nothing in it is timed) |
| `linux-texts.mjs modes` (second round) | identical |

Windows (`hichat-go.exe` on 9962, this branch's release build on 9972):

| Script | Result |
|---|---|
| `uploads-avatar`, `uploads-expressions`, `media-uploads`, `multipart-sends`, `uploads-serve`, `uploads-cleanup`, `uploads-cleanup-bound` | identical |
| `admin-delete`, `admin-badges-users`, `dms`, `export`, `export-bound`, `startup` | identical |
| `diagnostics`, `email`, `verification-provider` (dummy RESEND_*, HTTPS_PROXY at a closed port) | identical |
| `groups`, `messages-extras` | identical. In the first batch the Rust run of each ended in `fetch failed` part way; the script does not record why. Rerun alone: identical, and three more Rust runs of each gave the same output. Windows logged no crash of the server at that time (Application log, events 1000 and 1001). The cause was not found. |
| `shutdown` | identical. A run while a Linux build loaded the machine had one line more from Go, after its last one: `expired data export cleanup failed` with `sql: database is closed`. |
| `outbound` | 3 lines: Go offers ALPN `h2` (w9-outbound.md). A run under the same load also differed in the text and the time of one 65 s timeout. |
| `forms` | 8 lines, all inside its `knownDifferences` |

Second round, on Windows (same ports, each server alone):
`uploads-expressions`, `media-uploads`, `admin-badges-users`,
`admin-delete`, `messages-extras`, `diagnostics`, `email`, `hub-rest` and
`verification-provider` are identical. `outbound`: the 3 `h2` lines. Its
first run also differed in the text of the one minute timeout: that time Go
wrote `context deadline exceeded` without `(Client.Timeout exceeded while
awaiting headers)`; Rust's text was the usual one. Rerun, both were the
usual one. The other scripts of the table were not run again. After these
runs only a source comment and this note changed.

## Not run

- The log stream's records: another group's work.
- `setup.sh` end to end as committed: its steps were run one by one.
- arm64, the secrets preflight, and real LiveKit, music and backups in the
  image (section 2).
- `services/report_upload_service.go` and group files in the `modes` case:
  both sides use the os.Create default there, read in the code.
- The CheckRedirect lookup of a non-ASCII host, end to end: a redirect needs
  a public origin.

## Leftovers

My containers, volumes and both image tags are removed. The BuildKit cache
of the two builds stays (no prune: the cache is shared with other work), and
so do the base images the lead pulled. Scratch files are in
`$SP/w13-linux-image/` (build logs, both server binaries, JSON outputs) and,
from the earlier rounds, `$SP/w13-linux-run/` and
`$SP/w13-linux-run-settle/`; the second round's are in
`$SP/w13-linux-settle2/`. No secrets: the test certificates were only in
a volume, which is removed.
