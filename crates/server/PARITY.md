# Rust server parity with the Go server

The contract suites in `contract/` are recorded from the Go server and replayed
against this crate:

```
HICHAT_E2E_POSTGRES_DSN=... node contract/with-rust-server.mjs --suites surface
```

## Ported and matching

- **Every one of the 346 golden routes is registered,** through the table
  generated from the Go registrations (`tools/gen-routes.mjs`; the `--check`
  runs in `.github/workflows/rust-server.yml`).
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

- **Formats verified against vectors from Go's own code**
  (`tools/*-vectors.go`, in `cargo test`):
  - bcrypt, ported from x/crypto: `$2a$`, the 72-byte rule, Go's lenient parsing;
  - AES-256-GCM secrets;
  - the E2EE backup HMAC;
  - TOTP (6/8 digits, ±1 step);
  - HMAC JWT validation with zero leeway;
  - access and media token issuance: byte-identical to golang-jwt over `models.TokenClaims`;
  - refresh and media `Set-Cookie` values, and the `X-HiChat-Client` SameSite rule.

- **Migrations** (`migrate.rs`): proven against PostgreSQL 18 on 2026-12-17.
  - A database migrated by Go and one migrated by Rust have identical
    `pg_dump --schema-only` output (9254 lines).
  - The same 56 ledger rows.
  - The same seed rows, apart from their `created_at` time.
  - Cross-start both ways: Rust on the Go database applies 0 new migrations,
    Go on the Rust database leaves the ledger at 56 and the schema unchanged.
- **The PostgreSQL 18 check** passed on the same runs.
- **Pool rules:** `POSTGRES_MAX_OPEN_CONNS` and the idle timeout are applied.
  `POSTGRES_MAX_IDLE_CONNS` is validated like Go but not applied, because sqlx
  has no idle-count cap.

Surface suite: **621 / 638** exchanges match (re-run at HEAD with migrations).

## Known differences (not yet ported)

| Exchange | Go | Rust today | Closes with |
|---|---|---|---|
| `/api/health` `checks.account_asset_cleanup` | job status object | absent | the account asset cleanup job |
| Public handlers: auth (register, login, refresh, forgot/reset password, verify email), email unsubscribe, uploads, LiveKit webhook, stats, invite preview, `/ws`, bot gateway | real responses | 501 | each domain's port |
| Any request with a **valid** token | handler | 501 after the JWT check | the session/user lookup in the auth domain |

A 501 is deliberate: an unported handler never answers with a guess.

## Not done yet, in order

1. The auth handlers on top of the ported pieces: sessions and the refresh
   rotation, MFA; then the auth contract suite.
2. Then the domains in plan order: users and friends, servers, roles and channels, messages, DMs, groups and E2EE, the WebSocket hub, uploads, email, notifications, export, admin, bots, voice, music.
