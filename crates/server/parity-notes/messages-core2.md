# Channel messages, slice 2 (branch `server/p2-msg-core2`)

## Ported

All of it is in `src/messages/`, in new files. `delivery.rs`, `service.rs`, `repo.rs` and `handlers.rs` are unchanged.

- **The channel message notification worker** (`notify_worker.rs`) ports `services/channel_message_notification_worker.go` and the PostgreSQL branch of `repository/sqlite_channel_message_notification_queue.go`:
  - **NextBatch:** the fairest due job, then a page of up to 100 opted-in members. They are ordered by user id, after the cursor, not the author, and not deleted.
  - **GetMany:** filtered preferences. A malformed document, or one the filter refuses, is read as `{}`, which means opt-out. A NULL `updated_at` fails the read, as Go's scan into a string does.
  - **Go-side decode:** the preferences are decoded as `json.Unmarshal` would decode them into `channelNotificationPreferences` (`prefs_decode.rs`). Keys fold case, a later key wins, and a type error means skip the member.
  - **SuppressedRecipients:** channel or parent mutes, server mutes, blocks in either direction, and `ignoredUsers`.
  - **CommitBatch:**
    - it runs in READ COMMITTED;
    - it takes the shared fence 7341982002, then the server fence, then the sorted `user:` fences;
    - the cursor moves by compare-and-swap on `last_batch_at`, read as text and bound back as a timestamptz;
    - `channelReadAccessInTx` rechecks the ACL against a thread's parent;
    - the inserts use the stable ids `channel-message-<sha256(json.Marshal(["channel",user,channel,message]))>`;
    - the job is deleted on its last page.
  - **FailBatch:** backoff of `min(300, 2^min(attempts,8))` seconds.
  - **Polling:** an idle poll of 200 ms that doubles to 5 s while idle, with 15 s per batch. It is started in `main.rs`.
  - **No broadcast.** On PostgreSQL Go publishes through the outbox (the `channel_notification_event` trigger), so the worker never broadcasts.
- **`Reaction.Toggle`** (`reactions.rs`):
  - emoji validation in Go's order;
  - custom emojis through `EmojiService.ResolveForReaction`; an unresolvable one can only be removed, and when nothing is removed the answer is "unknown emoji";
  - the `animated` flag is a BIGINT; a value other than 0 or 1 is a 500, as Go's `driver.Bool` scan gives;
  - the timeout gate and the read permission;
  - the reaction inbox row, created only when the author can read the channel and their `notifications.reactionMode` decodes to `"all"`. It uses Go's `CreateReactionIfAbsent` SQL, the stable id `reaction-<sha256>` and a payload marshalled with HTML escaping.
- **Pins** (`pins.rs`): `Pin.ListPins`, `Pin.Pin` and `Pin.Unpin`.
  - The limit is 50 pins per channel.
  - The list's message is the bare joined row (no attachments, `null` mention, role-mention and reaction lists).
  - A second pin of the same message is a 500, as in Go: PostgreSQL's unique-violation text never matches the "UNIQUE constraint" Go looks for.
- **Read state** (`reads.rs`): `ReadState.MarkRead`, `MarkUnread`, `MarkAllRead` and `GetUnreads`, using the numeric watermark SQL of `postgres_read_state.go`.
  - As in Go, MarkRead checks neither the server nor the caller's permission.
  - MarkUnread on a missing channel answers 404 "failed to get channel for permission resolution: not found".
- **Threads** (`threads.rs`): `Thread.Create`, `Thread.List`, `Thread.Get` and `Thread.SetArchived`.
  - The `expected_user_id` guard answers 409 with `THREAD_ACCOUNT_MISMATCH`.
  - Any lookup failure on the parent, thread or starter is a 404.
  - A second thread on the same starter is a 500 (the unique index).
  - The list puts `reply_count` after `archived_at`, and answers `{"threads":null}` when there are none (Go's `scanRows` leaves the list nil).
  - Archiving stores `now` cut to the microsecond and re-archiving resets it. Archive or unarchive is allowed for a message manager or the starter's author.

## Proof

`contract/parity/messages-core2.mjs` was run on Go (9110) and Rust (9111) and gave **identical** output, 2664 lines. It covers:

- **Notification worker:**
  - 110 seeded members, so a job crosses the 100 page boundary;
  - malformed, string, case-variant and duplicate-key preferences, and a non-object document;
  - `ignoredUsers` as a non-object, with a non-bool value, ignoring the author, and ignoring someone else;
  - a channel mute (it applies to the thread too), an expired mute and a server mute;
  - blocks in both directions, a deleted account, and a member with no role;
  - a mention row that suppresses the system row;
  - a thread message and a hidden channel.

  Every `system` row's id is checked against the sha256 identity, and the jobs table drains to 0.
- **Reactions:** every refusal, toggle and re-add (no duplicate inbox row), `a&b` and custom-key escaping, remove-only, and the bad animated flag.
- **Pins:** the 50-pin limit, the seeded list, and every refusal.
- **Read state:** every path above.
- **Threads:** every path above.

`messages.mjs` and `path-ids.mjs` (which picks up the new routes) were also re-run on both servers. Both are identical.

## Known differences

- **No queue waker.** Go also wakes the worker from PostgreSQL `LISTEN` (`channel_message_notification_jobs_wake`). Rust relies on the idle poll alone, so a job can wait up to 5 s after an idle stretch.
- **No permission cache.** Go caches channel permissions for 5 s; Rust resolves them on every request (as elsewhere in the crate).
- **No FailBatch scenario.** The parity script does not force a FailBatch. The backoff SQL is Go's verbatim.

## HUB TODOs (nothing is called)

| Location | Event | Audience |
|---|---|---|
| `src/messages/pins.rs:260` | `message_pin` (the pin with its message) | the server's online members who can read the channel |
| `src/messages/pins.rs:291` | `message_unpin` `{message_id, channel_id}` | the same |
| `src/messages/reactions.rs:251` | `reaction_update` `{message_id, channel_id, reactions, actor_id, message_author_id, added}` | the server's online members who can read the channel |
| `src/messages/reactions.rs:346` | `notification_create` (the row with its actor) | the message author |
| `src/messages/threads.rs:140` | `channel_create` (the thread) | `broadcastVisibleChannel` viewers |
| `src/messages/threads.rs:282` | `channel_update` (the thread) | `broadcastVisibleChannel` viewers |

## Still 501

Nothing in this scope. The DM and group-DM reaction, pin and read routes belong to the DM agent.

## Shared files touched

- `src/handlers/mod.rs`: 12 `map.insert` lines.
- `src/main.rs`: one `messages::notify_worker::start(pool.clone())` line.
- `src/messages/mod.rs`: the `mod` lines.
