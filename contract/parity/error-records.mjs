// The one "server error" record a request writes when the database fails
// behind it: the answer, the record on the server's output and its app_logs
// row. A fault is a table that is not there (renamed for the requests and
// put back). The answer never has the cause; the record has Go's text of it.
// Run once per server and diff.
// Usage: node contract/parity/error-records.mjs <server-exe> <port> [all [<regexp> [cold]]]
// `all` breaks every table in turn under every request (about 100 x 170);
// without it a short list of faults runs, one or more per module. A regular
// expression keeps the "table | METHOD path" pairs it matches; the server is
// then started again whenever a rate limit answers, so that every pair gets
// its real answer (the app_logs rows are then not compared: the stop loses the
// last batch). `cold` starts it before every request: nothing is cached.
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import { open } from "./harness.mjs";

const [exe, port, mode, only, cold] = process.argv.slice(2);
const h = await open(exe, port, { env: { LOG_FORMAT: "json" } });
const { q, users, as, call, log } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const dbName = q("SELECT current_database()");

// One psql for the whole run: a docker exec per statement is slow.
const psql = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-q", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "pipe", "pipe"] });
let answer = "", failure = "", turn = 0;
psql.stdout.on("data", (d) => { answer += d; });
psql.stderr.on("data", (d) => { failure += d; });
const sql = async (text) => {
  const mark = `done-${++turn}`;
  psql.stdin.write(`${text}\n\\echo ${mark}\n`);
  while (!answer.includes(mark)) {
    if (psql.exitCode !== null) throw new Error(`psql: ${failure}`);
    await sleep(1);
  }
  answer = "";
};

