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
  the attachment payload row). On this branch DownloadAttachments could only serve an archive a
  Go instance had built; the Rust archive worker came later (`w2-misc.md`).
- The expired-row part of `DataExport.PurgeExpired`, at startup (after the notification purge) and
  in the hourly maintenance sweep. The archive part came with the worker (`w2-misc.md`).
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
  masked. **Result on this branch: identical except `Accept-Encoding`.** That difference was
  closed later (`w2-misc.md`: the client sends `Accept-Encoding: gzip` and decodes gzip answers).
- `contract/parity/export.mjs`: the document over seeded rows (text, integers, times, NULLs, HTML
  characters, music queues), job JSON, download headers, other users, bots, replacement, expiry,
  the startup purge. **Result on this branch: identical except the `withAttachments` key.** That
  difference was closed later by the archive worker (`w2-misc.md`).

## Known differences

- The Rust client sends HTTP/1.1 with `Connection: close` and does not follow redirects. The
  Resend API does not redirect `POST /emails`.
- Proxies: like Go, the client honours `HTTPS_PROXY`/`HTTP_PROXY` (read once; never for localhost
  or loopback hosts) and `NO_PROXY` (`*`, hosts and domains; ports and CIDR entries are not
  interpreted). Only `http://` proxies without credentials are supported; any other proxy setting
  fails the send instead of bypassing the proxy.

Closed since this note was written:

- `Accept-Encoding`: the client now sends `Accept-Encoding: gzip` and unzips the answer, as Go's
  net/http does (`email/resend.rs`, `w2-misc.md`).
- Data export with attachments: the archive worker, the lease recovery and the stale archive file
  removal of PurgeExpired are ported (`export/archive.rs`, `w2-misc.md`).

## Hub calls

Done (`hub-rest.md`): `notification_read` after MarkRead and MarkAllRead, and `notification_create`
from the server event worker and the friend anniversary worker, each after its delivery commits.

## Still 501

Nothing. `EmailCampaign.CreateDraft`, `Preview` and `Publish` were ported later (`w2-misc.md`).
