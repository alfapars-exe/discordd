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
- **Refused where Go would accept**: the settings marked so in the table
  below, and the keys listed under "Certificates and keys". The line is the
  "invalid configuration" one, at the start. Dropping such a setting in
  silence would be worse. The live `DATABASE_URL` must have none of them; its
  owner should look once.

Left, because sqlx 0.9 has no option for them:

- **sqlx trusts the public (Mozilla) authorities besides the given CA**
  (sqlx-core `src/net/tls/tls_rustls.rs:140,212`, from the Cargo feature
  `tls-rustls-ring-webpki`; the other ring feature takes the system's
  authorities instead, neither takes none). Go trusts the given CA only. A
  certificate from a public authority for the same host name would be
  accepted, so "a wrong CA is refused" holds only while the database server
  has no such certificate. This was so before with file paths too. The host
  name is still checked. **The owner decides before the cutover**: accept it
  in writing, or carry a patched sqlx-core that skips the built-in
  authorities when a CA is given (`w13-image.md`, cutover list).
- No SCRAM channel binding. pgx uses it when the server offers it.
- No TCP keepalive on the connections; Go's dialer sets it.
- The statement cache holds 100 statements per connection, pgx's 512.

### Certificates and keys

Measured with both binaries against a PostgreSQL 18.6 with SCRAM and
`clientcert=verify-full`, certificates made by openssl:

| Client certificate | Go | Rust |
| --- | --- | --- |
| RSA 2048, 3072, 4096; P-256, P-384; Ed25519 | serves | serves |
| RSA of another size (2040, 2056, 2304, 2560, 3000, 4104, 5120, 6144, 8192), RSA 3072 with the exponent 3 | serves | refused at the start |
| P-521 | serves | refused at the start |
| X.509 v1 (openssl 3.0's `x509 -req` without `-extfile`) | serves | refused at the start |
| RSA 1024, 1536 | `(network_connection)` | refused at the start |
| P-224 | `(authentication)` | refused at the start |
| RSA-PSS key | refused at the start | the same |

These are ring's and webpki's limits (ring 0.17.14 `src/rsa/keypair.rs`: 2048
to 4096 bits, primes of a multiple of 512 bits, exponent at least 65537).
sqlx signs with ring, so a softer check here would only move the failure to
every connection.

| Server side | Go | Rust |
| --- | --- | --- |
| server key RSA 2056, 3072, 8192, P-384, Ed25519; CA of RSA 8192; CA of X.509 v1 | serves | serves |
| server key P-521 | serves | `(network_connection)` |
| CA with a P-521 key | serves | `(tls_certificate)` |

The certificates of `deploy/infra/bootstrap-postgres.sh` (CA RSA 4096, server
and client RSA 3072, X.509 v3) are inside the limits.

A client certificate **from another authority**: crypto/tls does not send one
when no certificate of its chain names an issuer the server accepts, and the
server then says `(authentication)`, or serves if it needs none. rustls sends
it and the server ends the handshake. So when the server hangs up and the
chain names none of the given CAs as issuer, `db::ping_with_retry` asks again
without the client certificate, and every later connection does as that one
did. The server is verified in both. A certificate with the issuer's *name*
but another key, as after a second run of the bootstrap script with a new CA,
is sent by both servers and ends as `(network_connection)` after two retries;
so does an expired one. Left: "accepted by the server" is taken from the given
CA, not from the server's own list, which only matters if the server uses one
authority for itself and another for its clients: a connection reset at the
very first ping would then end the start with `(authentication)`, where Go
tries again. And sqlx takes `PGSSLCERT` and `PGSSLKEY` from the environment
where it is given no client certificate (here, and with
`sslcertmode=disable`), which pgx would not; it has no way to clear them.

### Every DSN setting

`src/pgconfig.rs`, `parse_config`; the variables are the PG* ones pgx reads.

| Setting | Here |
| --- | --- |
| `host`, `port`, `dbname`, `user`, `password`, `options`, `sslcertmode=allow/disable` | applied |
| `sslmode`, `sslrootcert`, `sslcert`, `sslkey` | applied, or replaced by the secrets |
| `passfile`, `PGPASSFILE` and the default file | applied as pgx does: one file, no look at its permissions. sqlx's own lookup (more files, permissions, malformed lines logged) is off |
| `statement_cache_capacity` | applied; zero or less ends the start with `expected PostgreSQL 18, got server_version_num 0`, as every query of pgx fails then |
| any other name | sent to the server |
| `application_name`, `timezone` | overwritten, as Go overwrites them |
| `connect_timeout` | checked, not applied: the limit is ten seconds. In Go a shorter one still limits the dial |
| `target_session_attrs` | `any`, `prefer-standby` (one host: no choice); `read-write` and `primary` are checked at the start, `(connection_unknown)` as in Go, which checks every connection; `standby` and `read-only` **refused**: the server could not write |
| `default_query_exec_mode` | `cache_statement`; the other four **refused** (Go serves with them): they keep prepared statements off the server, sqlx always names them |
| `sslnegotiation=direct`, `PGSSLNEGOTIATION` | **refused** (Go serves): sqlx always begins with an SSLRequest. Any other value means the default in both |
| `require_auth`, `channel_binding=require`, `sslcertmode=require`, `min_protocol_version` above 3.0, `service` | **refused** |
| `sslrootcert=system`, an encrypted key (`sslpassword`) | **refused** |
| `max_protocol_version` | checked; sqlx speaks 3.0 |
| `description_cache_capacity`, `sslsni`, `sslpassword` with a plain key, `krbspn`, `krbsrvname`, `servicefile` without `service`, `channel_binding=prefer/disable` | without effect in Go too (`prefer`: see above) |
| an empty `PGSSLCERTMODE` | refused, in both |
| a fragment (`#x`) next to the secrets | refused, or part of the value that sorts last, in both. (A fragment that itself sets the three paths, such as `#a&sslrootcert=pem`, is not always refused here; the secrets are used all the same) |

Outside openPostgres, but on the way to it: **`HICHAT_MAINTENANCE=1`
(`server/main.go:53`) is not ported.** Go then serves a maintenance page and
never opens the database; Rust ignores the variable and starts in full.

Left, small:

- The first look-up of the host name (`src/db.rs`, `ping`) is outside the ten
  second connect limit.
- `POSTGRES_MAX_IDLE_CONNS` is checked but not applied (PARITY.md).
- A request waits ten seconds at most for a pool connection; in Go as long
  as its context.

## Secrets

- No message quotes the DSN, a password or the material. `PgConnectOptions`
  must never be formatted: its Debug and `to_url_lossy` print the key. No code
  in `src` does.
- **Child processes** get the server's whole environment, the three secrets
  included. In Go: `yt-dlp`, `ffmpeg` and `hf`; it cleans it for the music
  worker only (`server/services/music_worker_runner.go`), a process Rust does
  not have. In Rust: `yt-dlp` (`src/music/metadata.rs:408`) and `hf`
  (`src/ops/backup.rs:308`), the only programs this branch starts besides
  `kill`. **Rust does not start `ffmpeg` here.** `server/w13-startup` starts
  it for its version (`src/music/mod.rs`) and `server/w13-music` for the
  sound (`src/music/pipeline.rs`), both with the whole environment, as in Go.
  Cleaning it would be a good change to make in both servers; the audio
  pipeline is the place to decide it.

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
| client certificate of another authority; of one with the same name | `(authentication)` at once; `(network_connection)` after two retries |
| password file in the DSN, in the variable, by default, missing, without a match | the password that reached the server: the file's or none |
| statement cache 0 or -1; a fragment; empty `PGSSLCERTMODE` | as in the table above |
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

**The image** (`Dockerfile.rust`), built from `42548383`'s server code, against a PostgreSQL 18.6 set up like
`deploy/infra` (TLS 1.3, SCRAM password and client certificate), with the
three secrets as variables and `?sslmode=verify-full` only: healthy,
`"database":true`, eight sessions all TLS 1.3 with the client certificate,
no key file in the container, exit 0 on stop. One secret missing, no secrets,
a wrong password and a wrong CA each end with exit 1 and Go's reason.

Both servers also ran against that database with certificates made as
`deploy/infra/bootstrap-postgres.sh` makes them (CA RSA 4096, server and client
RSA 3072).

The settings Rust refuses and Go does not are not in the script; they are unit
tests of `src/pgconfig.rs`. The certificate tables were measured by hand.

Not checked: the image with the later changes (password files, client
certificates of another authority, `target_session_attrs`), which ran on
Windows only; the real Space, its `DATABASE_URL` and its certificates; a
certificate from a public authority against the Rust server; `ffmpeg`'s
environment was only read in the code.

## Merging with `server/w13-startup`

Conflicts in `db.rs`, `main.rs`, `migrate.rs` and `owner.rs` (tried with
`git merge-tree` at `b9b29085`): both branches wrote the ping with its
retries, the categories and the 90 seconds. No other open branch conflicts.
Not merged here. Take

- from this branch: `pgconfig.rs` whole, `pgconfig::connect_options` in place
  of its `db::connect_options` (which knows no PEMs), `db::connect`,
  `CONNECT_TIMEOUT`, and `ping_with_retry(target)`, which returns the options
  that every later connection must use: call it in its `db::open` before
  `new_pool`, and give the returned options to the pool and to
  `queue_waker.start`;
- from that branch: `new_pool` with the idle cap, the owner on a pool
  connection, the log records (the retry warning too), maintenance mode, and
  the `LookupFailed` marker, which can replace the separate look-up here.
  Since `415cec9e` its `failure_category` also knows `tls_certificate`; it has
  no `HUNG_UP`, which the client certificate rule needs.

Then run `pg-pem.mjs` in both forms again.
