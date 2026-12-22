# Wave 13: the PostgreSQL TLS secrets

Branch `server/w13-pg-pem`, from `871a3ae0`. The Space gives the server its
database certificates as three secrets, not as files. Rust did not read them
and refused to start (found in `w13-image.md`). It reads them now.

## What Go does (`server/database/postgres.go`, `openPostgres`)

1. Parse `DATABASE_URL`; anything but a `postgres`/`postgresql` URL is refused.
2. If any of `HICHAT_PG_CA_PEM`, `HICHAT_PG_CERT_PEM`, `HICHAT_PG_KEY_PEM` is
   not empty, all three are required. They are written to a private temporary
   directory, `sslrootcert`, `sslcert` and `sslkey` of the DSN are replaced by
   those paths, and the directory is deleted when pgx has read it.
3. `sslmode=verify-full` and the three paths are required.
4. `pgx.ParseConfig`: bad material or a bad setting ends here, with a line
   that quotes nothing. A configuration with a fallback host, or without a
   verified TLS connection, is refused.
5. Pool limits, then a ping with two retries for failures that can pass, then
   the server version, then the migrations, all within 90 seconds.

Every line is `failed to initialize database` with the reason.

## What Rust does now

- `src/pgconfig.rs` is steps 1 to 4, in Go's order. The material stays in
  memory: `PgConnectOptions::ssl_root_cert_from_pem`,
  `ssl_client_cert_from_pem` and `ssl_client_key_from_pem` (sqlx-postgres
  0.9.0, `src/options/mod.rs`). It is decoded and the key is matched to the
  certificate at the start, so a bad secret gives Go's line at the start.
- There is one `PgConnectOptions`. The pool, the ownership connection
  (`src/owner.rs`) and the private pool of the LISTEN connection
  (`src/hub/waker.rs`) are all opened from it. Nothing else connects.
- `src/db.rs`: the ping, its categories and its retries; the ten second
  connect timeout, also for the ownership and LISTEN connections.
- `src/main.rs`: Go's `failed to initialize database:` before every reason;
  90 seconds for connecting and migrating.
- `src/migrate.rs`: a database error is worded as pgx words it.

No crate was added.

## Differences

Meant:

- **No temporary files.** Go needs them because pgx reads files only.
- **Refused where Go would accept**, with the "invalid configuration" line:
  `service`, `require_auth`, `channel_binding=require`,
  `sslcertmode=require`, `min_protocol_version` above 3.0, a standby or
  read-only `target_session_attrs`, `sslrootcert=system`, an encrypted key
  (`sslpassword`). sqlx cannot do what they ask, and dropping such a setting
  in silence would be worse (`src/pgconfig.rs:332-349`). The live
  `DATABASE_URL` must have none of them; its owner should look once.

Left, because sqlx 0.9 has no option for them:

- **sqlx trusts the public (Mozilla) authorities besides the given CA**
  (sqlx-core `src/net/tls/tls_rustls.rs:140,212`, from the Cargo feature
  `tls-rustls-ring-webpki`; the other ring feature takes the system's
  authorities instead, neither takes none). Go trusts the given CA only. A
  certificate from a public authority for the same host name would be
  accepted. This was so before with file paths too. The host name is still
  checked.
- No SCRAM channel binding. pgx uses it when the server offers it.
- The ring provider does not take P-521 keys or RSA keys below 2048 bits.
- No TCP keepalive on the connections; Go's dialer sets it.
- The statement cache holds 100 statements per connection, pgx's 512.

Outside openPostgres, but on the way to it: **`HICHAT_MAINTENANCE=1`
(`server/main.go:53`) is not ported.** Go then serves a maintenance page and
never opens the database; Rust ignores the variable and starts in full.

Left, small:

- `connect_timeout` in the DSN is checked but not applied; the connect limit
  is ten seconds (Go's own value when the DSN has none). The first look-up of
  the host name (`src/db.rs`, `ping`) is outside that limit.
- `POSTGRES_MAX_IDLE_CONNS` is checked but not applied (PARITY.md).
- A request waits ten seconds at most for a pool connection; in Go as long
  as its context.

## Secrets

- No message quotes the DSN, a password or the material. `PgConnectOptions`
  must never be formatted: its Debug and `to_url_lossy` print the key. No code
  in `src` does.
- **Child processes** get the server's whole environment in both servers, the
  three secrets included: `yt-dlp`, `ffmpeg` and `hf`. Go cleans it for the
  music worker only (`server/services/music_worker_runner.go`), a process Rust
  does not have. Kept as Go has it; cleaning it would be a good change to make
  in both.

## How it was checked

`contract/parity/pg-pem.mjs` starts a server once per case with the same
environment and prints the exit code and the log lines, or, for a start that
serves, the health answer and the TLS state of every session from
`pg_stat_ssl` (pool, ownership, LISTEN). It takes its certificates from the
harness's test PostgreSQL and makes the bad ones at run time. It searches each
log for the marker password and for the key and certificate text.

| Cases | Result in both servers |
| --- | --- |
| three PEMs, no paths; CRLF, trimmed, text around, CA bundle, chain | serves; every session TLS 1.3 with the client certificate; no key file left |
| PEMs and paths (missing or good files) | the PEMs win |
| one or two of three; also with good files | `all three PostgreSQL TLS PEM secrets are required` |
| not PEM, cut, bad base64 or DER, swapped, key of another certificate, `\n` written out | `invalid PostgreSQL connection configuration` |
| another CA, another host name | `PostgreSQL connection failed (tls_certificate); ...` |
| `sslmode` missing or weaker | `PostgreSQL requires sslmode=verify-full, sslrootcert, sslcert and sslkey` |
| second host, socket, weaker last `sslmode` | `PostgreSQL TLS verification and no fallback are required` |
| nobody listens, silent server | two retries, then the category |
| migration lock held by another session | ends after 90 seconds |
| three empty variables with file paths; file paths only | as before |

`pg-pem.mjs <exe> <port> children` runs stand-ins for `yt-dlp` and `hf` that
record which of the secrets they find, by name.

The output of Go and Rust is identical in both scenarios, and
`startup`, `config-strict`, `ownership`, `shutdown` and `pool-conn` (three
connections for Go, two for Rust, as its header says) are still identical.
`lock-handover` (all chains and single cases) reports no differences.

**The image** (`Dockerfile.rust`) against a PostgreSQL 18.6 set up like
`deploy/infra` (TLS 1.3, SCRAM password and client certificate), with the
three secrets as variables and `?sslmode=verify-full` only: healthy,
`"database":true`, eight sessions all TLS 1.3 with the client certificate,
no key file in the container, exit 0 on stop. One secret missing, no secrets,
a wrong password and a wrong CA each end with exit 1 and Go's reason.

Both servers also ran against that database with certificates made as
`deploy/infra/bootstrap-postgres.sh` makes them (CA RSA 4096, server and client
RSA 3072).

Not checked: the real Space, its `DATABASE_URL` and its certificates; `ffmpeg`'s
environment was only read in the code.
