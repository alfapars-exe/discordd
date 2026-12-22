# w8-frontend: the web client, the invite page for crawlers, pprof

Branch `server/w8-frontend`, from 95968634.

## What was ported

| Go | Rust |
|---|---|
| `main.go:386-440` finalHandler: which requests go to the API mux and which to the client | `src/frontend.rs` `handles`, called from `web.rs` `dispatch` |
| `bootstrap.go:49-65` initFrontendFS, `main.go:391-398` the rewritten index | `src/frontend.rs` `Frontend::from_env`, `load`, `rewrite_index` |
| `routes_static.go:192-246` setStaticCacheHeaders, serveFrontend | `src/frontend.rs` `static_cache`, `serve_frontend` |
| `http.FileServer(http.FS(embed))` (net/http `fs.go`, Go 1.27.5) | `src/frontend.rs` `file_server`, `local_redirect`, `dir_list`; file bodies through `src/servecontent.rs` |
| `invite_og.go` isCrawler, serveInviteOG | `src/frontend.rs` `is_crawler`, `invite_code`, `invite_page`, `invite_og` |
| `pprof_debug.go` registerPprofRoutes | `src/pprof.rs` |
| net/http's own 400 for a malformed path escape; `http.StatusText` | `src/nethttp.rs` |

### Where the client comes from

Go embeds the client at compile time (`server/static/static.go`,
`//go:embed all:dist`). Rust cannot embed a directory without a new crate, so
the client is a directory named by **`HICHAT_FRONTEND_DIR`**, read once at
startup. Unset or empty means no client, as in a Go binary built with an empty
`dist`; so does a directory without a non-empty `index.html` (Go's
`hasFrontend`). A deployment that copies `client/dist` to `server/static/dist`
before `go build` points this variable at `client/dist` instead.

The directory is read into the shape of Go's `embed.FS`, so the same build
gives the same answers:

- the set of names is fixed at startup and matched exactly, case-sensitively
  (also on Windows, where the file system would not care);
- what `all:dist` leaves out is left out: `.git`, `.hg`, `.svn`, `.bzr`,
  directories holding a `go.mod`, directories whose name
  `module.CheckFilePath` refuses, anything that is not a regular file, and
  directories with nothing embeddable in them. Such paths are client
  navigation (the index), as in Go;
- there is no modification time (embed's is the zero time): no
  `Last-Modified`, `If-Modified-Since` and `If-Unmodified-Since` never apply,
  an `If-Range` date drops the range. There is no `ETag` and no precompressed
  variant in Go, so none here.

### Behaviour kept, as measured on Go

- `/` is `index.html` as built; any other path that is not a file or directory
  of the build gets the index with every `"./` turned into `"/`,
  `text/html; charset=utf-8`, `Cache-Control: no-cache`, for any method.
- `assets/` is `public, max-age=31536000, immutable`, everything else
  `no-cache`; a missing path under `assets/` is 404 with `no-store`.
- A path that is not `fs.ValidPath`, not `filepath.IsLocal` (on Windows: a
  colon, a reserved device name, asked of `ntdll!RtlIsDosDeviceName_U` as Go
  1.27 does), or holds a backslash or NUL is 404 with `no-store`.
- FileServer's 301s (`/index.html` to `./`, a directory without its slash, a
  file with one), its 404 with the cache header kept when the request path has
  an escaped slash (`localRedirect`), `index.html` standing in for its
  directory, the directory listing, and no look at the method.
- net/http's write buffering: an answer the handler writes without a length
  has `Content-Length` up to 2048 bytes and is chunked above, with Go's chunk
  boundaries; a HEAD has the length only when it fits (`go_writes`). This is
  why the index fallback and the invite page are chunked or not as in Go.
- The invite page: the ten crawler names in the lower-cased first
  `User-Agent`, `^/invite/([a-f0-9]{16})$` on the decoded path, the lookup of
  `servers::invites` (no row is written, `uses` does not move), Go's write
  sequence and `html.EscapeString`, `APP_URL` as the prefix, the logo when
  there is no icon, the fixed page for any lookup failure. Always 200.
- These answers have the security headers and `X-Request-Id`, and no CORS
  headers (`Vary: Origin` appears only on mux paths).
- Content types come from `landing::type_by_extension`, the port of
  `mime.TypeByExtension` the landing page already uses (Go's built-in table
  plus the system's: the Windows registry, or the `mime.types` files
  elsewhere), then from sniffing the first 512 bytes. Like Go's, the answer
  for a rare extension depends on the machine (`.gz` is `application/x-gzip`
  on the Windows machine both servers were measured on).

