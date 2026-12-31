# Wave 13: the PostgreSQL TLS secrets

Branch `server/w13-pg-pem`, from `871a3ae0`. The Space gives the server its
database certificates as three secrets, not as files. Rust did not read them
and refused to start (found in `w13-image.md`). It reads them now.

Branch `server/w13-pg-trust`, from `01fcffc5`, then closed most of what was
left: the trust in public authorities first. It carries a patched copy of
sqlx-core for that; `vendor/README.md` has the patch, how to redo it and what
it costs.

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
- `src/pgconn.rs` is what pgx does for one connection and sqlx has no option
  for: the dial, when to send the client certificate, `target_session_attrs`.
  `vendor/sqlx-core` calls it.
- `src/db.rs`: the ping, its categories and its retries; the ten second
  connect timeout, also for the ownership and LISTEN connections.
- `src/main.rs`: Go's `failed to initialize database:` before every reason;
  90 seconds for connecting and migrating.
- `src/migrate.rs`: a database error is worded as pgx words it.

No new crate came in: `x509-parser`, which `src/pgroots.rs` uses, was in
`Cargo.lock` before.

## Differences

Meant:

- **No temporary files.** Go needs them because pgx reads files only.
- **Refused where Go would accept**: the settings marked so in the table
  below, and the keys listed under "Certificates and keys". The line is the
  "invalid configuration" one, at the start. Dropping such a setting in
  silence would be worse. The live `DATABASE_URL` must have none of them; its
  owner should look once.

Left:

- **No SCRAM channel binding.** pgx answers `SCRAM-SHA-256-PLUS` when the
  server offers it over TLS (pgconn `auth_scram.go`). PostgreSQL offers both
  and takes the plain one with the flag `n`, so both servers log in. What
  shows: `channel_binding=require` is refused here, and a server or proxy that
  offers PLUS only would be. It would need the server's certificate from
  sqlx-core's `Socket` trait and changes to `sasl.rs` of a second patched
  crate, sqlx-postgres (about 20 000 lines to carry). Not worth it while the
  server certificate is checked against a private CA and the host name.
- **Several addresses for one host name.** Go gives each address its own ten
  seconds, TLS and login included (pgconn.go:257 `connectPreferred`). Here
  `connect_timeout` limits each dial, but one ten second limit covers them
  all, and an address that takes the connection and then says nothing is not
  given up for the next one. Measured with `localhost`, silent on `::1`: Go
  serves after 42 seconds, Rust ends with
  `(network_timeout)`. A database host with one address is not affected.
