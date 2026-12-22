# Hub calls of the REST domains (social, users, auth, admin, notifications, email, uploads)

Branch `server/w2-hub-rest`. Parity: `contract/parity/hub-rest.mjs`. Run it once per
server and diff the two outputs. It opens raw WebSocket clients (as `ws.mjs`
does), compares the frames each recipient gets per step (a sorted set; ids,
seq and times masked by shape), and checks that a revoked session's socket is
closed with 4001 `session_revoked` within 1.5 s of the REST call. Without the
explicit disconnect, the 30 s ping revalidation would close it much later.

## Ported (Go call → Rust call site)

| Go | event / call | audience | Rust |
| --- | --- | --- | --- |
| friendship SendRequest | `notification_create`: the friend_request row with `actor` = the sender | target | `social/mod.rs` send_request (`notifications::push::created_json(.., true)`) |
| friendship Accept / acceptExisting, Decline | `notification_read` `{all:false, badge_unread_count, ids, unread_count}` (settleRequestNotifications) | the recipient | `social/mod.rs` settle_friend_request → `notifications::push::settle` |
| dmService.AcceptPendingChannels | `dm_request_accept` `{"dm_channel_id"}`, then a settle per member | both members | `social/mod.rs` accept_pending_dm |
| friendship DeclineRequest | `friend_request_decline` `{"id","user_id"}` | the other party | `social/mod.rs` decline_request |
| friendship RemoveFriend | `friend_remove` `{"user_id"}` | target | `social/mod.rs` remove_friend |
| block BlockUser | `friend_remove` (when a friendship was removed), `user_block` `{"blocked_user_id","user_id"}` | target; blocker and target | `social/mod.rs` block |
| block UnblockUser | `user_unblock` `{"unblocked_user_id","user_id"}` | blocker | `social/mod.rs` unblock |
| preferences Update | `preferences_changed` `{"user_id"}`; `profile_audience_invalidated` `{"user_id"}` when privacy.profileAudience is in the update | user; the viewers of the old and the new audience | `users/mod.rs` update_preferences |
| member UpdateProfile | `profile_audience_invalidated` to the current audience (after member_update) | ListProfileAudienceViewers | `users/profile.rs` update_profile, `Users::audience_viewers` |
| profileUpdateNotifier | `notification_create` (system, `{"action":"profile_update"}`, `actor` null) | each friend who wants it | `users/profile.rs` notify_profile_updated |
| notification MarkRead / MarkAllRead | `notification_read` `{ids:[id]…}` / `{all:true, badge_unread_count:0, ids:[], unread_count:0}` | user | `notifications/mod.rs` |
| ServerEventWorker | `notification_create` (server_id set, no actor) after the delivery commits | recipient | `notifications/server_events.rs` deliver |
| FriendAnniversaryWorker | `notification_create` (with the actor) after the delivery commits | recipient | `email/anniversary.rs` deliver |
| badge AssignBadge / UnassignBadge | `badge_assign` `{"user_badge","user_id"}` / `badge_unassign` `{"badge_id","user_id"}` | everyone (BroadcastToAll) | `admin/badges.rs` |
| adminUser PlatformBanUser | `DisconnectUser` after the ban (and the optional message delete) | target | `admin/users.rs` ban |
| emoji / sticker Create, Update, Delete | `server_emoji_*` / `server_sticker_*` (the row; delete `{"id","server_id"}`) | server | `uploads/expressions.rs` |
| server UpdateIcon | `server_update` (the server JSON) | server | `uploads/avatar.rs` update_icon |
| auth EndSession, Logout (bound session) | `DisconnectSession` after the revoke | that session | `auth/mod.rs` end_session, logout_refresh |
| auth RevokeSession / RevokeOtherSessions | `DisconnectSession` per revoked id | those sessions | `auth/account.rs` |
| auth RevokeAllSessionsVerified (logout-all), ChangePassword, ResetPassword, DisableAccount | `DisconnectUser` (afterBoundSessionRevocation) | user | `auth/mod.rs`, `auth/account.rs` |
| auth refresh-token reuse | `DisconnectUser` when RevokeAll succeeded | user | `auth/mod.rs` refresh |
| auth DeleteAccount | `DisconnectUser`, then `group_dm_refresh` `{"reason":"membership_changed"}` to everyone | user; all | `auth/account.rs` delete_account |

