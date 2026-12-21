# Wave 2: miscellaneous handlers (branch server/w2-misc)

## Ported

**Handlers (Go names)**
- E2EE: `UpsertKeyBackup`, `GetKeyBackup`, `DeleteKeyBackup`, `CreateGroupSession`, `GetGroupSessions`, `GetSenderKeyRecipients` (`src/e2ee/`). The group-session limiter and the `group_session_new` event are ported, and the expired-session sweep is in the hourly sweeper.
- SpamInbox: `List`, `Record`, `Dismiss`, `Restore`, `Decisions` (`src/spam/`), with the `spam_decision` event.
- `Admin.HardDeleteUser`, `Admin.AdminDeleteServer`, `Badge.UploadBadgeIcon` (`src/admin/hard_delete.rs`, `src/admin/badge_icon.rs`).
- `Auth.RemoveApplication`, `Auth.TransferServerOwnership` (`src/ownership/`). `admin.md` still lists `Auth.RemoveApplication` as unported; that note is out of date.
- `Diagnostics.Report` (`src/diagnostics/`).
- `EmailCampaign.CreateDraft`, `Preview`, `Publish` (`src/campaign/`), on top of the merged e-mail module.
- `d.botHandler.Create`, `List`, `Revoke`, `RequestTransfer`, `ListIncomingTransfers`, `ResolveTransfer` (`src/bots/`).

**Background jobs**
- The data-export attachment archive worker (`src/export/archive.rs`; Go's `sqlite_data_export_archive*.go`). It does the following:
  - claims pending exports under a 2-minute lease, with a 40 s heartbeat;
  - reserves bytes in the global budget (`DATA_EXPORT_MAX_ARCHIVE_BYTES`, `DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES`);
  - writes a stored ZIP byte for byte as `archive/zip` does, with data descriptors, the 0x5455 extended timestamp and the `MarshalIndent` manifest;
  - publishes the archive, or fails it with Go's reason codes.
- `PurgeExpired` now covers the archive too:
  - it recovers expired leases (`worker_interrupted`);
  - it removes stale `.zip` and `.tmp-` files and abandoned reservations;
  - it then restarts pending work, as `StartPendingArchives` does.
- A new export that has attachments kicks the worker.

**Fixes**
- The auth gate no longer resets the connection on an unauthenticated multipart POST. `web.rs` `finish_unread` drains up to 256 KiB of an unread body, as net/http does. Beyond that it answers with `Connection: close`. Router 404, redirect and 405 answers are drained the same way.
- Resend requests send `Accept-Encoding: gzip` and decode gzip answers with `flate2`, which was already in `Cargo.lock`.
- Resend error text mirrors resend-go `handleError`. Diagnostics failures are wrapped as "failed to send diagnostics report: …".

## Parity scripts

The scripts below were added or extended. All give the SAME result on Go and Rust.

| Script | What it covers |
| --- | --- |
| `e2ee.mjs` | E2EE backups and sender keys |
| `spam.mjs` | spam inbox |
| `gate-body.mjs` | auth gate with an unread body |
| `wsclient.mjs` | helper used by the other scripts |
| `admin-delete.mjs` | admin hard deletes |
| `ownership.mjs` | server ownership transfer and application removal |
| `diagnostics.mjs` | diagnostics reports |
| `campaign.mjs` | e-mail campaigns, with a fake Resend inside the script |
| `bots.mjs` | bot accounts and ownership transfers |
| `export.mjs` (extended) | archive success, missing file, size mismatch, replacement, quota, and startup recovery after a restart |

These existing scripts were re-run and give SAME: `admin`, `admin-badges-users`, `admin-feedback`, `email`, `export`.

`path-ids` gives DIFF, as it did before this branch. Neither difference is in this scope:
- The group-DM message PATCH: Go answers 429 "too many messages", Rust answers 500.
- One 31-vs-30 clock-tick line.

## Known differences
- Diagnostics:
  - A timeout logs a bare "context deadline exceeded"; Go prefixes `Post "<url>": `.
  - An Immutable send error is not wrapped.
  - Go's `Stop()` is not mirrored.
- Archive worker:
  - A malformed `DATA_EXPORT_MAX_*` value keeps the default, where Go refuses to start.
  - There is no zip64, so archives over 4 GiB are not supported.
  - The overlap check between the upload and archive directories uses `canonicalize`.
  - The worker is a process-wide `OnceLock`, and `StopArchiveWorker` is not mirrored on shutdown.
- Hard delete: the voice disconnect and the music-runtime anonymization are not ported, because those subsystems are not ported.
- Bots: `Create` answers Go's 500 when a username rule fails, which comes from a plain error passed to `pkg.Error`. Go returns the same 500, so the behaviour matches.

## HUB TODOs
- None new. Events go through `crate::hub::publish`: `group_session_new`, `spam_decision`, and bot disconnects on revoke and on an accepted transfer.

## Still 501
- Voice/LiveKit and music (owned by other agents): the 7 admin LiveKit handlers, `LiveKitWebhook.HandleWebhook`, `Music.*`, `Voice.ScreenShareToken`, `Voice.Token`, `Voice.VoiceStates`.
- In scope but not ported, for lack of time:
  - the application registry: `PutManifest`, `ListManifests`, `Install`, `ListInstallations`, `ListAvailableActions`, `RevokeInstallation`, `InvokeAction`, `InvokeTest`, `CompleteInvocation`, `GetInvocation`;
  - the game grants: `RegisterGameIdentity`, `PutGameGrant`, `ListGameGrants`, `RevokeGameGrant`;
  - the landing-page file server (`landingHandler`, GET `/static/landing/`).
