# Group DMs and E2EE devices

Branch `server/p2-groups`. Modules `src/groups/` and `src/devices/`.

## Ported

- **Devices:** `Device.Register`, `List`, `Delete`, `UploadPrekeys`,
  `UpdateSignedPrekey`, `GetPrekeyCount`, `ListPublicDevices` and
  `GetPrekeyBundles`.
- **Group DMs:** `GroupDM.Create`, `List`, `Get`, `Update`, `AddMember`,
  `RemoveMember`, `Leave`, `ListMessages` (history, `before`, `around`),
  `SendMessage` (JSON), `EditMessage`, `DeleteMessage`, `ToggleReaction`,
  `MarkRead`, `MarkUnread`, `SetMuted`, `ListPinnedMessages`, `PinMessage`,
  `UnpinMessage`, `GetSendOutcome`, `CancelSend`, `ReconcileSend` and
  `CallToken` (see below).
- **Group device roster:** `GroupDMDeviceRoster.Get`, through the shared
  `devices::read_roster` / `key_revision` (Go's `readDeviceRoster`, which
  the 1:1 DM roster uses too).
- **Rate limiters:**
  - `limiters.DMMessage` (10 per 5 s) is `app.groups.message_limiter`. Go
    shares this instance with 1:1 DM sends, so the DM port should use the
    same one.
  - `SocialAction` is `app.social.limiter`.
  - `Upload` is `app.messages.upload_limiter`.

## Checks Go does and does not make

- **Device keys:** Go checks no key format: no base64 variant and no byte
  length. The only checks are these:
  - the required fields after TrimSpace;
  - the display name's 64 runes and its steering characters;
  - a non-blank public key per uploaded one-time prekey.
- **Request decoding:**
  - Device bodies use plain `json.Decoder.Decode`: unknown keys are allowed
    and trailing data is ignored.
  - Group bodies use `decodeGroupJSON`: 2 MiB at most, unknown fields
    refused, nothing but whitespace after the value.
  - Both keep encoding/json v1's slice reuse for repeated keys.
  - The decoding is checked against vectors from Go itself:
    - `tools/device-decode-vectors.go` covers device bodies and roster key
      revisions;
    - `tools/group-vectors.go` covers `ParseReactionEmoji` and the send
      request hash.

## Background jobs

There are none to port. Go has no group or device worker. Delivery is a
hub broadcast after commit, and the inbox rows of a group message are
written inside the send transaction, which is ported.

The following reads exist only to feed the hub. They are skipped because Go
only logs their failures:
- `DeliverCommittedGroupNotifications`;
- the inbox refresh (`NotificationUnreadSummary`);
- `broadcastReadStates`;
- the device service's server list and prekey levels.

`broadcastGroup` is different, because its read failures fail the request.
Its reads are kept: the group, the members, and each member's read state.

## Not ported (501)

- **Multipart group sends** (files) answer 501 after the message and upload
  limiters. They wait for the uploads domain.
- **`GroupDM.CallToken`** ports every refusal Go makes before the token:
  - membership (404);
  - LiveKit not configured (500, "group calls are not configured");
  - the key epoch range;
  - the user lookup.

  Minting the LiveKit JWT and the media passphrase answer 501 until voice
  is ported.
- **E2EE key backups and channel group sessions** (`E2EE.*`) are a separate
  handler group and are not in this slice.

## Known differences

- **Prekey ties:** bundles take the oldest one-time prekey by `created_at`.
  Rows with equal `created_at` go in whatever order the Postgres plan
  returns, on both servers.
- **Member order:** members are ordered by `(joined_at, user_id)`. Members
  added in one transaction tie on `joined_at`, so the order, and the next
  owner on leave, follow the random user ids. The parity script therefore
  checks each list against the database order and then compares the lists
  sorted by name.

## Parity

- `contract/parity/devices.mjs`: identical.
- `contract/parity/groups.mjs`: identical. It runs every handler above
  except multipart sends. It seeds friendships, preferences, devices,
  attachments (which only multipart sends create) and committed send
  operations, then checks the 50-pin and 10-member caps and the database
  rows the run leaves.
