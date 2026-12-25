# w8-frontend: the web client, the invite page for crawlers, pprof

Branch `server/w8-frontend`, from 95968634; review fixes on
`server/w10-frontend`, from bbe653af (marked "w10" below).

## What was ported

| Go | Rust |
|---|---|
| `main.go:386-440` finalHandler: which requests go to the API mux and which to the client | `src/frontend.rs` `handles`, called from `web.rs` `dispatch` |
| `bootstrap.go:49-65` initFrontendFS, `main.go:391-398` the rewritten index | `src/frontend.rs` `Frontend::from_env`, `load`, `load_embedded`, `rewrite_index` |
| `server/static/static.go` `//go:embed all:dist` | `build.rs` `frontend`, `src/frontend_tree.rs` (the walk both use) |
| `routes_static.go:192-246` setStaticCacheHeaders, serveFrontend | `src/frontend.rs` `static_cache`, `serve_frontend` |
| `http.FileServer(http.FS(embed))` (net/http `fs.go`, Go 1.27.5) | `src/frontend.rs` `file_server`, `local_redirect`, `dir_list`; file bodies through `src/servecontent.rs` |
| `invite_og.go` isCrawler, serveInviteOG | `src/frontend.rs` `is_crawler`, `invite_code`, `invite_page`, `invite_og` |
| `pprof_debug.go` registerPprofRoutes | `src/pprof.rs` |
| net/http's own 400 for a malformed path escape; `http.StatusText`; `OPTIONS *` (globalOptionsHandler); `Connection: close` after a refused CONNECT | `src/nethttp.rs` |
| net/http's answer to an accepted CONNECT (no length, the body raw until the close) | `src/frontend.rs` `connect_answer`, `tunnel_body` |

### Where the client comes from

Go embeds the client at compile time (`server/static/static.go`,
`//go:embed all:dist`). Rust has two sources (w10):

1. **`HICHAT_EMBED_FRONTEND_DIR` at build time.** `build.rs` (std only, no new
   crate) walks the named client build directory and writes one
   `include_bytes!` per file into the binary, which is what `go:embed` does.
   The bytes are served from memory. A relative path is taken from
   `crates/server`. The build stops where `go build` stops: the directory
   cannot be read, a file has a name `go:embed` refuses
   (`cannot embed file <name>: invalid name`), or nothing in it can be embedded
   (`cannot embed directory: contains no embeddable files`). Without the
   variable (or with it empty) nothing is embedded; that is how CI and the
   tests build, and the binary still builds with no client directory anywhere.
2. **`HICHAT_FRONTEND_DIR` at run time.** A directory read once at startup. It
   takes the place of an embedded client when both exist. The file bytes are
   read from disk on each request.

