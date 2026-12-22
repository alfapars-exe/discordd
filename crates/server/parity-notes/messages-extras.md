# Message extras: saved messages, reminders, search, link previews

Module: `crates/server/src/msgextras/`. Branch `server/p2-msg-extras`.

## Ported

Handlers (Go names, all registered in `handlers/mod.rs`):

- `Saved.List`, `Saved.ListIDs`, `Saved.Create`, `Saved.UpdateNote`, `Saved.Delete`
- `Reminder.List`, `Reminder.Create`, `Reminder.Update`, `Reminder.Cancel`
- `Search.Search`
- `LinkPreview.Get`

Background jobs:

- **Message reminder worker** (`MessageReminderWorker`): one run at start, then
  every 15 seconds (missed ticks dropped, as `time.Ticker` does), each run
  bounded to 10 seconds and 50 reminders, in one transaction: claim, system
  notification (payload `{"body","reminder_id","title"}`, sorted keys),
  `notification_id` back-fill. `msgextras/reminders.rs`, spawned in `main.rs`.
- **Link preview fetcher and cache** (`linkPreviewService`): flight dedupe per
  normalized URL (128 pending at most, else 503 `PREVIEW_BUSY`), cancelled when
  its last waiter leaves; 10-second flight deadline; four fetches at a time;
  cache read bounded to 1 second; `link_previews` rows served for 24 hours, a
  failure row for one minute; failure rows written for every fetch error but
  a policy refusal or a cancellation. Fetch policy as Go's client: http/https
  only, ports 80/443 only, every resolved address checked by `isPrivateIP`
  (loopback, RFC 1918, link-local, multicast, unspecified, CGNAT, 192.0.0.0/24,
  TEST-NETs, 198.18/15, 240/4; IPv4-mapped IPv6 unwrapped) and the first one
  dialled with a 5-second timeout; at most two redirects followed (Go's
  `CheckRedirect` refuses when `via` already holds 3 requests), each target
  checked again; 8 seconds for the whole exchange; 512 KiB of body; status
  200 and an HTML content type required; the YouTube oEmbed path for
  youtube.com / youtu.be hosts. The page is tokenized as
  golang.org/x/net/html v0.64.0 does (`msgextras/html.rs`, entity table
  generated from Go's by `tools/gen-html-entities.go`) and stops at `<body>` or
  `</head>`; relative image/icon URLs resolve through a port of net/url
  (`msgextras/gourl.rs`).

Nothing in this domain answers 501.

## Proof

- `contract/parity/messages-extras.mjs`, run against both servers on fresh
  databases: **identical** (4061-line output). It covers every handler's
  refusals and successes, saved-list paging and ties, the 500-row cap, the
  read re-check stubs, reminder request-id replays and conflicts, the delivery
  worker (seeded past-due channel and DM rows, a cancelled and a future one;
  the notification rows compared column by column), search filters, escaping,
  permission scoping, encrypted rows, paging and a missing author, and every
  link preview validation, cache hit, cached failure and SSRF refusal. A
  loopback listener proves no fetch reaches it. Error bodies are compared with
  their key order (whether a correlation id is present).
- Rust unit tests (`cargo test`): `preview::tests::matches_go_vectors` checks
  101 vectors printed by Go (`tools/preview-vectors.go`, which copies
  `parseOGMetadata`, `readAttrs` and `isPrivateIP` verbatim): OG parsing over 33
  pages, 20 cache keys, 20 reference resolutions, 28 addresses.
  `reminders::tests::stable_ids_match_go` checks the reminder id
  (`uuid.NewSHA1`) against `tools/reminder-uuid-vector.go`. Local-socket tests
  cover a successful fetch (Content-Length and chunked), redirects, refusals,
  non-200, non-HTML, missing title, the client timeout and the oEmbed decode.

## Known differences

- **Channel permission cache.** No longer a difference. Go resolves channel
  permissions through `permCacheTTL = 30s` (and the 5-second gate cache),
  invalidated only by writes made through the server. Rust has the same
  caches now (`perf.md`): Saved (create and the read re-check) and
  `Reminder.Create` read through `permcache::channel`, and Search resolves
  uncached, as Go's pass-through does. The parity script's three `settle()`
  waits (31 s each) were written when Rust had no cache; the script still
  has them.
- **Link preview fetch:** no `Accept-Encoding: gzip` (Go's transport asks for
  gzip and decodes it; Rust sends no Accept-Encoding, so the bytes parsed are the
  same); TLS roots are the webpki (Mozilla) set, not the system store; host
  names are not converted to punycode (Go's resolver would look up an IDN
  through IDNA); the fetch runs on a blocking thread with its own HTTP/1.1
  client (no keep-alive, no proxy, no HTTP/2).
- **`PREVIEW_STOPPING`** is mapped in the handler but practically
  unreachable: Rust has no preview `Stop()` on shutdown. A flight is aborted
  only when its last waiter has gone.
- **Panics** in the preview worker are not turned into 500
  `PREVIEW_INTERNAL`: a panic on the fetch thread would answer 502
  `PREVIEW_UPSTREAM`.
- **Logs:** the 5xx diagnostics rows and the `service.link_preview`,
  `service.saved`, `service.search` and `message_reminders` records reach
  `app_logs` since the logging port (`logging.md`).
- **Query values with invalid UTF-8** reach `Search` and `Saved.List` lossily
  (`query_get`); `LinkPreview.Get` keeps the raw bytes, as Go does.

Not covered by the parity script (needs the outside network): a successful
fresh fetch (unit tests only, since Go refuses loopback), and the failure-row
write after a non-refused upstream error (DNS failure, refused connection on a
public address, non-200, timeout), whose code path is shared with the tested
blocked path except for the write.

## Hub calls

The reminder worker's `notification_create` goes to the reminder's user
after the delivery transaction commits (wave 2). The other handlers in this
domain broadcast nothing in Go.

## Shared files changed

- `Cargo.toml`: `rustls` (0.23, `std`/`tls12`/`ring`) and `webpki-roots` (1)
  as direct dependencies; both were already in `Cargo.lock` through sqlx, so no
  new crate is built. tokio gains its `sync` feature.
- `src/main.rs`: `mod msgextras;`, construction and the reminder worker spawn.
- `src/web.rs`: the `msgextras` field in `App` and `Domains`.
- `src/handlers/mod.rs`: 11 `map.insert` lines.
- Visibility only: `auth::handlers::query_unescape`, `messages::{repo, service}`
  modules, `servers::{ChannelPermissions, ChannelPermissions::is_admin,
  ChannelPermissions::effective, Servers::channel_permissions}` are now
  `pub(crate)`.
