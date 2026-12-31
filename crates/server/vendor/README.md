# Patched copies of registry crates

`crates/server/Cargo.toml` puts each crate here in place of the registry's
(`[patch.crates-io]`). A copy is the exact content of the published `.crate`
file plus the lines marked `HiChat:`; its licence files stay with it.

## sqlx-core 0.9.0

- Upstream checksum (`Cargo.lock` before the change):
  `05b44e85bf579a8eeb4ceaa77a3a523baf2bf0e9bac7e40f405d537b5d2d5ccb`
- Licence: MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`)
- Size of the patch: 9 files, +252 -62 (`git diff --stat`); the trust rule
  alone 3 files, +36 -13

### Why

sqlx has no way to give it a TLS configuration or an open connection: the
functions that would take one (`PgStream::connect`, `PgConnection::establish`)
are private to sqlx-postgres. What sqlx-core does inside them can only be
changed in sqlx-core.

### The patch

| What | Files |
|---|---|
| **Trust.** A given CA replaces the built-in public authorities instead of joining them, as pgx's `tls.Config.RootCAs` does. | `src/net/tls/tls_rustls.rs`, and one `pub use` each in `src/net/tls/mod.rs` and `src/rt/mod.rs` (`sqlx::__rt`) so that the server's test reaches the function the handshake calls |
| **Rules for a CA.** What checks the server's certificate comes from a function of the server's (`SERVER_AUTH`) when a CA is given. It trusts only what Go would: not a CA that ran out, that is none, or that may not sign for a server (`parity-notes/w13-pg-pem.md`, "The authorities themselves"). | the same three |
| **Client certificate.** Whether to send it is decided by a function of the server's (`CLIENT_AUTH`), which knows the authorities the PostgreSQL server accepts, as crypto/tls does. | the same three |
| **No client certificate.** An empty certificate with an empty key is none. Upstream takes `PGSSLCERT` and `PGSSLKEY` where it is given none, and has no way to clear them. | `src/net/tls/tls_rustls.rs` |
| **Protocol name.** The handshake offers the ALPN names it is given (`TlsConfig::alpn_protocols`), for `sslnegotiation=direct` below. | `src/net/tls/mod.rs`, `src/net/tls/tls_rustls.rs` |
| **Dial.** `connect_tcp` calls a function of the server's (`DIAL`), which applies the DSN's `connect_timeout`, `TCP_NODELAY` and Go's keep-alive. | `src/net/socket/mod.rs`, `src/net/mod.rs`, `src/rt/mod.rs` |
| **Pool.** `acquire_timeout` is for the check of an idle connection and for opening one. The wait for a connection to come free has its own limit, `WAIT_LIMIT`, 30 seconds; Go has none there but the request's context (`parity-notes/w13-pg-pem.md`, "The wait for a connection"). Opening is one attempt, whose error goes to the caller, also that of `after_connect`; upstream retries a refused connection until the limit. That is as in Go's database/sql. | `src/pool/inner.rs` |
| **Cut statements.** A connection that comes back to the pool while its statement still runs has one second to answer (`RETURN_LIMIT`); upstream waits for good and keeps its place taken. Then the pool gives the place up and hands the connection to the server's function (`on_abandoned`), which cancels the statement and closes it. The function finds the backend in the connection's `tag`, two numbers that `after_connect` may set and that stay with the connection. Every close that holds a place has a limit (`bounded`); upstream's have none, and over TLS `close_hard()` can wait for good (`parity-notes/w13-limits.md`). | `src/pool/connection.rs`, `src/pool/options.rs`, `src/pool/inner.rs` |
| **Return.** A connection with nothing under way (`Connection::is_settled`) is back in the pool when it is dropped, as in database/sql. Upstream spawns a task that sends a Sync and waits for the answer: a round trip for each checkout, and meanwhile the next caller opens another connection. All others are tested as before: a statement that failed or was dropped, an open transaction, a broken connection. Not with an `after_release` callback. | `src/connection.rs`, `src/pool/connection.rs`, and `sqlx-postgres` below |

The server's side is `src/pgconn.rs`, and `src/pgroots.rs` for the rules for a
CA. `src/pgconfig_tls_tests.rs` fails without them. The trust rule is the first commit on `server/w13-pg-trust`
(`c25fe8ca`) and needs none of the others: stop there to keep it alone. The
others build on the same copy, so taking the trust rule out and keeping them
means undoing the first statement of `root_store()` by hand.

### What it costs

- A new sqlx release does not arrive by `cargo update`: the patch has to be
  carried over by hand (below), or dropped. If `sqlx` in `Cargo.toml` moves to
  another version while the copy stays, cargo only warns that the patch is
  unused and takes the registry's crate. The server then does not compile: it
  names `sqlx::__rt::root_store` (`src/pgconfig.rs`), which only the patch
  has, so the trust rule cannot get lost unseen.
- `Cargo.lock` names no source and no checksum for the crate. Tools that look
  for security advisories by source can pass it over: watch sqlx's own.
- cargo shows this crate's warnings, which it hides for registry crates.

### To redo it on another version

1. Take the `.crate` file of the version `Cargo.lock` wants from
   `~/.cargo/registry/cache`, compare its sha256 with `Cargo.lock`, and unpack
   it here as `sqlx-core`.
2. Carry the lines over: `grep -rn 'HiChat:' vendor/sqlx-core` in the old copy.
3. `cargo metadata --offline > /dev/null`: in `Cargo.lock` only the crate's
   `source` and `checksum` lines may go.
4. `cargo test`, and `contract/parity/pg-pem.mjs`.

To see the patch, unpack the `.crate` elsewhere and run
`git diff --no-index <unpacked> vendor/sqlx-core`.

## sqlx-postgres 0.9.0

- Upstream checksum (`Cargo.lock` before the change):
  `87a2bdd6e83f6b3ea525ca9fee568030508b58355a43d0b2c1674d5f79dcd65e`
- Licence: MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`)
- The patch: `is_settled()` in `src/connection/mod.rs`. What it looks at is
  private to the crate. Without it the server compiles and works, but every
  checkout costs a round trip again; the test
  `only_a_settled_connection_goes_back_at_once` fails then.
- And `commit()` in `src/transaction.rs`: the COMMIT of a transaction in which
  a statement failed is an error, as in pgx. PostgreSQL rolls such a
  transaction back and reports no error, and upstream returns `Ok`: a request
  that passed over the failed statement answered 200 with nothing stored. The
  test `a_commit_that_rolled_back_is_an_error` (`src/db.rs`) fails without it.
- And `PgConnectOptions::ssl_direct` (`src/options/mod.rs`,
  `src/connection/tls.rs`): `sslnegotiation=direct`, TLS from the first byte
  instead of after an SSLRequest. Upstream has no such option. Without it the
  server does not compile.
- To redo it on another version: as above, with this crate's name.