- **A request with a body that waits over 15 s for a pool connection** before
  its body is read: Rust closes the connection at the 15 s read deadline and
  does not carry the request out. Go waits on, carries it out and cannot
  answer any more. The client sees a closed connection in both, three seconds
  apart in the test; a message sent so is stored by Go only. It is the HTTP
  side (`src/linger.rs` and the rate limiter's look at the database), not the
  pool. The trigger inside hyper was not found, and `pool-conn.mjs` leaves this
  case out.
- **A request without a limit of its own** waits 30 seconds for a connection
  and then fails; in Go it waits until its client goes away ("The wait for a
  connection" below).
- The check of a connection that was idle for over a second has ten seconds;
  in Go the request's context ends it.

### Trust

Go gives the TLS configuration one root store, made from `sslrootcert`
(pgconn `config.go`, `configTLS`). sqlx-core 0.9.0 added the given CA to the
built-in public authorities (`src/net/tls/tls_rustls.rs:140,212`), so a
certificate from any of them for the same host name was accepted. The other
ring feature takes the system's authorities instead; none takes none, and
`PgConnectOptions` takes no TLS configuration. The patched copy starts from an
empty store when a CA is given; `verify-full` always gives one here. Secrets
and file paths go the same way.

Which of the given certificates may sign for the server is the next section's
"The authorities themselves".

Checked:

- `pgconfig::tls_tests::the_handshake_asks_for_gos_rules`: a connection with
  such a certificate as its CA is refused. Without the hook it is served.
- `pgconfig::tls_tests::only_the_given_authorities_are_trusted`: the store the
  handshake uses holds exactly the given CAs. With upstream's rule it fails.
- With upstream's rule and a private CA B put into the built-in set (a scratch
  build, not in the repository), a server with a certificate from B is served
  although the configuration names CA A. With the patch the same build ends
  with `(tls_certificate)`. Secrets and file paths alike.
- PostgreSQL 18 with a certificate from A or B, both servers: the right CA
  serves, the other one is `(tls_certificate)`.
- Without the patch the server does not compile (`src/pgconfig.rs` names a
  function that only the patch has).

`sslrootcert=system` is refused as before. pgx takes the system's authorities
for it, which cannot verify a private CA: Go ended with `(tls_certificate)`.

Nothing else uses this store. The other TLS clients keep theirs: `gohttp`
(Resend, link previews, LiveKit) `src/gohttp/roots.rs`; the LiveKit exchange in
`src/email/resend.rs` webpki-roots; Klipy `src/uploads/klipy_net.rs`, the
system's.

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

**The authorities themselves.** crypto/x509 checks a CA from `sslrootcert` as
it checks any certificate of the chain; webpki takes a name and a key from it
and looks at nothing else. `src/pgroots.rs` now leaves out, at every
handshake, each certificate Go would refuse there, so the connection ends as
in Go. It only takes trust away; the path, the name and the signatures stay
webpki's. The rules are Go 1.27.5's (`crypto/x509/verify.go`, `isValid`,
`CheckSignatureFrom`, `checkChainForKeyUsage`; `parser.go`):

| The CA | Go, and Rust now |
| --- | --- |
| expired, or not valid yet; both ends of the validity belong to it | `(tls_certificate)` |
| X.509 v3 without basicConstraints, or with `CA:FALSE` | `(tls_certificate)` |
| X.509 v1 | serves: it has no extensions |
| a keyUsage without keyCertSign | `(tls_certificate)` |
| a keyUsage with no bit set at all | serves |
| an extendedKeyUsage without serverAuth | `(tls_certificate)` |
| none, an empty one, or one with `anyExtendedKeyUsage` | serves |
| a critical extension Go does not know, a critical subjectAltName without an address, name or URI, critical nameConstraints of another kind than these | `(tls_certificate)` |
| one Go cannot read: an extension twice, a negative serial number, two different signature algorithms, a version above 3, a critical authorityKeyIdentifier, subjectKeyIdentifier or authorityInfoAccess, a basicConstraints, keyUsage or extendedKeyUsage that does not parse | passed over; refused at the start if the file has no other (`AppendCertsFromPEM`) |
| one of these next to a good one | serves: the good one is enough |
| the server's own certificate, itself in the file and issued by itself | serves, whatever the rows above say; only its own validity, name and extendedKeyUsage count |

Left as they are:

| The CA, or the pair | Go | Rust |
| --- | --- | --- |
| `pathlen:0` with an intermediate below it | `(tls_certificate)` | **serves** |
| the server's certificate is itself a CA, self-signed or signed by the CA | serves | `(tls_certificate)` |
| the server's own certificate in the file, signed by a CA that is not | serves | `(tls_certificate)` |
| the other certificates Go cannot read: text of the wrong kind in a name, a malformed extension that is none of the three above, a public key it refuses | passed over | taken, if webpki reads it |
| a certificate `x509-parser` cannot read and Go can | serves | passed over |

The first needs the chain webpki built, the next two a verifier of our own.
Only the first and the fourth trust more than Go, and only a CA the operator
has named.

Compared on 23.12.2026 with real authorities: 338 different certificates from
the CA files on the development machine (Windows' stores, Debian's
`ca-certificates`, Mozilla's list as Git and Python's certifi ship it, those of
other programs), read by Go 1.27.5 and by `src/pgroots.rs`. Go reads 337 and
lets 242 sign for a server (by the rules above, written out in a helper around
`x509.ParseCertificate`). Rust agrees on every one that Go reads; the last
one, an RSA key with a negative modulus, it reads too but does not let sign.
No bundle of a database provider (Amazon RDS, Azure, Cloud SQL) was on the
machine; none was downloaded.

The certificates of `deploy/infra/bootstrap-postgres.sh` (CA RSA 4096, server
and client RSA 3072, X.509 v3) are inside the limits.

A client certificate **from another authority**: crypto/tls does not send one
when no certificate of its chain names an issuer the server accepts
(`crypto/tls/common.go:1571`, `SupportsCertificate`), and the server then says
`(authentication)`, or serves if it needs none. rustls always sends it and the
server ends the handshake. `src/pgconn.rs` now decides as Go does, from the
server's own list, at every handshake. So a server that uses one CA for itself
and another for its clients is right too, and a reset at the first ping is
tried again as in Go. A certificate with the issuer's *name* but another key,
as after a second run of the bootstrap script with a new CA, is sent by both
servers and ends as `(network_connection)` after two retries; so does an
expired one. With no client certificate (`sslcertmode=disable`), `PGSSLCERT`
and `PGSSLKEY` are no longer read.

### Every DSN setting

`src/pgconfig.rs`, `parse_config`; the variables are the PG* ones pgx reads.

| Setting | Here |
| --- | --- |
| `host`, `port`, `dbname`, `user`, `password`, `options`, `sslcertmode=allow/disable` | applied |
| `sslmode`, `sslrootcert`, `sslcert`, `sslkey` | applied, or replaced by the secrets |
| `passfile`, `PGPASSFILE` and the default file | applied as pgx does: one file, no look at its permissions. sqlx's own lookup (more files, permissions, malformed lines logged) is off |
| `statement_cache_capacity` | applied, 512 without it (pgx `conn.go:172`; sqlx has 100); zero or less ends the start with `expected PostgreSQL 18, got server_version_num 0`, as every query of pgx fails then |
| any other name | sent to the server |
| `application_name`, `timezone` | overwritten, as Go overwrites them |
| `connect_timeout` | limits the dial to each address, as pgx's DialFunc does (pgconn `config.go:1190`); the ten seconds of openPostgres cover the whole connection besides |
| `target_session_attrs` | `any`, `prefer-standby` (one host: no choice); `read-write` and `primary` are asked of every new connection, as in Go: `(connection_unknown)` at the start, later the request's error; `standby` and `read-only` **refused**: the server could not write |
| `default_query_exec_mode` | `cache_statement`; the other four **refused** (Go serves with them): they keep prepared statements off the server, sqlx always names them |
| `sslnegotiation=direct`, `PGSSLNEGOTIATION` | applied (patched sqlx, `vendor/README.md`): TLS from the first byte with the protocol name `postgresql`, in the pool, the owner's connection and the one that cancels. Any other value means the default in both |
| `require_auth`, `channel_binding=require`, `sslcertmode=require`, `min_protocol_version` above 3.0, `service` | **refused** |
| `sslrootcert=system`, an encrypted key (`sslpassword`) | **refused** |
| `max_protocol_version` | checked; sqlx speaks 3.0 |
| `description_cache_capacity`, `sslsni`, `sslpassword` with a plain key, `krbspn`, `krbsrvname`, `servicefile` without `service`, `channel_binding=prefer/disable` | without effect in Go too (`prefer`: see above) |
| an empty `PGSSLCERTMODE` | refused, in both |
| a fragment (`#x`) next to the secrets | refused, or part of the value that sorts last, in both. A fragment that sets the three paths itself (`#a&sslrootcert=pem`) names files, never the secrets, in both |

Outside openPostgres, but on the way to it: `HICHAT_MAINTENANCE=1`
(`server/main.go:53`) was not ported when this was written. It is now
(`src/maintenance_mode.rs`, `w13-startup.md`).

Left, small:

- The first look-up of the host name (`src/db.rs`, `ping`) is outside the ten
  second connect limit. So it is in Go (pgconn.go:217); 90 seconds limit both.

## The connections

- **Dial**: `TCP_NODELAY` and a keep-alive of 15 s idle, then 9 probes 15 s
  apart, which is Go's `net.Dialer` left at zero (pgconn `config.go:1181`;
  `net/dial.go:18`, the same in Go 1.26 and 1.27). sqlx set none. It keeps the
  LISTEN and ownership connections alive behind a NAT and finds a dead peer in
  about two and a half minutes.