await h.register(["own", "ann", "bob", "cat"]);
const id = (u) => users[u].id;
const [own, ann, bob, cat] = ["own", "ann", "bob", "cat"].map(id);
q(`UPDATE users SET is_platform_admin=1 WHERE id='${own}'`);
const bot = (await call("POST", "/api/bots", JSON.stringify({ username: "helper" }), as("own"))).json.data.bot.id;
const T = "TIMESTAMPTZ '2025-03-01 00:00:00+00'";
const far = "TIMESTAMPTZ '2099-03-01 00:00:00+00'";
const ALL = (1 << 24) - 1;
// Restored before every fault, so that a request finds the same rows
// whatever the ones before it did.
const fixture = "DELETE FROM group_dm_channels; DELETE FROM friendships;\n" + [
  `servers(id,name,owner_id,created_at) VALUES ('s1','One','${own}',${T}),('s2','Two','${own}',${T})`,
  `server_members(server_id,user_id,joined_at,position) VALUES ('s1','${own}',${T},0),('s1','${ann}',${T},0),('s1','${bob}',${T},0),('s2','${own}',${T},1),('s2','${ann}',${T},1)`,
  `roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES ('own1','s1','Owner','#fff',100,${ALL},0,1,0,${T}),('every1','s1','@everyone','#99AAB5',0,${ALL & ~1},1,0,0,${T}),('r1','s1','Mod','#fff',5,0,0,0,0,${T}),('own2','s2','Owner','#fff',100,${ALL},0,1,0,${T}),('every2','s2','@everyone','#99AAB5',0,${ALL & ~1},1,0,0,${T})`,
  `user_roles(user_id,role_id,server_id) VALUES ('${own}','own1','s1'),('${own}','every1','s1'),('${ann}','every1','s1'),('${bob}','every1','s1'),('${own}','own2','s2'),('${ann}','every2','s2')`,
  `categories(id,server_id,name,position,created_at) VALUES ('k1','s1','Cat',0,${T})`,
  `channels(id,server_id,name,type,position,created_at,category_id) VALUES ('t1','s1','general','text',0,${T},'k1'),('t3','s1','other','text',1,${T},'k1'),('v1','s1','voice','voice',2,${T},NULL)`,
  `messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${own}','hello','2025-03-01'),('m2','t1','${ann}','world','2025-03-02'),('m3','t1','${own}','three','2025-03-03')`,
  `channels(id,server_id,name,type,position,created_at,parent_channel_id,starter_message_id) VALUES ('th1','s1','thread','text',0,${T},'t1','m2')`,
  `reactions(id,message_id,user_id,emoji) VALUES ('re1','m1','${ann}','ok')`,
  `attachments(id,message_id,filename,file_url,file_size,created_at) VALUES ('at1','m1','a','/api/uploads/a',1,${T})`,
  `pinned_messages(id,message_id,channel_id,pinned_by,created_at) VALUES ('p1','m2','t1','${own}',${T})`,
  `invites(code,server_id,created_by,max_uses,uses,created_at) VALUES ('abcdef12','s1','${own}',0,0,${T})`,
  `bans(server_id,user_id,username,banned_by,created_at) VALUES ('s2','${cat}','cat','${own}',${T})`,
  `member_timeouts(server_id,user_id,expires_at,applied_by,reason,created_at) VALUES ('s1','${bob}',${far},'${own}','t',${T})`,
  `server_events(id,server_id,creator_id,name,starts_at,created_at,updated_at) VALUES ('e1','s1','${own}','Party',${far},${T},${T})`,
  `server_emojis(id,server_id,name,display_name,animated,file_url,created_by) VALUES ('em1','s1','one','one',0,'/api/uploads/emojis/e1.png','${own}')`,
  `server_stickers(id,server_id,name,display_name,animated,file_url,created_by) VALUES ('st1','s1','one','one',0,'/api/uploads/stickers/e1.png','${own}')`,
  `soundboard_sounds(id,server_id,name,file_url,file_size,duration_ms,uploaded_by) VALUES ('sb1','s1','s','/api/uploads/soundboard/sb1.wav',3,100,'${own}')`,
  `user_entrance_sounds(id,user_id,name,file_url,duration_ms,size,created_at) VALUES ('en1','${own}','mine','/api/uploads/soundboard/en1.wav',100,3,${T})`,
  `friendships(id,user_id,friend_id,status) VALUES ('f1','${own}','${ann}','accepted'),('f2','${bob}','${own}','pending')`,
  `dm_channels(id,user1_id,user2_id,created_at,status) SELECT 'd1',least('${own}','${ann}'),greatest('${own}','${ann}'),${T},'accepted'`,
  `dm_messages(id,dm_channel_id,user_id,content,created_at) VALUES ('dm1','d1','${own}','hi',${T}),('dm2','d1','${ann}','yo',${T})`,
  `group_dm_channels(id,owner_id,name,call_room_key) VALUES ('g1','${own}','G1','room-g1'),('g2','${own}','G2','room-g2')`,
  `group_dm_members(group_id,user_id) VALUES ('g2','${own}'),('g1','${own}'),('g1','${ann}'),('g1','${bob}')`,
  `group_dm_reads(group_id,user_id) VALUES ('g2','${own}'),('g1','${own}'),('g1','${ann}'),('g1','${bob}')`,
  `group_dm_messages(id,group_id,user_id,ciphertext,sender_device_id,key_epoch) VALUES ('gm1','g1','${own}','x','dev1',1),('gm2','g1','${ann}','y','dev2',1)`,
  `user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,last_seen_at,created_at) VALUES ('ud1','${own}','dev1','D','aWs=','c2s=','c3Br',1,'c2ln',1,${T},${T})`,
  `device_one_time_prekeys(id,device_id,user_id,prekey_id,public_key,created_at) VALUES ('ot1','dev1','${own}',1,'cGs=',${T})`,
  `badges(id,name,created_by) VALUES ('b1','Badge','${own}')`,
  `reports(id,reporter_id,reported_user_id,reason,description) VALUES ('rp1','${bob}','${ann}','spam','d')`,
  `feedback_tickets(id,user_id,type,subject,content) VALUES ('ft1','${own}','bug','s','c')`,
  `notifications(id,user_id,kind,actor_id,payload) VALUES ('n1','${own}','mention','${ann}','{}')`,
  `livekit_instances(id,url,api_key,api_secret,is_platform_managed) VALUES ('lk1','ws://127.0.0.1:1','k','s',1)`,
  `saved_messages(id,user_id,message_id) VALUES ('sv1','${own}','m1')`,
  `message_reminders(id,user_id,source_kind,server_id,channel_id,message_id,due_at) VALUES ('rm1','${own}','channel','s1','t1','m1',${far})`,
  `spam_inbox(user_id,source_kind,channel_id,message_id,revision,reasons) VALUES ('${own}','channel','t1','m2','original','["link"]')`,
  `email_campaigns(id,category,subject,body_text,expires_at,created_by) VALUES ('ec_00000000000000000000000000000001','tips','S','B',${far},'${own}')`,
  `application_game_identities(bot_user_id) VALUES ('${bot}')`,
  `user_notes(owner_user_id,target_user_id,note) VALUES ('${own}','${ann}','n')`,
  `user_cosmetics(user_id,item_id,server_id,reason) SELECT '${own}',id,'','x' FROM cosmetic_items WHERE false`,
].map((s) => `INSERT INTO ${s} ON CONFLICT DO NOTHING;`).join("\n");

