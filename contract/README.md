# HTTP contract tests

Language-neutral checks of what the server promises over HTTP. They are recorded
from the Go server and replayed against any server, so the Rust server (Phase 2)
has to answer the same way, byte for byte after normalization.

Node 22+, no dependencies.

## Run

Start the disposable PostgreSQL 18 fixture once (verified TLS on loopback):

```sh
MSYS_NO_PATHCONV=1 scripts/start-e2e-postgres.sh   # prints the control-url.txt path
export HICHAT_E2E_POSTGRES_DSN="$(cat <that control-url.txt>)"
```

Then, each run on a fresh database:

```sh
node contract/with-go-server.mjs            # check against contract/snapshots
node contract/with-go-server.mjs --record   # re-record (review the diff!)
node --test contract/lib/normalize.test.mjs
```

Against a server you started yourself (any language, fresh database):

```sh
node contract/run.mjs --base http://127.0.0.1:9090 [--suites surface,auth]
```

## Go-vs-Rust parity scripts

`contract/parity/` holds scenario scripts that drive one server binary on a
fresh database and print responses and rows in a comparable form; run each
with the Go and the Rust binary and diff the output. They also need
`HICHAT_E2E_PG_CONTAINER`, the fixture container's name, for `psql`. Each
file's header gives its arguments.

## Suites

- **surface** (632 exchanges): every route in `server/testdata/routes.golden`
  unauthenticated; one unregistered method per path (405, `Allow`, body); unknown
  paths, trailing slash, `//` and `..` (307 to the clean path), upper case, HEAD,
  OPTIONS, CORS preflight; health, ready, version; web-app fallback.
- **auth** (43 exchanges): registration rules, duplicate username (any case) and
  email, login, `users/me` with missing/malformed/tampered tokens, refresh by
  cookie with and without `X-HiChat-Client`, rotated-cookie reuse
  (`REFRESH_SUPERSEDED`), logout, logout-all with `expected_user_id`, and the
  per-address limits (3 registrations / 10 min, 5 logins / 2 min).

Each step uses its own loopback source address (127.0.0.x): the server keys rate
limits on the TCP peer, so steps never spend each other's budget.

## Normalization

`lib/normalize.mjs` replaces what legitimately differs between runs: UUIDs and
16-hex IDs (numbered, so identity inside a suite stays checked), JWTs, times,
cookie values and absolute expiry, uptime-style counters, build version. Status,
contract headers (`allow`, `location`, security headers, CORS, cache-control,
content-type), cookie names and attributes, and every other body value compare
exactly.

## Recorded Go behaviour worth knowing for the port

- `/api//health` and `/api/auth/../health` redirect 307 to the clean path
  (`net/http` path cleaning); `/api/health/` and `/API/HEALTH` are 404.
- 404 and 405 bodies are Go's plain text (`404 page not found\n`,
  `Method Not Allowed\n`) with `Allow` on 405.
- Without the `web` build present, `/` and client routes are 404 (the e2e binary
  serves no SPA); SPA fallback must be checked separately.
- Two error shapes coexist: `{error, success}` and
  `{code, correlation_id, error, success}`.
- Refresh by cookie requires `X-HiChat-Client`; without it the cookie is ignored
  and the answer is 400 `refresh_token is required`.
- `POST /api/livekit/webhook` with no LiveKit configured answers 500.
- `GET /api/stats` is public.

## Limits

This runs on a local disposable database only. Soak tests, the Go -> Rust -> Go
lock handoff and the cutover rehearsal need the separate test environment in the
plan. WebSocket, uploads and the remaining domains get suites as they are ported.