Go `map[...]` payloads are built with sorted keys. `notifications::push` holds
the shared frames (`read`, `create`, `settle`, `created_json`). A notification
frame is the stored row read back inside the same connection or transaction:
`read_at` is null, `created_at` is the stored time in UTC RFC3339Nano, and the
actor is joined only where Go sets `Actor`.

Checked: every `hub.Broadcast*`, `hub.DisconnectUser`, `DisconnectSession`,
`disconnecter.` and `broadcastNotification*` call under server/services and
server/handlers was mapped to its route. The ones whose Rust code lives in
these directories are all in the table above. The MFA paths, change e-mail,
admin unban and set-admin, feedback and report status, user notes and the
profile showcase have none. Calls whose routes are elsewhere were not ported
on this branch and are done now: devices, DMs, groups, messages and reminders
(multipart-sends.md), media labels (voice.md), the spam inbox, server
ownership transfer, admin server delete, admin user delete and application
removal (w2-misc.md), bot revoke and transfer (w2-misc.md). Still open: the
online-friend notifier (driven by the hub's presence, not ported, see
`hub/presence.rs`). `UpdatePresence` has no caller in Go.

## Parity result

`hub-rest.mjs`: identical against Go (ports 9210/9211). Frames that carry
`dm_sequence` (the durable DM outbox: the trigger-written
`dm_channel_status_change` and the dm_request `notification_create` that
accepting a friend with a pending DM produces) are filtered out by the
script. When it was written the Rust DM worker did not publish. It does now
(`dms/delivery.rs`, dms.md), and `dms.mjs` compares the DM worker's frames; the filter
in `hub-rest.mjs` was left as it is.

Other scripts run on the same build, at the time: friends, users, profile,
notifications, account, mfa-login, lifecycle, admin-badges-users, admin,
uploads-expressions, server-events and ws were identical. uploads-avatar
(Go's cached user left an old wallpaper file, uploads.md) and email
(`Accept-Encoding: gzip`, email-notify-export.md) showed only their
documented differences; both are closed since (perf.md, w2-misc.md).
path-ids differed only on group-DM routes (rate-limit wording and a 500
where Go answers 429); later notes list only the 30-vs-31-second wording
(files.md). No file of that domain changed here; this was not compared
against a build of the base commit.

Covered: friend request create/accept (with a pending DM and both settles),
decline, cancel, remove; block (with and without a friendship) and unblock;
mark one/all read (also when nothing is unread); preferences with and without
a profile-audience change (friends_only, small_servers, all_servers);
profile updates (with a friend who opted out, with a blocked co-member);
badge assign/unassign (and a failing unassign that sends nothing); emoji and
sticker create/update/delete; server icon; the upcoming-event worker (one
recipient with the in-app notice, one without); one session revoked, other
sessions revoked, logout, logout-all, password change, password reset,
disable, delete (with group_dm_refresh to everyone) and platform ban. Presence
frames in the revocation section are compared as one sorted set after the
8 s offline debounce.

The refresh-token reuse path is covered too: after the 5 s grace a second use of
the rotated token revokes everything, and the user's socket closes.

Not covered by the script: the friend-anniversary worker (it drains at startup
and then every 15 minutes, before a test socket can connect) and more than 512
settled ids. Both use the same helpers as the covered paths.

## Known differences

- Go builds the notification frame from its in-memory struct; Rust reads the
  row back. A read-back failure right after the insert skips the frame in
  Rust, where Go would still send its struct. The anniversary actor's
  `created_at` comes from the row as micros; Go parses `CAST(created_at AS
  TEXT)` and falls back to the zero time when that fails to parse.

Closed since this note was written:

- The game-activity `RelationshipChanged` / `PolicyChanged` calls reach the
  game activity service (game.md).
- Voice disconnects: `hub::publish::disconnect_user` also disconnects the
  user's voice session (voice.md).
- The HTTP user cache and its invalidation are ported (perf.md).

## HUB TODOs left

None. `audit_event` is broadcast from `src/audit.rs` to the online members
who may view the audit log, and the dms, groups, messages and msgextras
spots are done (multipart-sends.md).

## Left 501

Nothing. Admin hard delete of a user and bot/application removal (where
Go also calls `DisconnectUser`) were ported later (w2-misc.md) and call
`publish::disconnect_user`.

## Shared files changed

None outside the task's file list, besides the new script
`contract/parity/hub-rest.mjs`. `notifications/push.rs` is new.