// "METHOD path", the body, and the tables to break ("a b"); a request
// without them runs under every table in `all`. A rate-limited request has
// them always.
const S = "/api/servers/s1";
const requests = [
  // servers
  ["GET /api/servers"], [`GET ${S}`], [`PATCH ${S}`, { name: "One" }], ["PATCH /api/servers/reorder", { items: [{ id: "s1", position: 0 }] }],
  ["POST /api/servers", { name: "N", host_type: "self_hosted", livekit_url: "wss://lk.example.com", livekit_key: "k", livekit_secret: "s" }, "servers server_members roles user_roles categories channels livekit_instances"],
  ["POST /api/servers/join", { invite_code: "abcdef12" }, "invites servers bans server_members roles user_roles", "cat"],
  [`POST ${S}/leave`, undefined, "server_members servers user_roles roles", "ann"], ["DELETE /api/servers/s2", undefined, "servers attachments messages channels server_emojis"],
  [`POST ${S}/transfer-ownership`, { new_owner_id: ann, user_id: ann, password: "password123" }],
  [`GET ${S}/livekit`], [`GET ${S}/audit`], [`GET ${S}/bans`], ["DELETE /api/servers/s2/bans/" + cat],
  [`GET ${S}/categories`], [`POST ${S}/categories`, { name: "New" }, "categories"], [`PATCH ${S}/categories/k1`, { name: "Cat" }], [`PATCH ${S}/categories/reorder`, { items: [{ id: "k1", position: 0 }] }], [`DELETE ${S}/categories/k1`, undefined, "categories channels"],
  [`GET ${S}/channels`], [`POST ${S}/channels`, { name: "new", type: "text" }, "channels categories"], [`PATCH ${S}/channels/t1`, { name: "general" }], [`PATCH ${S}/channels/reorder`, { items: [{ id: "t1", position: 0 }] }], [`DELETE ${S}/channels/t3`, undefined, "channels attachments messages notifications"],
  [`GET ${S}/channels/unread`], [`POST ${S}/channels/read-all`], [`GET ${S}/channels/t1/messages`], [`GET ${S}/channels/t1/messages?around=m2`], [`GET ${S}/channels/t1/message-events?after=0`], [`GET ${S}/channels/t1/pins`], [`GET ${S}/channels/t1/permissions`],
  [`PUT ${S}/channels/t1/permissions/r1`, { allow: 0, deny: 2048 }], [`DELETE ${S}/channels/t1/permissions/r1`],
  [`POST ${S}/channels/t1/messages`, { content: "x" }, "channels messages channel_reads server_members users member_timeouts message_mentions channel_delivery_outbox channel_send_operations channel_message_notification_jobs channel_permissions", "bob ann own"],
  [`PATCH ${S}/messages/m1`, { content: "hello2" }], [`DELETE ${S}/messages/m3`, undefined, "messages attachments channels channel_delivery_outbox"], [`POST ${S}/messages/m1/reactions`, { emoji: "ok" }],
  [`POST ${S}/channels/t1/messages/m1/pin`], [`DELETE ${S}/channels/t1/messages/m2/pin`], [`POST ${S}/channels/t1/read`, { message_id: "m2" }], [`POST ${S}/channels/t1/unread`, { message_id: "m2" }],
  [`GET ${S}/channels/t1/threads`], [`POST ${S}/channels/t1/threads`, { name: "Th", starter_message_id: "m1", message_id: "m1", content: "c" }, "channels messages"], [`GET ${S}/threads/th1`], [`PATCH ${S}/threads/th1`, { name: "x", archived: false }],
  ["GET /api/channels/mutes"], ["GET /api/servers/mutes"], [`POST ${S}/channels/t1/mute`, { duration: "1h" }], [`DELETE ${S}/channels/t1/mute`], [`POST ${S}/mute`, { duration: "1h" }], [`DELETE ${S}/mute`],
  [`GET ${S}/search?q=hello`],
  [`GET ${S}/members`], [`GET ${S}/members/${ann}`], [`PATCH ${S}/members/${ann}/nickname`, { nickname: "nn" }], [`PATCH ${S}/members/${ann}/roles`, { role_ids: ["r1"] }], [`PUT ${S}/members/${ann}/timeout`, { duration: "60s", duration_seconds: 60, reason: "r" }], [`DELETE ${S}/members/${bob}/timeout`],
  [`DELETE ${S}/members/${bob}`, undefined, "server_members user_roles roles"], [`POST ${S}/members/${bob}/ban`, { reason: "r" }, "bans server_members roles user_roles users"],
  [`GET ${S}/roles`], [`POST ${S}/roles`, { name: "New", color: "#ffffff", permissions: 0 }, "roles user_roles"], [`PATCH ${S}/roles/r1`, { name: "Mod" }], [`PATCH ${S}/roles/reorder`, { items: [{ id: "r1", position: 1 }] }], [`DELETE ${S}/roles/r1`, undefined, "roles user_roles"],
  [`GET ${S}/invites`], [`POST ${S}/invites`, { max_uses: 1, expires_in: 0 }, "invites"], [`DELETE ${S}/invites/abcdef12`, undefined, "invites"], ["GET /api/invites/abcdef12/preview", undefined, "invites servers server_members"],
  [`GET ${S}/events`], [`POST ${S}/events`, { name: "E", starts_at: "2099-01-01T00:00:00Z" }, "server_events users channels"], [`GET ${S}/events/e1`], [`PATCH ${S}/events/e1`, { name: "Party", version: 1 }], [`PUT ${S}/events/e1/rsvp`, { interested: true }], [`POST ${S}/events/e1/cancel`, { version: 1 }, "server_events"],
  // expressions, media
  [`GET ${S}/emojis`], [`PATCH ${S}/emojis/em1`, { name: "one" }], [`DELETE ${S}/emojis/em1`, undefined, "server_emojis account_asset_cleanup"], ["GET /api/users/me/emojis"], [`GET ${S}/stickers`], [`PATCH ${S}/stickers/st1`, { name: "one" }], [`DELETE ${S}/stickers/st1`, undefined, "server_stickers"], ["GET /api/users/me/stickers"],
  [`GET ${S}/soundboard/sounds`], [`PATCH ${S}/soundboard/sounds/sb1`, { name: "s" }], [`DELETE ${S}/soundboard/sounds/sb1`, undefined, "soundboard_sounds"], [`POST ${S}/soundboard/sounds/sb1/play`, undefined, "soundboard_sounds"],
  ["GET /api/users/me/entrance-sounds"], ["PATCH /api/users/me/entrance-sounds/en1", { name: "mine" }], ["DELETE /api/users/me/entrance-sounds/en1", undefined, "user_entrance_sounds user_entrance_selection"], ["PUT /api/users/me/entrance-selection", { kind: "sound", sound_id: "en1" }], [`GET ${S}/entrance-settings`], [`PATCH ${S}/entrance-settings`, { enabled: true }], [`GET ${S}/entrance-mutes`], [`PUT ${S}/entrance-mutes/${ann}`], [`DELETE ${S}/entrance-mutes/${ann}`], [`PUT ${S}/channels/v1/entrance`, { enabled: false }],
  ["GET /api/users/me/cosmetics"], [`GET /api/users/cosmetics?user_ids=${ann}&ids=${ann}`], [`GET ${S}/cosmetics`], ["PUT /api/users/me/cosmetics/plain-servers/s1", { plain: true }, "user_cosmetic_plain_servers server_members"],
  [`GET /api/users/me/media-label?source_kind=channel&channel_id=t1&message_id=m1`],
  // people
  ["GET /api/users/me"], ["GET /api/users/me/account-status"], ["GET /api/users/me/deletion-status"], ["PATCH /api/users/me/profile", { display_name: "O" }], ["GET /api/users/me/profile-showcase"], ["PUT /api/users/me/profile-showcase", { version: 0, document: {} }], [`GET /api/users/${ann}/profile`], [`GET /api/users/${ann}/profile-showcase`], [`GET /api/users/${ann}/badges`], [`GET /api/users/${ann}/note`], [`PUT /api/users/${ann}/note`, { note: "n" }],
  ["GET /api/users/me/preferences"], ["PATCH /api/users/me/preferences", { theme: "dark" }], ["POST /api/users/me/dismiss-welcome"], ["POST /api/users/me/dismiss-download-prompt"], ["GET /api/users/me/recommendations"], ["GET /api/users/me/sessions"], ["GET /api/users/me/mfa"], ["GET /api/users/me/email-verification"],
  ["GET /api/users/me/notifications"], ["GET /api/users/me/notifications/count"], ["POST /api/users/me/notifications/n1/read"], ["POST /api/users/me/notifications/read-all"],
  ["GET /api/friends"], ["GET /api/friends/requests"], ["POST /api/friends/requests", { username: "cat" }, "friendships users notifications user_preferences server_members", "bob ann own"], ["POST /api/friends/requests/f2/accept", undefined, "friendships users notifications"], ["DELETE /api/friends/requests/f2", undefined, "friendships"], [`DELETE /api/friends/${ann}`, undefined, "friendships"], ["GET /api/users/blocked"], [`POST /api/users/${cat}/block`], [`DELETE /api/users/${cat}/block`],
  ["GET /api/users/me/saved"], ["GET /api/users/me/saved/ids"], ["POST /api/users/me/saved", { message_id: "m2" }], ["PATCH /api/users/me/saved/sv1", { note: "x" }], ["DELETE /api/users/me/saved/sv1", undefined, "saved_messages"],
  ["GET /api/users/me/reminders"], ["POST /api/users/me/reminders", { source_kind: "channel", server_id: "s1", channel_id: "t1", message_id: "m1", due_at: "2098-01-01T00:00:00Z" }], ["PATCH /api/users/me/reminders/rm1", { due_at: "2098-01-01T00:00:00Z" }], ["DELETE /api/users/me/reminders/rm1", undefined, "message_reminders"],
  ["GET /api/users/me/spam"], ["GET /api/users/me/spam/decisions"], ["POST /api/users/me/spam", { source_kind: "channel", channel_id: "t1", message_id: "m2", revision: "original", reasons: ["link"] }], ["POST /api/users/me/spam/dismiss", { source_kind: "channel", channel_id: "t1", message_id: "m2", revision: "original" }], ["POST /api/users/me/spam/restore", { source_kind: "channel", channel_id: "t1", message_id: "m2", revision: "original" }],
  // direct messages and groups
  ["GET /api/dms"], ["POST /api/dms", { user_id: ann }], ["POST /api/dms/self"], ["GET /api/dms/settings"], ["GET /api/dms/d1/messages"], ["GET /api/dms/d1/messages?around=dm1"], ["GET /api/dms/d1/events?after=0"], ["GET /api/dms/d1/pinned"], ["GET /api/dms/d1/search?q=hi"], ["GET /api/dms/d1/device-roster"],
  ["POST /api/dms/d1/messages", { content: "x" }, "dm_channels dm_messages users friendships dm_delivery_outbox dm_reads user_preferences", "ann own"], ["PATCH /api/dms/messages/dm1", { content: "h2" }], ["DELETE /api/dms/messages/dm1", undefined, "dm_messages dm_attachments dm_channels dm_delivery_outbox"], ["POST /api/dms/messages/dm1/pin"], ["DELETE /api/dms/messages/dm1/pin"], ["POST /api/dms/messages/dm1/reactions", { emoji: "ok" }], ["POST /api/dms/d1/read", { message_id: "dm2" }], ["POST /api/dms/d1/unread", { message_id: "dm2" }],
  ["POST /api/dms/channels/d1/accept"], ["POST /api/dms/channels/d1/hide"], ["DELETE /api/dms/channels/d1/hide"], ["POST /api/dms/channels/d1/mute", { duration: "1h" }], ["DELETE /api/dms/channels/d1/mute"], ["POST /api/dms/channels/d1/pin-conversation"], ["DELETE /api/dms/channels/d1/pin-conversation"], ["PATCH /api/dms/channels/d1/e2ee", { enabled: false }],
  ["GET /api/group-dms"], ["POST /api/group-dms", { name: "Gn", user_ids: [ann] }, "group_dm_channels group_dm_members friendships users"], ["GET /api/group-dms/g1"], ["PATCH /api/group-dms/g1", { name: "G1" }], ["PATCH /api/group-dms/g1/settings", { is_muted: true, key_epoch: 1 }], ["GET /api/group-dms/g1/messages"], ["GET /api/group-dms/g1/pinned"], ["GET /api/group-dms/g1/device-roster"], ["GET /api/group-dms/g1/send-operations/req-0123456789abcdef"], ["POST /api/group-dms/g1/send-operations/req-0123456789abcdef/reconcile"], ["POST /api/group-dms/g1/send-operations/req-0123456789abcdee/cancel"], ["POST /api/group-dms/g1/call-token"],
  ["POST /api/group-dms/g1/messages", { ciphertext: "c", sender_device_id: "dev1", e2ee_metadata: "{}", key_epoch: 1, client_request_id: "req-0123456789abcdeg" }, "group_dm_messages group_dm_members group_dm_channels group_dm_send_operations group_dm_reads user_devices", "own ann bob"], ["PATCH /api/group-dms/g1/messages/gm1", { ciphertext: "c", sender_device_id: "dev1", e2ee_metadata: "{}", key_epoch: 1 }], ["DELETE /api/group-dms/g1/messages/gm1", undefined, "group_dm_messages group_dm_attachments"], ["POST /api/group-dms/g1/messages/gm1/pin"], ["DELETE /api/group-dms/g1/messages/gm1/pin"], ["POST /api/group-dms/g1/messages/gm1/reactions", { emoji: "ok" }], ["POST /api/group-dms/g1/read", { message_id: "gm2", key_epoch: 1 }], ["POST /api/group-dms/g1/unread", { message_id: "gm2", key_epoch: 1 }], ["POST /api/group-dms/g2/members", { user_id: ann }], [`DELETE /api/group-dms/g1/members/${bob}`, undefined, "group_dm_members group_dm_channels"], ["POST /api/group-dms/g1/leave", undefined, "group_dm_members group_dm_channels", "bob"],
  // devices, keys
  ["GET /api/devices"], ["POST /api/devices", { device_id: "dev2", display_name: "D2", identity_key: "aWs=", signing_key: "c2s=", signed_prekey: "c3Br", signed_prekey_id: 1, signed_prekey_signature: "c2ln", registration_id: 2, one_time_prekeys: [{ prekey_id: 1, public_key: "cGs=" }] }], ["GET /api/devices/dev1/prekey-count"], ["POST /api/devices/dev1/prekeys", { one_time_prekeys: [{ prekey_id: 9, public_key: "cGs=" }] }], ["PUT /api/devices/dev1/signed-prekey", { signed_prekey: "c3Br", signed_prekey_id: 2, signed_prekey_signature: "c2ln" }], ["DELETE /api/devices/dev1", undefined, "user_devices device_one_time_prekeys"], [`GET /api/users/${own}/devices`], [`GET /api/users/${own}/prekey-bundles`, undefined, "user_devices device_one_time_prekeys users"], ["GET /api/e2ee/key-backup"], ["DELETE /api/e2ee/key-backup", undefined, "e2ee_key_backups"], ["PUT /api/e2ee/key-backup", { version: 1, algorithm: "aes-256-gcm", encrypted_data: "ZGF0YQ==", nonce: "bm9uY2U=", salt: "c2FsdA==" }, "e2ee_key_backups"], [`GET ${S}/channels/t1/group-sessions?device_id=dev1`], [`GET ${S}/channels/t1/sender-key-recipients?device_id=dev1`],
  // bots, applications
  ["GET /api/bots"], ["GET /api/application-manifests"], [`PUT /api/bots/${bot}/manifest`, { test_mode: true, actions: [{ name: "ping", label: "Ping" }] }], ["GET /api/application-transfer-requests"], [`GET ${S}/applications`], [`PUT ${S}/applications/${bot}`, { scopes: [] }], [`DELETE ${S}/applications/${bot}`, undefined, "application_installations"], [`GET ${S}/application-actions`], ["GET /api/application-game-grants"], [`PUT /api/application-game-grants/${bot}`, { messaging_enabled: true, expected_revision: 0 }], [`DELETE /api/application-game-grants/${bot}`, undefined, "application_game_grants"], [`POST /api/bots/${bot}/game-identity`], [`POST /api/bots/${bot}/revoke`], [`POST /api/bots/${bot}/transfer-requests`, { username: "ann" }],
  // forms, exports
  ["GET /api/feedback"], ["GET /api/feedback/ft1"], ["DELETE /api/feedback/ft1", undefined, "feedback_tickets feedback_attachments"], ["GET /api/users/me/data-exports/none"],
  // auth
  ["POST /api/auth/login", { username: "cat", password: "password123" }, "auth_sessions sessions account_lifecycle account_mfa", ""], ["POST /api/auth/ws-ticket"],
  // voice
  [`GET ${S}/voice/states`], [`POST ${S}/voice/token`, { channel_id: "v1" }, "channels servers livekit_instances users channel_permissions member_timeouts"], [`GET ${S}/voice/clips/consent?channel_id=v1`],
  // admin
  ["GET /api/stats"], ["GET /api/admin/users"], ["GET /api/admin/servers"], ["GET /api/admin/reports"], ["PATCH /api/admin/reports/rp1/status", { status: "reviewed" }], ["GET /api/admin/feedback"], ["GET /api/admin/feedback/ft1"], ["PATCH /api/admin/feedback/ft1/status", { status: "open" }], ["POST /api/admin/feedback/ft1/reply", { content: "x" }, "feedback_tickets feedback_replies"], ["GET /api/badges"], ["PATCH /api/badges/b1", { name: "Badge", icon: "x", icon_type: "builtin", color1: "#ffffff" }], ["DELETE /api/badges/b1", undefined, "badges"], ["POST /api/badges/b1/assign", { user_id: ann }], [`DELETE /api/badges/b1/assign/${ann}`],
  ["GET /api/admin/livekit-instances"], ["GET /api/admin/livekit-instances/lk1"], ["GET /api/admin/livekit-instances/lk1/metrics/history?period=24h"], ["GET /api/admin/livekit-instances/lk1/metrics/timeseries?period=24h"], ["GET /api/admin/livekit/quota"], ["PATCH /api/admin/livekit-instances/lk1/quota", { monthly_quota_minutes: 10, quota_reset_day: 1 }], ["PATCH /api/admin/livekit-instances/lk1", { url: "ws://127.0.0.1:1" }], ["PATCH /api/admin/servers/s1/instance", { livekit_instance_id: "lk1" }],
  [`POST /api/admin/users/${cat}/ban`, { reason: "r" }, "users"], [`DELETE /api/admin/users/${cat}/ban`, undefined, "users"], [`DELETE /api/admin/users/${cat}`, undefined, "servers attachments server_emojis"], [`PATCH /api/admin/users/${cat}/platform-admin`, { is_admin: false, is_platform_admin: false }, "users"],
  ["GET /api/admin/channel-delivery/health"], ["GET /api/admin/email-campaigns/ec_00000000000000000000000000000001"], ["POST /api/admin/email-campaigns", { category: "tips", subject: "S", body: "B", expires_at: "2099-01-01T00:00:00Z" }, "email_campaigns"], ["POST /api/admin/email-campaigns/ec_00000000000000000000000000000001/publish", undefined, "email_campaigns users user_preferences email_delivery_jobs"],
];