### pprof

With `HICHAT_PPROF` unset (anything but exactly `1`) nothing is registered:
`/debug/...` is client navigation with a client and the mux's 404 without.
Identical to Go.

With `HICHAT_PPROF=1` the eleven registrations are on the mux behind the auth
and platform-admin gates, and `/debug/` goes to the mux: 401 without a session,
403 for a user who is not a platform admin, 405 with `Allow`, the mux's 307s,
CORS as on any API route, the boot warning with Go's text (stderr and its
`app_logs` row). All identical to Go.

What a platform admin gets differs, and has to. net/http/pprof serves the Go
runtime's own data: heap and allocation samples of the Go allocator, goroutine
stacks, the Go scheduler's block and mutex events, thread creation, a CPU
profile and an execution trace in Go's formats, a symbol table of the Go
binary. This process has no Go runtime. Fabricating a profile in Go's format
would hand an operator numbers that describe nothing, so:

- `GET /debug/pprof/cmdline` answers as Go does (the process arguments joined
  by NUL, `text/plain; charset=utf-8`, `nosniff`);
- a profile name Go does not know (`/debug/pprof/nope`, `/debug/pprof/heap/x`)
  gets Go's `404 Unknown profile` with `X-Go-Pprof: 1`, byte for byte;
- the index, `heap`, `goroutine`, `allocs`, `block`, `mutex`, `threadcreate`,
  `profile`, `trace` and `symbol` answer **501** with
  `{"error":"not available in the Rust server: ... is Go runtime tooling (net/http/pprof) and this process has no Go runtime to profile"}`;
- one more line is printed at boot next to Go's warning (stderr only, no
  `app_logs` row): `WARN boot pprof: Go runtime profiles do not exist in the Rust server; /debug/pprof/cmdline answers, the profile routes answer 501`.

Profiling the Rust server is a different tool (an external sampler such as
`perf`), not something these routes can stand in for.

## How it was verified

`contract/parity/frontend.mjs <exe> <port> [big|small|none]`, over the fixed
client build that `contract/parity/frontend-fixture.mjs` writes (35 files:
hashed assets of 150 000 and 70 000 bytes, a file without an extension, names
with spaces, `#`, `%25`, brackets and non-ASCII letters, upper-case names, a
directory with and without `index.html`, `debug/`, `invite/` and `apix/`
files, plus everything `go:embed` leaves out). `big` has an index above the
2048-byte buffer, `small` one below it.

What the Go test binary serves: the shared reference binary has no client
(`server/static/dist` holds only `.gitkeep`), so it is API-only. For the
comparison two Go binaries were built from 95968634, offline, with the fixture
in `server/static/dist`:

```
node contract/parity/frontend-fixture.mjs server/static/dist big      # or small
(cd server && GOFLAGS=-mod=mod GOPROXY=off go build -o <out>/hichat-go-frontend.exe .)
git clean -fdxq server/static/dist
```

