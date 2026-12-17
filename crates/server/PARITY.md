# Rust server parity with the Go server

The contract suites in `contract/` are recorded from the Go server and replayed
against this crate:

```
HICHAT_E2E_POSTGRES_DSN=... node contract/with-rust-server.mjs --suites surface
```

## Ported and matching

- **Every one of the 346 golden routes is registered,** through the table
  generated from the Go registrations (`tools/gen-routes.mjs`, `--check` in CI).
- **Routing matches Go's `net/http.ServeMux`:**
  - literal segments win over wildcards;
  - HEAD falls back to GET;
  - 405 responses carry a sorted `Allow`;
  - 307 redirects to the clean path or the trailing-slash subtree;
  - 404 uses the `text/plain` body.
- **The middleware chain matches Go:**
  - `X-Request-Id` (echoed if safe, generated otherwise, absent on WebSocket paths);
  - the security headers and the CSP, including the loopback LiveKit `connect-src` rule;
  - rs/cors 1.11.1: preflight 204, the sorted header list check, `Vary` ordering, credentials and exposed headers;
  - panic recovery to the Go 500 body.
- **The auth gate on all 332 authenticated routes matches Go for:**
  - a missing header;
  - a malformed header;
  - an invalid token (`unauthorized: invalid token` with `correlation_id`).
- **These endpoints are ported:**
  - `GET /api/health` (see the gap below);
  - `GET /api/ready`;
  - `GET /api/version` (`Cache-Control: no-store`, a per-start id).
- **Startup matches Go:**
  - the database connection rules (verify-full TLS, `application_name=hichat`, UTC);
  - the backend ownership lock (`pg_try_advisory_lock(7341982, 30)`), with handoff, wait and fail-closed behaviour tested against a running Go server.

Surface suite: **621 / 638** exchanges match.

## Known differences (not yet ported)

| Exchange | Go | Rust today | Closes with |
|---|---|---|---|
| `/api/health` `checks.account_asset_cleanup` | job status object | absent | the account asset cleanup job |
| Public handlers: auth (register, login, refresh, forgot/reset password, verify email), email unsubscribe, uploads, LiveKit webhook, stats, invite preview, `/ws`, bot gateway | real responses | 501 | each domain's port |
| Any request with a **valid** token | handler | 501 after the JWT check | the session/user lookup in the auth domain |

A 501 is deliberate: an unported handler never answers with a guess.

## Not done yet, in order

1. Migration bookkeeping identical to `server/database` (no `sqlx::migrate!`).
2. bcrypt (port of x/crypto, cross-tested against Go hashes), sessions, refresh cookie with the `X-HiChat-Client` gate, MFA/TOTP; then the auth contract suite.
3. Then the domains in plan order: users and friends, servers, roles and channels, messages, DMs, groups and E2EE, the WebSocket hub, uploads, email, notifications, export, admin, bots, voice, music.