// [table, the requests under it]: at least one per module that wraps its
// errors its own way.
const few = [
  ["servers", ["GET /api/servers"]], ["categories", [`GET ${S}/categories`, `PATCH ${S}/categories/k1`]], ["invites", [`GET ${S}/invites`, `POST ${S}/invites`]],
  ["bans", [`GET ${S}/bans`]], ["server_mutes", ["GET /api/servers/mutes", `POST ${S}/mute`]], ["channel_permissions", [`GET ${S}/channels/t1/permissions`]], ["server_events", [`GET ${S}/events`]],
  ["messages", [`GET ${S}/channels/t1/messages`, `POST ${S}/channels/t1/messages`, `GET ${S}/search?q=hello`]], ["pinned_messages", [`GET ${S}/channels/t1/pins`]], ["reactions", [`POST ${S}/messages/m1/reactions`]],
  ["friendships", ["GET /api/friends", `POST /api/users/${cat}/block`]], ["notifications", ["GET /api/users/me/notifications", "GET /api/users/me/notifications/count"]], ["saved_messages", ["GET /api/users/me/saved"]], ["message_reminders", ["GET /api/users/me/reminders"]], ["spam_inbox", ["GET /api/users/me/spam"]],
  ["user_preferences", ["GET /api/users/me/preferences", "PATCH /api/users/me/preferences"]], ["user_notes", [`GET /api/users/${ann}/note`]],
  ["dm_messages", ["GET /api/dms/d1/messages", "POST /api/dms/d1/messages"]], ["user_dm_settings", ["GET /api/dms/settings", "POST /api/dms/channels/d1/hide"]], ["group_dm_messages", ["GET /api/group-dms/g1/messages"]], ["group_dm_members", ["GET /api/group-dms"]],
  ["user_devices", ["GET /api/devices"]], ["e2ee_key_backups", ["GET /api/e2ee/key-backup"]], ["user_equipped", ["GET /api/users/me/cosmetics"]], ["soundboard_sounds", [`GET ${S}/soundboard/sounds`]], ["server_emojis", [`GET ${S}/emojis`]],
  ["bot_tokens", [`POST /api/bots/${bot}/revoke`]], ["application_manifests", ["GET /api/application-manifests"]], ["auth_sessions", ["POST /api/auth/login"]], ["account_mfa", ["GET /api/users/me/mfa"]],
  ["reports", ["GET /api/admin/reports"]], ["livekit_instances", ["GET /api/admin/livekit-instances"]], ["email_campaigns", ["GET /api/admin/email-campaigns/ec_00000000000000000000000000000001", "POST /api/admin/email-campaigns"]], ["app_logs", ["GET /api/admin/logs"]],
];
requests.push(["GET /api/admin/logs", undefined, "app_logs"]);