- **Pool exhausted**: see "The wait for a connection".
- **Database refuses or is gone**: the request gets its error at once, as in
  database/sql. sqlx tried a refused connection again for ten seconds.

## The wait for a connection

database/sql has no limit there: the caller's context ends the wait, and a
request's context ends when its client goes away. **Rust waits 30 seconds at
most** (`WAIT_LIMIT` in `vendor/sqlx-core/src/pool/inner.rs`) and then fails
the read as Go does when a context ends.

- **Why a limit.** Without one, tasks that hold connections and wait for more
  stop the server for good: no request ends, `/api/health` still answers, and
  the stop waits for a callback that never returns. That is what this branch
  did before.
- **Why not the client's leaving, as in Go.** Handlers run to their end in a
  task of their own (`src/web.rs`, `detached`; `w6-conn.md`). The pool cannot
  tell a read Go does with `r.Context()` from one it does with
  `context.Background()` or `WithoutCancel`, and many follow a commit
  (`services/message.go:330,352`, `services/dm_upload_service.go:148`,
  `services/friendship_service.go:239`, `services/voice_lifecycle.go:286`).
  Ending them all with the client would drop work that Go does. To do it right
  every call needs its own context, as in Go.
- **Why 30 seconds.** The server's write deadline is 15 s
  (`server/main.go:464`): nobody can still be answered then. The limits in the
  table below are all shorter, so it does not decide in their place; a worker
  with minutes for one pass fails that pass and has its next one.
- **A stop** closes the pool last, which fails every wait that is left; what
  it waits for before that ends with its own limit. Measured with every
  connection held by a table lock and more requests waiting: Rust is gone
  after 14 seconds, Go after 9, both with exit 0 (`late stop` in
  `hold-and-wait.mjs`).

