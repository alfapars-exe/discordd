# WebSocket game activity and game join (branch `server/w3-game`)

Module: `crates/server/src/game/`. This closes the last HUB TODO of
`voice-gaps.md` (item 3).

## Ported

| Go | Rust |
| --- | --- |
| `services/game_activity_service.go` (sources per user and physical connection, sequences, incarnations, 90 s lease, newest-live selection, grants, per-target revisions, published state, Snapshot, Connect/Disconnect, reconcile over self + accepted friends + members of each of the target's servers, MembershipAdded/Removed, ServerDeleted, RelationshipChanged, PolicyChanged, `ExpireAndReconcile` with its 32-target cursor) | `game/activity.rs` |
| `services/game_activity_privacy.go` (CanView, CanPublish, the settings reader, server overrides, the join-time audience snapshot) | `game/privacy.rs` |
| `services/game_activity_transition.go` | `activity.rs` (`selected_transition`) |
| `services/game_join_service.go` (offers bound to connection + source incarnation, 90 s TTL, tickets of 32 random bytes in base64url, sha256 keyed, 30 s TTL capped by the offer, 4096 offers / 8192 tickets / 8 per viewer, `game_join_offer_state`) | `game/join.rs` |
| `services/game_join_policy.go` (account gates, CanView, both users' join preferences and ignored users, friend or voice admission with the voice recheck under the voice lock, VIEW_CHANNEL + CONNECT) | `game/join.rs` (`authorize`, `Admission`) |
| `models/game_join_recipe.go` (`DecodeCS2SteamJoinRecipe`) | `game/recipe.rs` (tests read `testdata/cs2-join-parity.json`) |
| `ws` event round trip (`json.Marshal(event.Data)` then a typed decode) for `game_activity_update` and `game_join_offer` | `game/wire.rs` |
| `ws/client_presence.go` handlers, `QueueGameActivityUpdate`, the per-connection activity sequence | `hub/inbound.rs` |
| Hub: `GameActivityEpoch`, `HasGameActivityConnection`, `ValidateGameActivityConnection`, `WithGameActivityConnection`, connect/disconnect/snapshot callbacks, presence-change callback | `hub.rs`, `hub/conn.rs` |
| `GameJoin.Targets/Mint/Consume` over the live service (410 `GAME_JOIN_EXPIRED`, `Cache-Control: no-store` on mint and consume) | `media/game_join.rs` |
| Worker: the 10 s expiry/reconcile ticker | `game::start` |

Physical connection ids are the hub's existing `Client.id` (from its
connection counter).

Hooks wired: `Hub::membership_added/removed`, `server_deleted`,
`relationship_changed` (already called by servers, members, friends and
blocks at Go's call sites) now feed the service; presence goes through
`client_presence` (any offline update) and `commit_presence_visibility`;
`users::update_preferences` calls PolicyChanged before
`preferences_changed`, as Go's PreferencesService does.

Lock order is Go's: target lock (64 FNV-32a stripes, async) → activity
state → hub lock; join: voice lock → hub lock → join state. No std mutex
is held across an await.

## Parity script

`contract/parity/game.mjs`: seven WebSocket clients on a fresh database;
publish, renew (nothing sent), rename, seven invalid payloads, a new
tab's snapshot, a second tab with a newer game and the fallback when it
closes, nine `game_join_offer` cases (bad epoch, bad request id, bad
recipe, unknown field, stale source, a revision rounded by float64, a
fraction, accepted, renewed, replayed), targets / mint (wrong revision,
non-friend, voice context without voice, self) / consume (another
session, another user, expected-user mismatch, short ticket, success,
re-consume, a ticket consumed after its 30 s: 410 `GAME_JOIN_EXPIRED`),
an offer retired by a newer tab, fallback, renewal and
withdrawal, then the privacy revocations: server override off and on,
sharing off and on, invisible and visible, block, unfriend, kick, server
delete, a cleared game, a lease left to lapse (the 10 s worker clears it
after 90 s) and the host disconnecting. Frames are compared
per client per step; revisions are checked to increase per (client,
target) and then masked; epochs and times are masked by shape. The sends
respect the 3-per-10 s limiter so none is dropped.

Result: Go (9270) and Rust (9271) outputs are byte-identical.

Also run, Go vs Rust, all identical: `ws.mjs`, `media.mjs`, `voice.mjs`,
`admin.mjs`, `startup.mjs`, `hub-rest.mjs`, `friends.mjs`,
`voice-gaps.mjs`, `applog-copy.mjs`.

## Known differences

- Go hands out the per-target revisions in map iteration order, so the
  absolute revision values of `game_activity_update` frames can differ
  between runs; only their per-viewer monotonicity is compared. Rust
  visits candidates in sorted order.
- Not exercised by the script: the positive voice-context join (it needs
  a LiveKit-backed voice join; the denial path is covered), and the
  capacity limits (4096 / 8192 / 8 per viewer).
- `game/privacy.rs` reads the game settings from the preferences JSON
  itself rather than through `users/prefs.rs` (same rules as Go's
  `readGameActivitySettings`, tested against the same cases).

## HUB TODOs

None left for game activity. The table row that `voice-gaps.md` had for
`game_activity_update` / `game_join_offer_state` was done by this branch;
that note now points here.

## 501s

None added.