const cuts = new Set(["schema_migrations", "postgres_schema_migrations", ...(mode === "all" ? ["sessions"] : [])]);
const tables = q("SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY 1").split("\n").filter((t) => !cuts.has(t));
const plan = mode === "all"
  ? tables.map((t) => [t, requests.filter((r) => r[2] ? r[2].split(" ").includes(t) : !["users", "auth_sessions"].includes(t))])
  : few.map(([t, names]) => [t, names.map((n) => { const r = requests.find((x) => x[0] === n); if (!r) throw new Error(n); return r; })]);

const hide = (s) => typeof s !== "string" ? s : [[own, "OWN"], [ann, "ANN"], [bob, "BOB"], [cat, "CAT"], [bot, "BOT"]].reduce((t, [a, b]) => t.replaceAll(a, b), h.anon(s));
const wanted = only && new RegExp(only);
const seen = [], used = new Map();
let n = 0;
await sql("SET client_min_messages=error;");
for (const [table, all] of plan) {
  const list = wanted ? all.filter(([name]) => wanted.test(`${table} | ${hide(name)}`)) : all;
  if (!list.length) continue;
  await sql(fixture);
  const fault = () => sql(`ALTER TABLE ${table} RENAME TO broken_${table};`);
  const repair = () => sql(`ALTER TABLE broken_${table} RENAME TO ${table};`);
  const fresh = async () => { await repair(); await h.restart(); await fault(); };
  await fault();
  for (const [name, body, , who = "own"] of list) {
    const at = name.indexOf(" ");
    let rid = `fault-${++n}`;
    // A limited request takes the users in turn.
    const names = who.split(" "), k = used.get(name) ?? 0;
    used.set(name, k + 1);
    const u = names[k % names.length];
    const send = () => call(name.slice(0, at), name.slice(at + 1), body === undefined ? undefined : JSON.stringify(body),
      { ...(u ? as(u) : { "X-Forwarded-For": `203.0.114.${n % 250}` }), "X-Request-Id": rid });
    if (cold) await fresh();
    let r = await send();
    if (wanted && r.status === 429) { await fresh(); rid = `fault-${++n}`; r = await send(); }
    seen.push([rid, table, name, r]);
  }
  await repair();
}
// The app_logs writer is behind by up to a batch interval.
await sleep(4000);
const records = new Map();
for (const line of log().split("\n")) {
  if (!line.startsWith("{")) continue;
  const r = JSON.parse(line);
  if (!r.request_id?.startsWith("fault-") || r.event_kind === "http_access") continue;
  const { time, duration_ms, request_id, ...rest } = r;
  if (!records.has(request_id)) records.set(request_id, []);
  records.get(request_id).push(hide(JSON.stringify({ ...rest, duration_ms: typeof duration_ms })));
}
const rows = new Map();
for (const r of JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.created_at), '[]') FROM (SELECT request_id, level, category, component, event_code, error_kind, message, metadata, created_at FROM app_logs WHERE request_id LIKE 'fault-%') t`))) {
  const { request_id, created_at, ...rest } = r;
  const meta = JSON.parse(rest.metadata);
  if (meta.duration_ms) meta.duration_ms = "N";
  delete meta.request_id;
  if (!rows.has(request_id)) rows.set(request_id, []);
  rows.get(request_id).push(hide(JSON.stringify({ ...rest, metadata: meta })));
}
const out = {};
for (const [rid, table, name, r] of seen) {
  const mine = records.get(rid) ?? [];
  if (r.status < 500 && mine.length === 0) { if (mode !== "all") out[`${table} | ${hide(name)}`] = [r.status]; else if (r.status !== 200) out[`${table} | ${hide(name)}`] = r.status; continue; }
  const reported = mine.filter((l) => l.includes('"msg":"server error"')).length;
  out[`${table} | ${hide(name)}`] = { status: r.status, body: r.text.replace(rid, "RID").trim(), reported, records: mine, rows: wanted || table === "app_logs" ? "" : rows.get(rid) ?? [] };
}
psql.stdin.end();
h.done(out);