**Nothing holds a connection while it asks for another.** Where Go runs
separate statements on its `*sql.DB`, Rust gives the connection back first
or passes it down. These asked for a second one: DM read, accept and decline;
group send, read, leave, member removal and message deletion (the unread
count, `messages/hubcast.rs`); device deletion; voice game joins
(`game/join.rs`); every private file (`uploads/access.rs`); emoji and sticker
clones; preferences. `contract/parity/hold-and-wait.mjs` runs each of them:
many at once on the usual pool, and alone with one free connection.

**Go's own limits.** Here Go gives work a context of its own, and Rust has
the same limit; passing it takes Go's path. These are the ones this branch
added; `w13-limits.md` has every limit of the Go server next to Rust's.

| Work | Limit | Go |
| --- | --- | --- |
| game activity: connection events, updates, snapshots, presence, the worker; every read shares one deadline, and an update that cannot be checked still withdraws the game | 5 s | `server/game_activity_callback_wiring.go:38` |
| game join offers: `denied` | 5 s | `server/game_join_offer_adapter.go:29` |
| music: requester names after a write; the state of a broadcast; its channel and listeners | 5 s each | `services/music_requester_privacy.go:84,130`, `services/music_audience.go:77` |
| voice access recheck, per channel: logged, the sessions stay | 5 s | `services/voice_state.go:1023` |
| the unread-DM email after a send | 3 s | `services/dm_message.go:394` |
| end of a channel send, its attachment slots | 5 s | `server/handlers/message.go:330,352` |
| a DM file that is thrown away | 5 s | `services/dm_upload_service.go:148` |
| voice moderation events, the whole event | 5 s | `server/voice_callback_wiring.go:44` |

The listeners of a cosmetics change and of a pin, the email of a friend
request and the unread-DM email run on a connection of their own, after the
request has given its back: a statement the limit cuts off holds nothing else
up. The voice access recheck can still run on its caller's connection, and
there the next statement waits for the answer of the one that was cut off. Go
drops the connection and takes another. It shows only when the database itself
does not answer.

A DM send's `FinalizeDMCreate` has none in either server: the handler calls it
with the request's context (`handlers/dm_send_files.go:22`), and the five
seconds of `BroadcastCreate` (`services/dm_message.go:450`) then find it done.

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
| the right CA, reissued: expired, not valid yet, no basicConstraints, `CA:FALSE`, no keyCertSign, clientAuth only | `PostgreSQL connection failed (tls_certificate); ...` |
| the same with good terms or an empty keyUsage; expired next to a good one | serves |
| another CA, another host name | `PostgreSQL connection failed (tls_certificate); ...` |
| client certificate of another authority; of one with the same name | `(authentication)` at once; `(network_connection)` after two retries |
| client certificate of another authority, `PGSSLCERT`/`PGSSLKEY` set to good files | not used: `(authentication)` |
| `sslcertmode=disable` with the same variables | `(authentication)` |
| a reset at the first ping | tried again, then serves or as above |
| `connect_timeout` 2 on a silent server, 0, and one that overflows | as in the table above |
| the database turns read-only under `target_session_attrs=read-write` | 500 at once; no session kept |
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
connections) are still identical.
`lock-handover` (all chains and single cases) reports no differences.

**The image** (`Dockerfile.rust`), built from `42548383`'s server code, against a PostgreSQL 18.6 set up like
`deploy/infra` (TLS 1.3, SCRAM password and client certificate), with the
three secrets as variables and `?sslmode=verify-full` only: healthy,
`"database":true`, eight sessions all TLS 1.3 with the client certificate,
no key file in the container, exit 0 on stop. One secret missing, no secrets,
a wrong password and a wrong CA each end with exit 1 and Go's reason.

Built again from `f2d58cb8` (patched sqlx-core included) and run the same way:
healthy, `"database":true`, nine sessions all TLS 1.3 with the client
certificate, each with its keep-alive timer running (`/proc/net/tcp`), a CA
that is not the server's ends with exit 1 and `(tls_certificate)`, exit 0 on
stop. The tests of `pgconfig.rs` and `pgconn.rs` also pass in its build stage
without a network; on Linux they read 15 s, 15 s and 9 back from the socket.

`lock-handover`'s orphan case can report a difference on the shared cluster:
its look-up names other databases' owners (its header says so). On a
PostgreSQL of its own it reports none.

Both servers also ran against that database with certificates made as
`deploy/infra/bootstrap-postgres.sh` makes them (CA RSA 4096, server and client
RSA 3072).

The settings Rust refuses and Go does not are not in the script; they are unit
tests of `src/pgconfig.rs`. The certificate tables were measured by hand.

Not checked: the real Space, its `DATABASE_URL` and its certificates; a
certificate from a real public authority (a private one stood in for it);
`ffmpeg`'s environment was only read in the code.