With neither, or without a non-empty `index.html` (Go's `hasFrontend`), there
is no client and every request goes to the API mux, as in a Go binary built
with an empty `dist`.

#### What a Rust image has to do

Nothing in `Dockerfile` or `deploy/` was changed. The Go image does this
(`Dockerfile`): stage `frontend` builds `/app/client/dist`; stage `backend`
copies it to `./server/static/dist` and runs `go build`, which embeds it. A
Rust image needs the equivalent of those two lines, one of:

- **Embedded, as Go (recommended):** in the stage that builds the server, copy
  the client build in and name it for the build,

  ```
  COPY --from=frontend /app/client/dist /app/client/dist
  ENV HICHAT_EMBED_FRONTEND_DIR=/app/client/dist
  RUN cargo build --release --locked        # in /app/crates/server
  ```

  The final image then needs only the binary, and no run-time variable. The
  variable must be set for the `cargo build` that produces the shipped binary
  (a cached build without it has no client; cargo rebuilds when the variable
  or a file under the directory changes).
- **A directory beside the binary:** copy `client/dist` into the final image
  and set `HICHAT_FRONTEND_DIR` to it at run time.

A Rust image that does neither serves no web client, no invite page for
crawlers and no SPA fallback: every path outside the API is the mux's 404.
The boot log says which case holds: `embedded frontend detected, SPA serving
enabled source=binary files=N`, `... dir=<path> files=N`, or
`no embedded frontend, running in API-only mode`.

Either source is held in the shape of Go's `embed.FS`, through the same walk
(`src/frontend_tree.rs`, compiled into both `build.rs` and the server) and the
same tree builder, so the same build gives the same answers either way:

- the set of names is fixed (at build time, or at startup) and matched
  exactly, case-sensitively (also on Windows, where the file system would not
  care);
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
- A lookup that fails on the database gives the fixed page and nothing else:
  no line on stderr and no `app_logs` row, as Go's serveInviteOG drops the
  error (`invite_og.go:43-45`). The crawler path uses
  `servers::invites::invite_preview_unlogged` (w10); the API route
  `GET /api/invites/{code}/preview` keeps its error line and its
  `HTTP_INTERNAL` row, as in Go.
- These answers have the security headers and `X-Request-Id`, and no CORS
  headers (`Vary: Origin` appears only on mux paths).
- Content types come from `landing::type_by_extension`, the port of
  `mime.TypeByExtension` the landing page already uses (Go's built-in table
  plus the system's: the Windows registry, or the `mime.types` files
  elsewhere), then from sniffing the first 512 bytes. Like Go's, the answer
  for a rare extension depends on the machine (`.gz` is `application/x-gzip`
  on the Windows machine both servers were measured on).

### Request targets that are not a path (w10)

Measured on Go with a raw socket, then matched:

- **`OPTIONS *`** never reaches a handler in Go (`server.go:3436`,
  globalOptionsHandler): `200`, `Content-Length: 0`, nothing else: no security
  headers, no request id, no CORS, no log record, with or without a client.
  A body is read up to 4 KiB; a longer one closes the connection
  (`Connection: close`). `nethttp::refuse`, which `web.rs` `entry` already
  calls first, answers it the same way. Before, Rust served the client's index
  (or the mux's 307 without a client). `OPTIONS /*`, `OPTIONS /` and a `*` with
  another method are not this case and go on as before.
- **The empty path.** `CONNECT host:port` has no path (`r.URL.Path` is `""`).
  With a client Go's serveFrontend treats it as `/` and FileServer adds the
  slash (`fs.go:996`): the index as built. Rust answered 404; `file_server`
  now adds the slash too. Without a client the request is the mux's: Go does
  not clean a CONNECT path (`server.go:2740-2751`), so it is `404`, where Rust
  redirected to `/`. `mux.rs` `find` now leaves a CONNECT path as sent.
- **CONNECT answered by the client.** Go's mux has no CONNECT pattern, but
  with a client every path outside the API is serveFrontend, for any method.
  net/http then treats a 2xx as an accepted tunnel (`server.go:1516`): no
  `Content-Length`, no `Transfer-Encoding`, the body written raw, and the
  connection closed after it. Any other status carries `Connection: close`
  (`server.go:1434`). hyper drops a 2xx answer to CONNECT that has a length
  (the client saw the connection close with no bytes) and never writes a body
  for one. `frontend::connect_answer` takes the length off, lets hyper send
  the head, and writes the body through the upgraded connection
  (`tunnel_body`), then shuts it down; the write has 15 s, Go's write timeout.
  Files, the 150 000-byte asset, a `Range` (206), `If-None-Match: *` (412),
  the index fallback, the listing, the redirects, the 404s and the invite page
  all read the same as Go's on the wire.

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
  `profile`, `trace` and `symbol` answer **501**, `application/json`, with the
  body (one line, ending in a newline)
  `{"success":false,"error":"not available in the Rust server: <what> is Go runtime tooling (net/http/pprof) and this process has no Go runtime to profile"}`;
- these 501s write **no `app_logs` row** (w10). Go answers the routes 200, so
  its `HTTP_UNREPORTED` fallback (`request_logger.go:212`) never fires for
  them; `pprof::unavailable` claims the request's error so that Rust's
  fallback (`web.rs` `entry`, `logx::unreported`) stays quiet too. Before,
  each such request added an ERROR `server error` row;
- one more line is printed at boot next to Go's warning (stderr only, no
  `app_logs` row): `WARN boot pprof: Go runtime profiles do not exist in the Rust server; /debug/pprof/cmdline answers, the profile routes answer 501`.

Profiling the Rust server is a different tool (an external sampler such as
`perf`), not something these routes can stand in for.

## How it was verified

`contract/parity/frontend.mjs <exe> <port> [big|small|none] [embedded]`, over
the fixed client build that `contract/parity/frontend-fixture.mjs` writes (35
files: hashed assets of 150 000 and 70 000 bytes, a file without an extension,
names with spaces, `#`, `%25`, brackets and non-ASCII letters, upper-case
names, a directory with and without `index.html`, `debug/`, `invite/` and
`apix/` files, plus everything `go:embed` leaves out). `big` has an index above
the 2048-byte buffer, `small` one below it. With `embedded` the script sets no
`HICHAT_FRONTEND_DIR`, for a binary that has the fixture inside it.

What the Go test binary serves: the shared reference binary has no client
(`server/static/dist` holds only `.gitkeep`), so it is API-only. For the
comparison two Go binaries were built from bbe653af, offline, with the fixture
in `server/static/dist`:

```
node contract/parity/frontend-fixture.mjs server/static/dist big      # or small
(cd server && GOFLAGS=-mod=mod GOPROXY=off go build -o <out>/hichat-go-frontend.exe .)
git clean -fdxq server/static/dist
```

The Rust server got the same files through `HICHAT_FRONTEND_DIR`, and in a
second build through `HICHAT_EMBED_FRONTEND_DIR`. The script talks over a raw
socket, so the request line goes out as written and the framing is compared
(status line, every header but `Date`, `Content-Length` against the bytes,
each chunk's size, a body that runs to the close, HEAD).

| Run | Go | Rust | Result |
|---|---|---|---|
| `big` | built with the big fixture | `HICHAT_FRONTEND_DIR` | identical except the items below |
| `small` | built with the small fixture | `HICHAT_FRONTEND_DIR` | identical except the items below |
| `none` | the shared reference binary | no client | identical except the items below |
| `big embedded` | built with the big fixture | built with `HICHAT_EMBED_FRONTEND_DIR` = the big fixture | the script's output is byte for byte that of the Rust `big` directory run |
| `small`, on the binary with the big fixture embedded | | `HICHAT_FRONTEND_DIR` = the small fixture | byte for byte the Rust `small` run: the directory wins over the embedded client |

Each run is over 1000 requests: 177 paths (files, directories, redirects,
embed-excluded names, navigation, missing assets, traversal, dot and encoded
forms, Windows device names, malformed escapes, the API prefixes and their
encoded forms), 125 method cases (HEAD, POST with bodies, PUT, PATCH, DELETE,
OPTIONS, TRACE, an unknown method), CORS and request-id cases, 450 conditional
and Range cases over ten targets, 142 invite cases (crawler and browser
agents, valid, expired, exhausted, ghost-server and malformed codes, names
that need escaping, three `APP_URL` values) with the invite rows and log rows
after them, and the pprof cases with the variable set, plus the boot record.

Added in w10, each of which the script now fails on if the feature is broken
(checked by running it against the Rust binary from before the fixes: these
sections differed from Go, `inviteLookupFails.errorLines` was 3 against 0, and
`pprofAdminLogRows` held eleven `error|general|server error|HTTP_UNREPORTED|501`
rows against none):

- `targets` (44 cases with a client, 14 without): `OPTIONS *` with CORS,
  request-id and `Connection: close` headers, with declared bodies of 5, 4096,
  4097 and 300 000 bytes and chunked bodies; `OPTIONS /*`, `/`, `/%2A`; `*`
  with other methods; absolute-form targets with and without a path;
  `CONNECT host:port` and CONNECT with a path over files, a range, a
  precondition, the index fallback, a listing, the redirects, the 404s and the
  invite page;
- `notMatched` and `muxTargets`: the cases below that are not matched, kept in
  the output so that a later fix shows up;
- `inviteLogs` is now every `app_logs` row written since the invite section
  began (level, category, message, event code, status, path), read after the
  log writer's one-second batch has had 2.5 s to flush, in place of a count
  filtered on the message text and read at once;
- `inviteLookupFails`: `server_members` is renamed away so that the lookup
  fails on the database; a crawler's GET, HEAD and POST get the fixed page;
  the number of ERROR/WARN lines the server printed and the `app_logs` rows
  written must both be nothing; the API preview route is asked too (500, one
  `HTTP_INTERNAL` row on both servers); the table is renamed back and the page
  is asked once more;
- pprof: the admin answers are recorded with their bodies when the status is
  not 200, HEAD and POST forms are added, and `pprofAdminLogRows` lists the
  rows the admin section wrote, after the same wait.

Unit tests (`cargo test --release --offline`, 329 pass): the embed name
rules, the tree walk and its exclusions, the index rewrite, path validity and
locality, the escaped-slash rule, the 2048-byte buffer and its chunk
boundaries, crawler detection (including `strings.ToLower` on U+0130 and
U+212A and a non-UTF-8 agent), the invite path, the invite page text, serving
over a temporary tree (cache headers, redirects, listing, HEAD, Range, a file
removed after startup), the pprof route table against the mux, the malformed
escape rule and the status texts. Added in w10:
`an_embedded_client_serves_what_the_directory_serves` (the same files as a
directory and as embedded bytes: status, every header and the body of 3
methods x 32 paths x 14 header sets, ranges and multipart included),
`the_directory_overrides_the_embedded_client`, `the_build_script_embeds_the_walk`
(what `build.rs` embedded is what the walk gives for that directory; it runs
its comparison only in a build with `HICHAT_EMBED_FRONTEND_DIR`),
`an_empty_path_is_the_root`, `connect_answers`,
`options_star_is_answered_before_any_handler`,
`a_profile_501_claims_its_request_error`, `a_connect_path_is_not_cleaned`
(`mux.rs`) and `an_absolute_target_without_a_path_reads_as_a_slash`. The
suite passes the same (329) in a build with `HICHAT_EMBED_FRONTEND_DIR` set to
the big fixture.

Existing scripts re-run on both servers after the w10 change, identical:
`landing`, `ranges`, `uploads-serve` (the other users of
`servecontent.rs`), `invites`, `server-join`, `startup`, `gate-body`,
`applog-http`, `ws`, `lifecycle`; `path-ids` shows only its known two cooldown
lines ("31 second(s)" against "30").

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
2. **Framing of the 400s that the HTTP layer itself writes.**
   - A malformed path escape: Go writes the 400 raw with no `Content-Length`
     and no `Date`, and the body runs to the close. hyper frames every
     response, so Rust's has `Content-Length: 15` and `Date`. Status,
     `Content-Type`, `Connection: close` and body are the same.
   - `OPTIONS *?x=1` (section `notMatched`): Go refuses the request line
     (`400 Bad Request`, `text/plain`, body `400 Bad Request`); hyper refuses
     it too, before any of this server's code runs, with an empty 400.
3. **`OPTIONS *` with a chunked body above 4 KiB** (section `notMatched`): Go
   reads 4 KiB, finds more and answers with `Connection: close`. Rust answers
   before reading the body, so it can only see a declared length; the answer
   is the same 200 but the connection stays open. Matching it means reading
   the body in `web.rs` `entry` (see the list below).
4. **Embedded against read at startup** (only with `HICHAT_FRONTEND_DIR`; an
   embedded client has none of these):
   - a `HICHAT_FRONTEND_DIR` that cannot be read stops the server at boot
     (`failed to access embedded frontend: ...`); a Go binary cannot be in that
     state;
   - file bytes are read from disk on each request. A file removed after
     startup answers 404 without the cache header (FileServer's own error
     path), a file replaced answers its new bytes. A new build needs a
     restart, as a new Go binary does;
   - a file whose name `go:embed` refuses fails the Go build, and the Rust
     build with `HICHAT_EMBED_FRONTEND_DIR`. A run-time directory leaves it
     out and logs `frontend files with names go:embed refuses were left out`
     (warn, component `boot`, with the names).

   For both sources, `unicode.IsLetter` is approximated by
   `char::is_alphabetic` for non-ASCII names (it also accepts letter-like
   marks and numerals).
5. **Boot lines.** The two INFO lines of initFrontendFS are printed with Go's
   messages; the "detected" one carries `source=binary` or `dir=<path>`, and
   `files=`, in addition, and the pprof note above is an extra line. Neither
   is an `app_logs` record.
6. **The per-request access line.** Go's RequestLogger prints an `http request`
   line and feeds the httpStats / runtime_telemetry counters for every
   request, these included (`request_logger.go:197-229`). Rust has no such
   emitter anywhere (`web.rs` `entry`); it is a server-wide gap, on stderr
   only (an `http_access` record is never an `app_logs` row), and the
   telemetry part is listed in PARITY.md with the admin statistics.
7. **Targets decided in `web.rs`** (section `muxTargets`), listed next.

### For web.rs

`web.rs` was not changed in w10 (another change owns it). These were tried on
a scratch build and the `muxTargets` section then matched Go for all but the
last two; `nethttp::connect_refused` and the `mux.rs` change are already in
place for them.

- **`/%77s` and the music-worker socket paths** (`main.go:414`,
  `request_logger.go:152`: Go compares the decoded `r.URL.Path` and sends
  `/ws` and the two worker paths straight to the mux, with no CORS wrapper and
  no request id). In `dispatch`, `if path == "/ws" {` becomes

  ```rust
  if matches!(
      crate::mux::path_unescape(&path).as_str(),
      "/ws" | "/api/internal/music-worker/control" | "/api/internal/music-worker/job"
  ) {
  ```

  and in `entry` the `socket` test takes
  `crate::mux::path_unescape(request.uri().path()).as_str()` in place of
  `request.uri().path()`. Today `GET /%77s` has `Vary: Origin`, the CORS
  headers and `X-Request-Id` where Go has none, and
  `GET /api/internal/music-worker/control` has `Vary: Origin`.
- **A refused CONNECT on the mux** (`server.go:1434`): in `entry`, remember
  `let connect = request.method() == Method::CONNECT;` before the request is
  moved, and after `crate::nethttp::status_text(&mut response);` add
  `if connect && !response.status().is_success() { crate::nethttp::connect_refused(&mut response); }`.
  Today `CONNECT /api/health` (405) and `CONNECT /api/nope` (404) lack
  `Connection: close`.
- **`*` with a method other than OPTIONS, without a client**
  (`server.go:2914-2920`, ServeMux.ServeHTTP): in `route`, before
  `app.mux.find`, `if raw_path == "*"` answer 400 with `Connection: close` and
  no body (through `finish_unread`). Today it is a 307 to `/*`. With a client
  the request is the client's, as in Go, and already matches.
- **`OPTIONS *` with a chunked body above 4 KiB**: `nethttp::refuse` would
  need the request by `&mut` and to read up to 4 KiB + 1 of the body before
  answering. Not tried.
- **`GET http://host` (absolute form, no path) without a client.** Go's
  `r.URL.Path` is `""` and the mux answers 307 to `/`. The `http` crate stores
  such a target as `/` (the test
  `an_absolute_target_without_a_path_reads_as_a_slash` pins it), so the bare
  form cannot be told from `GET http://host/` and answers the mux's 404 for
  `/`. Only `GET http://host?x=1` still shows it
  (`uri.path_and_query()` does not start with `/`); passing `""` to
  `mux.find` there gives Go's `307 /?x=1`. With a client both already match.

## Shared files touched

w8:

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

w10 (no change to `web.rs`, `Cargo.toml` or `Cargo.lock`):

- `crates/server/build.rs`: the `frontend` function next to the migrations.
- `crates/server/src/servecontent.rs`: `serve_content` takes any
  `AsyncRead + AsyncSeek` content (the `Content` trait) in place of
  `tokio::fs::File`, so that embedded bytes go through the same code. Its
  two other callers (`landing.rs`, `uploads/serve.rs`) are unchanged.
- `crates/server/src/main.rs`: the boot line prints the source
  (`source=binary` or `dir=`).
- `crates/server/src/servers/invites.rs`: `invite_preview_unlogged` for the
  crawler page; `invite_preview` is unchanged for its callers.
- `crates/server/src/mux.rs`: `find` leaves a CONNECT path as sent.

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
501) and the two client settings (`HICHAT_EMBED_FRONTEND_DIR` at build time,
`HICHAT_FRONTEND_DIR` at run time).