The Rust server got the same files through `HICHAT_FRONTEND_DIR`. The script
talks over a raw socket, so the request line goes out as written and the
framing is compared (status line, every header but `Date`, `Content-Length`
against the bytes, each chunk's size, HEAD).

| Run | Go | Result |
|---|---|---|
| `big` | Go built with the big fixture | identical except the two items below |
| `small` | Go built with the small fixture | identical except the two items below |
| `none` | the shared reference binary, Rust without `HICHAT_FRONTEND_DIR` | identical except the two items below |

Each run is about 1000 requests: 176 paths (files, directories, redirects,
embed-excluded names, navigation, missing assets, traversal, dot and encoded
forms, Windows device names, malformed escapes, the API prefixes and their
encoded forms), 125 method cases (HEAD, POST with bodies, PUT, PATCH, DELETE,
OPTIONS, TRACE, an unknown method), CORS and request-id cases, 450 conditional
and Range cases over ten targets, 142 invite cases (crawler and browser
agents, valid, expired, exhausted, ghost-server and malformed codes, names
that need escaping, three `APP_URL` values) with the invite rows and log rows
after them, and 83 pprof cases with the variable set, plus the boot record.

Unit tests (`cargo test --release --offline`, 261 pass): the embed name rules,
the tree walk and its exclusions, the index rewrite, path validity and
locality, the escaped-slash rule, the 2048-byte buffer and its chunk
boundaries, crawler detection (including `strings.ToLower` on U+0130 and
U+212A and a non-UTF-8 agent), the invite path, the invite page text, serving
over a temporary tree (cache headers, redirects, listing, HEAD, Range, a file
removed after startup), the pprof route table against the mux, the malformed
escape rule and the status texts.

Existing scripts re-run on both servers after the change: `landing`, `ranges`,
`invites`, `startup`, `uploads-serve`, `gate-body`, `applog-http`,
`server-join`, `ws`, `lifecycle` identical; `path-ids` shows only its known
two cooldown lines ("31 second(s)" against "30").

## Found on the way, fixed for the whole server

The script reads the wire, which showed three things that are not specific to
the client:

- **Malformed path escape.** net/http refuses `/%zz`, `/a%2`, `/api/%` before
  any handler: `400 Bad Request`, `Connection: close`, no security headers, no
  request id. Rust routed them (mux 404, or the client's index). `web.rs`
  `entry` now refuses them the same way (`nethttp::refuse`). A malformed escape
  in the query is not refused, in either server.
- **Status text.** Go writes `416 Requested Range Not Satisfiable`,
  `413 Request Entity Too Large`, `414 Request URI Too Long`; hyper wrote the
  newer names. `nethttp::status_text` sets Go's text on every response.
  `hyper` is named in `Cargo.toml` for `hyper::ext::ReasonPhrase`; it was
  already in the lock file through axum, so there is no new crate.
- **HEAD on a mux redirect.** Go answers a HEAD that the mux redirects (307)
  without `Content-Length`; Rust sent `Content-Length: 0`
  (`goresp::redirect_307`).

Also `landing.rs` `is_reserved_name` now follows Go 1.27: a device name with an
extension or a trailing space is reserved only if Windows says so
(`RtlIsDosDeviceName_U`), so `nul.txt` is an ordinary name on Windows 11, as
measured on Go.

## What still differs, and why

1. **Admin pprof answers** (section `pprofAdmin` of the script): 501 instead of
   Go runtime profiles, for the reason above. `profile` and `trace` are not
   requested by the script (Go samples for 30 s and 1 s); Rust answers 501.
2. **Framing of the 400 for a malformed path escape.** Go writes it raw with no
   `Content-Length` and no `Date`, and the body runs to the close. hyper frames
   every response, so Rust's has `Content-Length: 15` and `Date`. Status,
   `Content-Type`, `Connection: close` and body are the same.
3. **Embedded against read at startup.** Not visible for a given build, but:
   - a `HICHAT_FRONTEND_DIR` that cannot be read stops the server at boot
     (`failed to access embedded frontend: ...`); a Go binary cannot be in that
     state;
   - file bytes are read from disk on each request. A file removed after
     startup answers 404 without the cache header (FileServer's own error
     path), a file replaced answers its new bytes. A new build needs a
     restart, as a new Go binary does;
   - a file whose name `go:embed` refuses fails the Go build. Rust leaves it
     out and logs `frontend files with names go:embed refuses were left out`
     (warn, component `boot`, with the names);
   - `unicode.IsLetter` is approximated by `char::is_alphabetic` for non-ASCII
     names (it also accepts letter-like marks and numerals).
4. **Boot lines.** The two INFO lines of initFrontendFS are printed with Go's
   messages; the "detected" one carries `dir=` and `files=` in addition, and
   the pprof note above is an extra line. Neither is an `app_logs` record.

## Shared files touched

- `crates/server/src/web.rs`: a `frontend` field in `App` and `Domains`; the
  pprof routes appended to the mux table when enabled and resolved in `route`;
  the `frontend::handles` / `frontend::serve` call in `dispatch`; the two
  `nethttp` calls in `entry`.
- `crates/server/src/main.rs`: `mod frontend; mod nethttp; mod pprof;`, the
  boot block that builds `Frontend`, one field in the `Domains` literal.
- `crates/server/src/handlers/mod.rs`: one `crate::pprof::register(&mut map);`.
- `crates/server/src/goresp.rs`: `redirect_307` for HEAD.
- `crates/server/src/landing.rs`: `is_reserved_name` (Go 1.27) and
  `pub(crate)` on five helpers.
- `crates/server/Cargo.toml`, `Cargo.lock`: `hyper` named as a direct
  dependency (one line each).

## Open differences that can be removed from PARITY.md

Under "Go features with no Rust counterpart":

```
- **The embedded web client** (`serveFrontend`), the invite page for
  crawlers (`serveInviteOG`) and the `/debug/` pprof routes
  (`HICHAT_PPROF=1`). (`files.md`)
```

and in `parity-notes/files.md`, the sentence it points to:

```
  - Go's third FileServer, the embedded SPA in `serveFrontend`, has no Rust counterpart.
```

What replaces them is item 1 above (a platform admin's pprof profiles answer
501) and the `HICHAT_FRONTEND_DIR` setting.
