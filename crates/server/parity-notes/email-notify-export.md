# E-mail, notifications, data export: parity notes

Branch `server/p2-email`. New modules: `src/email/`, `src/notifications/`, `src/export/`.

## Ported

Handlers:
- `Notification.List`, `Notification.Count`, `Notification.MarkRead`, `Notification.MarkAllRead`
- `EmailUnsubscribe.Confirm` (GET, public), `EmailUnsubscribe.Unsubscribe` (POST form, public), with
  their own limiter (20 per 5 minutes per IP), the security headers, and the html/template output
- `Personalization.Recommendations`
- `DataExport.Create`, `DataExport.Get`, `DataExport.Download`, `DataExport.DownloadAttachments`
  (the JSON document: 23 sections typed as database/sql + pgx scan into `any`, the account block,
  own music queue items, MarshalIndent output; replacement of the previous export, the 24 h expiry,
  the attachment payload row). DownloadAttachments serves an archive file a Go instance built.
- The expired-row part of `DataExport.PurgeExpired`, at startup (after the notification purge) and
  in the hourly maintenance sweep.
- `EmailVerification.Request` now gets past its refusals: it reserves the hashed proof (20 minutes)
  and sends the link (was 501 with a provider configured). A failed send answers
  503 `EMAIL_DELIVERY_FAILED`.
- `Auth.ForgotPassword` with a provider configured: lookup by e-mail and then username, 90 s
  cooldown, old/expired token cleanup, the token row, the reset e-mail; failures still answer 200
  and log `AUTH_RECOVERY_FAILED`.

E-mail plumbing:
- Resend sender (`email/resend.rs`): `RESEND_BASE_URL` (default `https://api.resend.com/`),
  `POST emails`, the resend-go 3.17.0 headers (User-Agent, Bearer key with spaces and `'` trimmed,
  Idempotency-Key on queued sends), the json.Encoder body (HTML-escaped, trailing newline), 409
  `invalid_idempotent_request`, 60 s client timeout. HTTPS uses rustls (already in the lock) with
  webpki-roots.
- Templates copied byte for byte from email.go and verification.go (`email/templates.rs`).
- Delivery queue worker (`email/delivery.rs`): every minute, first batch at start, 45 s batch
  timeout; claims, eligibility (DM, friendship, server event context), attempts table, unsubscribe
  footer and token, retries, expiry cancellation.

Background jobs started in main.rs:
- EmailDelivery (1 min), FriendAnniversaryWorker (15 min, 10 s per drain, 20 pages of 100),
  ServerEventWorker (15 s, 10 s per drain). Each runs its first drain at start, as in Go.

`AccountDeletionStatus.Get` and `ProfileShowcase.GetPublic` were already served before this branch.

## Parity scripts

Both run with Postgres up (port 61536), Go on 9190, Rust on 9191.

- `contract/parity/notifications.mjs`: list pages and the cursor, unread filter, limits, actor
  objects, invalid payloads, the DM badge rule, reads of other users' rows, read/read-all, counts,
  recommendations (off, on, each nudge, a bad preference type giving 500), and the startup drains of
  the anniversary and server event workers (inbox rows, decision rows, deliveries, the e-mail job).
  **Result: identical.**
- `contract/parity/email.mjs`: a fake Resend server on 127.0.0.1 (no external calls). Forgot
  password (e-mail, username, unknown, no address, cooldown, provider failure), verification
  request (ok, cooldown, provider failure), the delivery worker on five queued jobs (delivered,
  ineligible, failing provider, unverified, expired), the unsubscribe page, form, error bodies,
  HEAD, size limit, reuse and the rate limit. Captured provider requests are compared with tokens
  masked. **Result: identical except `Accept-Encoding`** (below).
- `contract/parity/export.mjs`: the document over seeded rows (text, integers, times, NULLs, HTML
  characters, music queues), job JSON, download headers, other users, bots, replacement, expiry,
  the startup purge. **Result: identical except the `withAttachments` key** (below).

## Known differences

- Provider requests: Go's net/http adds `Accept-Encoding: gzip` and unzips the answer itself. The
  Rust client sends no `Accept-Encoding` (it has no gzip decoder, and no new crate was added), so
  the provider answers uncompressed. Everything else in the request is byte-identical.
- The Rust client sends HTTP/1.1 with `Connection: close` and does not follow redirects. The
  Resend API does not redirect `POST /emails`.
- Proxies: like Go, the client honours `HTTPS_PROXY`/`HTTP_PROXY` (read once; never for localhost
  or loopback hosts) and `NO_PROXY` (`*`, hosts and domains; ports and CIDR entries are not
  interpreted). Only `http://` proxies without credentials are supported; any other proxy setting
  fails the send instead of bypassing the proxy.
- Data export with attachments: Create stores `attachment_status` "pending" exactly as Go does, but
  the archive worker that Go then runs (sqlite_data_export_archive.go: storage checks, byte budget
  reservations, leases, zip building, `StartPendingArchives` at startup and in the sweep) is not
  ported. On Rust the job stays "pending" with `attachments_ready` false. In the harness Go moves
  it to "failed" / `archive_unavailable`, because the upload files do not exist. Users without
  attachments are unaffected. PurgeExpired's lease recovery and stale archive file removal also
  belong to that worker and are not ported.

## HUB TODOs (Go broadcasts that the Rust code only marks)

- `src/notifications/mod.rs:140`: `notification_read` `{ids:[id], all:false, unread_count, badge_unread_count}` to the user
- `src/notifications/mod.rs:160`: `notification_read` `{ids:[], all:true, unread_count:0, badge_unread_count:0}` to the user
- `src/notifications/server_events.rs:258`: `notification_create` (the server event notification) to the recipient
- `src/email/anniversary.rs:263`: `notification_create` (the friend anniversary notification with its actor) to the recipient

## Still 501, and why

- No handler. The attachment archive worker is not ported (see Known differences).
- `EmailCampaign.CreateDraft`, `Preview`, `Publish`: not ported. They sit behind `Gate::AuthAdmin`,
  which still answers 501 in web.rs, so a port could not be reached or compared yet.
