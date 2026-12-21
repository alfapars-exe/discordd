// One-to-one DMs on a fresh database: channel creation under every privacy
// gate (friends, shared-server preferences, friends_only, blocks, admins),
// the self channel, JSON sends (replies, E2EE fields, idempotent sends with
// their replays and conflicts, every refusal and the DM limiter), message
// requests (pending, accept, decline), history cursors, edits, deletes,
// reactions (with the reaction inbox row), pins, search, the E2EE toggle,
// the device roster, read state, the per-user settings, the outbox the
// triggers fill and the worker drains, and the event replay. Run once per
// server and diff. Multipart sends are left out beyond their 501 (the
// uploads domain is not ported).
// Usage: node contract/parity/dms.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync, existsSync, rmSync, utimesSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
// Upload files: one a declined request's attachment names, one a deleted
// message's, and staged DM uploads for the startup cleanup (old and
// unreferenced, old and referenced, fresh).
const area = join(tmpdir(), `hichat-parity-dms-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
mkdirSync(uploads, { recursive: true });
const file = (name, old) => {
  const p = join(uploads, name);
  writeFileSync(p, "x");
  if (old) utimesSync(p, new Date(Date.now() - 2 * 86400e3), new Date(Date.now() - 2 * 86400e3));
  return p;
};
const declinedFile = file("declined.png");
const deletedFile = file("deleted.png");
// The first boot's cleanup sees only this one; the rest are made before
// the restart, after the attachment row that names one of them.
const stagedFirst = file("dmstage_fedcba9876543210_first.bin", true);
process.env.UPLOAD_DIR = uploads;
process.env.UPLOAD_MAX_SIZE = "1048576";
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Random ids (16 hex) and derived notification ids (64 hex) get a label in
// the order they are first seen; live times keep their zone and whether the
// fraction has Go's form (1 to 6 digits, no trailing zero).
const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `ID${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/\b[0-9a-f]{64}\b|\b[0-9a-f]{16}\b/g, (m) => label(m));
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,5}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
// A channel's user1/user2 and the roster's members follow the order of the
// random user ids: put them in label order.
const pairs = (v) => {
  if (Array.isArray(v)) return v.map(pairs);
  if (v === null || typeof v !== "object") return v;
  const o = Object.fromEntries(Object.entries(v).map(([k, x]) => [k, pairs(x)]));
  if (typeof o.user1_id === "string" && typeof o.user2_id === "string" && o.user1_id > o.user2_id) [o.user1_id, o.user2_id] = [o.user2_id, o.user1_id];
  if (Array.isArray(o.members)) o.members.sort((a, b) => String(a.user_id).localeCompare(String(b.user_id)));
  return o;
};
const norm = (v) => (v === undefined ? null : pairs(JSON.parse(mask(relabel(anon(JSON.stringify(v)))))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.retry ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];
const goJson = (v) => JSON.stringify(v).replace(/[<>&\u2028\u2029]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
// The roster's key revisions are fixed by the seeded devices: label the
// expected ones first, so a different hash shows as a new label.
for (const d of [["ik<a>", null, 7], ["ik2", "sk", 8], ["ikb", "skb", 9]]) {
  label(createHash("sha256").update("hichat-device-roster-v1\0").update(goJson(d)).digest("hex"));
}
const rows = (sql) => mask(relabel(anon(q(sql))));
// Rows whose ids are all labelled already, in text order.
const sortedRows = (sql) => rows(sql).split("\n").sort().join("\n");

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "eve", "frank", "grace", "admin", "bot", "zed"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`UPDATE users SET display_name='Al <i> & "ce"' WHERE id='${id("alice")}'`);
  q(`UPDATE users SET dm_privacy='everyone'`);
  q(`UPDATE users SET dm_privacy='friends_only' WHERE id='${id("dave")}'`);
  q(`UPDATE users SET dm_privacy='message_request' WHERE id IN ('${id("eve")}','${id("grace")}')`);
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("admin")}'`);
  q(`UPDATE users SET is_bot=1 WHERE id='${id("bot")}'`);
  q(`UPDATE users SET email_verified_at=1 WHERE id='${id("bob")}'`);
  // Everyone but zed shares s1; carol closes DMs from shared servers.
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("alice")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["alice", "bob", "carol", "dave", "eve", "frank", "grace", "admin", "bot"].map((u) => `('s1','${id(u)}')`).join(",")}`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("carol")}','{"privacy":{"serverDMDefault":false}}'),
     ('${id("bob")}','{"notifications":{"reactionMode":"direct"},"email_preferences":{"communication":true}}')`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('f1','${id("alice")}','${id("bob")}','accepted'),('f2','${id("frank")}','${id("alice")}','blocked')`);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url) VALUES ('0123456789abcdef','s1','party','party',0,'/api/uploads/e.png')`);
  q(`INSERT INTO user_devices(user_id,device_id,identity_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,signing_key) VALUES
     ('${id("alice")}','dev-b','ik<a>','sp',1,'sig',7,NULL), ('${id("alice")}','dev-a','ik2','sp',1,'sig',8,'sk'), ('${id("bob")}','dev-c','ikb','sp',1,'sig',9,'skb')`);

  const send = (method, path, body, u, headers = {}) =>
    call(method, path, body === null ? null : (typeof body === "string" ? body : JSON.stringify(body)), { ...as(u), ...headers });
  const S = async (method, path, body, u) => sum(await send(method, path, body, u));
  // Spread each user's sends below the 10-per-5s limiter.
  const sent = {};
  const pace = async (u) => { sent[u] = (sent[u] ?? 0) + 1; if (sent[u] % 8 === 0) await sleep(5200); };
  const created = {};
  const msg = async (key, ch, body, u, path = `/api/dms/${ch}/messages`) => {
    await pace(u);
    const r = await send("POST", path, body, u);
    if (r.json?.data?.id && key) { created[key] = r.json.data.id; label(r.json.data.id); }
    return sum(r);
  };

  // channels
  out.anonymous = sum(await call("GET", "/api/dms"));
  out.listEmpty = await S("GET", "/api/dms", null, "alice");
  out.capabilities = await S("GET", "/api/dms/send-capabilities", null, "alice");
  out.createSelf = await S("POST", "/api/dms", { user_id: id("alice") }, "alice");
  out.createNoUser = await S("POST", "/api/dms", { user_id: "" }, "alice");
  out.createBadJson = await S("POST", "/api/dms", "{", "alice");
  out.createEmptyBody = await S("POST", "/api/dms", "", "alice");
  out.createUnknown = await S("POST", "/api/dms", { user_id: "nobody" }, "alice");
  const bobCh = await send("POST", "/api/dms", { user_id: id("bob") }, "alice");
  const AB = bobCh.json?.data?.id;
  label(AB);
  out.createFriend = sum(bobCh);
  out.createAgain = await S("POST", "/api/dms", { user_id: id("alice") }, "bob");
  out.createSharedClosed = await S("POST", "/api/dms", { user_id: id("carol") }, "alice");
  out.createFriendsOnly = await S("POST", "/api/dms", { user_id: id("dave") }, "alice");
  out.createBlocked = await S("POST", "/api/dms", { user_id: id("frank") }, "alice");
  out.createBlockedOther = await S("POST", "/api/dms", { user_id: id("alice") }, "frank");
  out.createNoSharedServer = await S("POST", "/api/dms", { user_id: id("zed") }, "alice");
  out.createAdmin = await S("POST", "/api/dms", { user_id: id("carol") }, "admin");
  const eveCh = await send("POST", "/api/dms", { user_id: id("eve") }, "alice");
  const AE = eveCh.json?.data?.id;
  out.createRequest = sum(eveCh);
  const graceCh = await send("POST", "/api/dms", { user_id: id("grace") }, "alice");
  const AG = graceCh.json?.data?.id;
  out.createDecline = sum(graceCh);
  const botCh = await send("POST", "/api/dms", { user_id: id("bob") }, "bot");
  const BB = botCh.json?.data?.id;
  out.createBot = sum(botCh);
  out.self = await S("POST", "/api/dms/self", null, "alice");
  out.selfAgain = await S("POST", "/api/dms/self", null, "alice");
  const SELF = (await send("POST", "/api/dms/self", null, "carol")).json?.data?.id;

  // sends
  const M = `/api/dms/${AB}/messages`;
  out.send = await msg("m1", AB, { content: " hi <b> & é ", reply_to_id: "" }, "alice");
  out.sendReply = await msg("m2", AB, { content: "re", reply_to_id: created.m1 }, "bob");
  out.sendReplyMissing = await msg(null, AB, { content: "x", reply_to_id: "nope" }, "alice");
  out.sendReplyOther = await msg(null, AE, { content: "x", reply_to_id: created.m1 }, "alice");
  out.sendEmpty = await msg(null, AB, { content: "  " }, "alice");
  out.sendTooLong = await msg(null, AB, { content: "x".repeat(1000) }, "alice");
  out.sendMaxRunes = await msg("m3", AB, { content: "é".repeat(999) }, "alice");
  out.sendE2eeNoCipher = await msg(null, AB, { encryption_version: 1 }, "alice");
  out.sendE2eeNoDevice = await msg(null, AB, { encryption_version: 1, ciphertext: "Y2k=" }, "alice");
  out.sendE2ee = await msg("m4", AB, { content: "dropped?", encryption_version: 1, ciphertext: "Y2k=", sender_device_id: "dev-a", e2ee_metadata: "{\"x\":1}" }, "alice");
  out.sendBadJson = await msg(null, AB, "[", "alice");
  out.sendBadVersion = await msg(null, AB, { content: "x", encryption_version: 1.5 }, "alice");
  out.sendBadManifest = await msg(null, AB, { content: "x", upload_manifest: [{ size: "1" }] }, "alice");
  out.sendManifestKey = await msg(null, AB, { content: "x", client_message_id: "k".repeat(16), upload_manifest: [{}] }, "alice");
  out.sendBadKey = await msg(null, AB, { content: "x", client_message_id: "short" }, "alice");
  out.sendNotMember = await msg(null, AB, { content: "x" }, "carol");
  out.sendMissing = await msg(null, "nope", { content: "x" }, "alice");
  out.sendMultipart = sum(await send("POST", M, "--x--", "alice", { "Content-Type": "multipart/form-data; boundary=x" }));
  out.sendSelf = await msg("s1", SELF, { content: "note" }, "carol");
  out.sendBot = await msg("b1", BB, { content: "beep" }, "bot");
  await sleep(5200);

  // idempotent sends
  const I = `/api/dms/${AB}/messages/idempotent`;
  const key = "key_0123456789-abc";
  out.idemNoKey = await msg(null, AB, { content: "i" }, "bob", I);
  out.idemBadKey = await msg(null, AB, { content: "i", client_message_id: "bad key with space" }, "bob", I);
  out.idem = await msg("i1", AB, { content: " idem <x> ", client_message_id: key, reply_to_id: created.m1 }, "bob", I);
  out.idemReplay = await msg(null, AB, { content: "idem <x>", client_message_id: key, reply_to_id: created.m1 }, "bob", I);
  out.idemReplayPlain = await msg(null, AB, { content: "idem <x>", client_message_id: key, reply_to_id: created.m1 }, "bob");
  out.idemConflict = await msg(null, AB, { content: "other", client_message_id: key }, "bob", I);
  out.idemOtherUser = await msg("i2", AB, { content: "idem <x>", client_message_id: key, reply_to_id: created.m1 }, "alice", I);
  out.idemEdit = await S("PATCH", `/api/dms/messages/${created.i1}`, { content: "changed" }, "bob");
  out.idemEdited = await msg(null, AB, { content: "idem <x>", client_message_id: key, reply_to_id: created.m1 }, "bob", I);
  const key2 = "key2_0123456789abc";
  out.idem2 = await msg("i3", AB, { content: "gone soon", client_message_id: key2 }, "bob", I);
  out.idem2Delete = await S("DELETE", `/api/dms/messages/${created.i3}`, null, "bob");
  out.idem2Replay = await msg(null, AB, { content: "gone soon", client_message_id: key2 }, "bob", I);
  await sleep(5200);
  // The limiter: ten sends pass, the eleventh waits.
  const burst = [];
  for (let i = 0; i < 11; i++) burst.push((await send("POST", M, { content: `b${i}` }, "bob")).status);
  out.burst = burst;
  const late = await send("POST", M, { content: "late" }, "bob");
  out.burstAfter = [late.status, late.json?.error ?? null, late.retry];
  await sleep(5200);

  // message requests
  out.requestFirst = await msg("e1", AE, { content: "hello eve" }, "alice");
  out.requestSecond = await msg(null, AE, { content: "again" }, "alice");
  out.requestReplyEarly = await msg(null, AE, { content: "hi" }, "eve");
  out.requestList = await S("GET", "/api/dms", null, "eve");
  out.acceptByInitiator = await S("POST", `/api/dms/channels/${AE}/accept`, null, "alice");
  out.acceptNotMember = await S("POST", `/api/dms/channels/${AE}/accept`, null, "bob");
  out.acceptNotPending = await S("POST", `/api/dms/channels/${AB}/accept`, null, "bob");
  out.accept = await S("POST", `/api/dms/channels/${AE}/accept`, null, "eve");
  out.acceptAgain = await S("POST", `/api/dms/channels/${AE}/accept`, null, "eve");
  out.requestAfterAccept = await msg("e2", AE, { content: "thanks" }, "eve");
  out.requestInitiatorAgain = await msg("e3", AE, { content: "welcome" }, "alice");
  out.declineFirst = await msg("g1", AG, { content: "hello grace" }, "alice");
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url,file_size,mime_type) VALUES ('dattach1','${created.g1}','declined.png','/api/uploads/declined.png',1,'image/png')`);
  out.declineByInitiator = await S("POST", `/api/dms/channels/${AG}/decline`, null, "alice");
  out.decline = await S("POST", `/api/dms/channels/${AG}/decline`, null, "grace");
  out.declineAgain = await S("POST", `/api/dms/channels/${AG}/decline`, null, "grace");
  out.declinedFile = existsSync(declinedFile);
  out.declinedRows = rows(`SELECT (SELECT count(*) FROM dm_channels WHERE id='${AG}'), (SELECT count(*) FROM dm_messages WHERE dm_channel_id='${AG}'), (SELECT count(*) FROM notifications WHERE dm_channel_id='${AG}')`);

  // history
  const list = async (query, u = "alice", ch = AB) => S("GET", `/api/dms/${ch}/messages${query}`, null, u);
  out.history = await list("");
  out.historyLimit = await list("?limit=2");
  out.historyBadLimit = await list("?limit=0");
  out.historyBefore = await list(`?before=${created.m3}&limit=2`);
  out.historyAfter = await list(`?after=${created.m1}&limit=2`);
  out.historyAround = await list(`?around=${created.m3}&limit=3`);
  out.historyAroundMissing = await list("?around=nope");
  out.historyAfterMissing = await list("?after=nope");
  out.historyBeforeMissing = await list("?before=nope");
  out.historyExclusive = await list("?before=a&around=b");
  out.historyNotMember = await list("", "carol");
  out.historyMissing = await list("", "alice", "nope");

  // edits and deletes
  out.edit = await S("PATCH", `/api/dms/messages/${created.m1}`, { content: " edited <i> " }, "alice");
  out.editOthers = await S("PATCH", `/api/dms/messages/${created.m1}`, { content: "x" }, "bob");
  out.editNotMember = await S("PATCH", `/api/dms/messages/${created.m1}`, { content: "x" }, "carol");
  out.editMissing = await S("PATCH", "/api/dms/messages/nope", { content: "x" }, "alice");
  out.editEmpty = await S("PATCH", `/api/dms/messages/${created.m1}`, { content: " " }, "alice");
  out.editBadJson = await S("PATCH", `/api/dms/messages/${created.m1}`, "{", "alice");
  out.editE2eeNoCipher = await S("PATCH", `/api/dms/messages/${created.m4}`, { encryption_version: 1 }, "alice");
  out.editE2ee = await S("PATCH", `/api/dms/messages/${created.m4}`, { content: "kept?", encryption_version: 1, ciphertext: "bmV3", sender_device_id: "dev-b" }, "alice");
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url,file_size,mime_type,upload_index) VALUES ('dattach2','${created.m3}','deleted.png','/api/uploads/deleted.png',2,NULL,0)`);
  out.historyAttachment = await list(`?around=${created.m3}&limit=1`);
  q(`INSERT INTO saved_messages(id,user_id,dm_message_id) VALUES ('sv1','${id("bob")}','${created.m3}')`);
  out.deleteOthers = await S("DELETE", `/api/dms/messages/${created.m3}`, null, "bob");
  out.delete = await S("DELETE", `/api/dms/messages/${created.m3}`, null, "alice");
  out.deleteAgain = await S("DELETE", `/api/dms/messages/${created.m3}`, null, "alice");
  out.deletedFile = existsSync(deletedFile);
  out.deleteSide = rows(`SELECT (SELECT count(*) FROM saved_messages), (SELECT count(*) FROM dm_attachments WHERE id='dattach2')`);

  // reactions
  const R = (m) => `/api/dms/messages/${m}/reactions`;
  out.react = await S("POST", R(created.m1), { emoji: " 👍 " }, "bob");
  out.reactAlice = await S("POST", R(created.m1), { emoji: "👍" }, "alice");
  out.reactSecond = await S("POST", R(created.m1), { emoji: "<&>" }, "bob");
  out.reactCustom = await S("POST", R(created.m1), { emoji: "<:0123456789abcdef>" }, "bob");
  out.reactCustomAnimated = await S("POST", R(created.m1), { emoji: "<a:0123456789abcdef>" }, "bob");
  out.reactCustomZed = await S("POST", R(created.m1), { emoji: "<:fedcba9876543210>" }, "bob");
  out.reactInvalid = await S("POST", R(created.m1), { emoji: "<bad>" }, "bob");
  out.reactLong = await S("POST", R(created.m1), { emoji: "x".repeat(33) }, "bob");
  out.reactBidi = await S("POST", R(created.m1), { emoji: "a\u202eb" }, "bob");
  out.reactEmpty = await S("POST", R(created.m1), { emoji: "  " }, "bob");
  out.reactBadJson = await S("POST", R(created.m1), "x", "bob");
  out.reactNotMember = await S("POST", R(created.m1), { emoji: "👍" }, "carol");
  out.reactMissing = await S("POST", R("nope"), { emoji: "👍" }, "bob");
  out.unreact = await S("POST", R(created.m1), { emoji: "👍" }, "alice");
  out.reactions = await list(`?around=${created.m1}&limit=1`);

  // pins
  out.pin = await S("POST", `/api/dms/messages/${created.m2}/pin`, null, "alice");
  out.pinAgain = await S("POST", `/api/dms/messages/${created.m2}/pin`, null, "alice");
  out.pinNotMember = await S("POST", `/api/dms/messages/${created.m2}/pin`, null, "carol");
  out.pinMissing = await S("POST", "/api/dms/messages/nope/pin", null, "alice");
  out.pinned = await S("GET", `/api/dms/${AB}/pinned`, null, "bob");
  out.pinnedEmpty = await S("GET", `/api/dms/${AE}/pinned`, null, "eve");
  out.unpin = await S("DELETE", `/api/dms/messages/${created.m2}/pin`, null, "bob");
  out.unpinAgain = await S("DELETE", `/api/dms/messages/${created.m2}/pin`, null, "bob");
  await S("POST", `/api/dms/messages/${created.m1}/pin`, null, "bob");

  // search
  const find = (query, u = "alice", ch = AB) => S("GET", `/api/dms/${ch}/search${query}`, null, u);
  out.searchEmpty = await find("");
  out.searchEmptyOutsider = await find("", "carol");
  out.searchShort = await find("?q=re");
  out.searchHit = await find("?q=edited");
  out.searchWords = await find(`?q=${encodeURIComponent('"b1" b%')}`);
  out.searchMany = await find("?q=b1%20late&limit=1&offset=-3");
  out.searchPage = await find("?q=idem&limit=1&offset=1");
  out.searchNotMember = await find("?q=edited", "carol");

  // E2EE and the device roster
  // Members come as [user1, user2] (one for the self channel); the JSON sorts
  // them, so the order is checked here against the stored pair.
  const roster = async (u, ch = AB) => {
    const r = await send("GET", `/api/dms/${ch}/device-roster`, null, u);
    const got = r.json?.data?.members?.map((m) => m.user_id);
    const pair = q(`SELECT user1_id || ',' || user2_id FROM dm_channels WHERE id='${ch}'`).split(",");
    const want = pair[0] === pair[1] ? [pair[0]] : pair;
    return [...sum(r), r.cache, got ? JSON.stringify(got) === JSON.stringify(want) : null];
  };
  out.rosterOff = await roster("alice");
  out.e2eeBot = await S("PATCH", `/api/dms/channels/${BB}/e2ee`, { enabled: true }, "bot");
  out.e2eeBadJson = await S("PATCH", `/api/dms/channels/${AB}/e2ee`, "{", "alice");
  out.e2eeNotMember = await S("PATCH", `/api/dms/channels/${AB}/e2ee`, { enabled: true }, "carol");
  out.e2eeMissing = await S("PATCH", "/api/dms/channels/nope/e2ee", { enabled: true }, "alice");
  out.e2ee = await S("PATCH", `/api/dms/channels/${AB}/e2ee`, { enabled: true }, "alice");
  out.roster = await roster("bob");
  out.rosterNotMember = await roster("carol");
  out.rosterMissing = await roster("alice", "nope");
  out.rosterAnonymous = await (async () => { const r = await call("GET", `/api/dms/${AB}/device-roster`); return [r.status, r.json?.error ?? null, r.cache]; })();
  await S("PATCH", `/api/dms/channels/${SELF}/e2ee`, { enabled: true }, "carol");
  out.rosterSelf = await roster("carol", SELF);
  await S("PATCH", `/api/dms/channels/${AE}/e2ee`, { enabled: true }, "eve");
  q(`UPDATE users SET dm_privacy='friends_only' WHERE id='${id("eve")}'`);
  out.rosterFriendsOnly = await roster("alice", AE);
  q(`UPDATE users SET dm_privacy='everyone' WHERE id='${id("eve")}'`);
  out.rosterEve = await roster("alice", AE);

  // read state
  out.readEmpty = await S("POST", `/api/dms/${AB}/read`, "", "bob");
  out.readCounts = sortedRows(`SELECT string_agg(concat_ws(' ', user_id, dm_channel_id, coalesce(last_read_message_id,'-'), unread_count), E'\n') FROM dm_reads`);
  out.unreadMissing = await S("POST", `/api/dms/${AB}/unread`, "{}", "bob");
  out.unreadBadJson = await S("POST", `/api/dms/${AB}/unread`, "x", "bob");
  out.unreadUnknown = await S("POST", `/api/dms/${AB}/unread`, { message_id: "nope" }, "bob");
  out.unread = await S("POST", `/api/dms/${AB}/unread`, { message_id: ` ${created.m2} ` }, "bob");
  out.readBadJson = await S("POST", `/api/dms/${AB}/read`, "[", "bob");
  out.readUnknown = await S("POST", `/api/dms/${AB}/read`, { message_id: "nope" }, "bob");
  out.readTo = await S("POST", `/api/dms/${AB}/read`, { message_id: created.m2 }, "bob");
  out.readNotMember = await S("POST", `/api/dms/${AB}/read`, "", "carol");
  out.readSelf = await S("POST", `/api/dms/${SELF}/read`, "", "carol");

  // settings
  const set = (method, path, body, u = "alice") => S(method, `/api/dms/channels/${path}`, body, u);
  out.hide = await set("POST", `${AE}/hide`, null);
  out.pinConversation = await set("POST", `${AB}/pin-conversation`, null);
  out.muteBad = await set("POST", `${AB}/mute`, { duration: "2h" });
  out.muteBadJson = await set("POST", `${AB}/mute`, "{");
  out.mute = await set("POST", `${AB}/mute`, { duration: "1h" });
  out.muteForever = await set("POST", `${SELF}/mute`, { duration: "forever" }, "carol");
  out.settingNotMember = await set("POST", `${AB}/hide`, null, "carol");
  out.settingMissing = await set("POST", "nope/pin-conversation", null);
  out.settings = await S("GET", "/api/dms/settings", null, "alice");
  out.listAlice = await S("GET", "/api/dms", null, "alice");
  out.listBob = await S("GET", "/api/dms", null, "bob");
  out.unhideOnMessage = await msg("e4", AE, { content: "back" }, "eve");
  out.listAliceAfter = await S("GET", "/api/dms", null, "alice");
  out.unmute = await set("DELETE", `${AB}/mute`, null);
  out.unpinConversation = await set("DELETE", `${AB}/pin-conversation`, null);
  out.unhide = await set("DELETE", `${AE}/hide`, null);
  out.settingsAfter = await S("GET", "/api/dms/settings", null, "alice");
  out.settingsRows = rows(`SELECT string_agg(concat_ws(' ', user_id, dm_channel_id, is_hidden, is_pinned, coalesce(to_char(muted_until AT TIME ZONE 'UTC','YYYY'),'-')), E'\n' ORDER BY created_at) FROM user_dm_settings`);

  // The worker drains the outbox: wait for every row to be published.
  for (let i = 0; i < 120 && q("SELECT count(*) FROM dm_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(250);
  out.outbox = rows(`SELECT string_agg(concat_ws(' ', dm_channel_id, dm_sequence, op, coalesce(message_id,'-'), coalesce(recipient_id,'-'), ready, published_at IS NOT NULL, attempts, lease_until IS NULL, coalesce(last_error,'-')), E'\n' ORDER BY event_id) FROM dm_delivery_outbox`);
  out.lastSequence = rows(`SELECT string_agg(id || '=' || last_event_sequence, ',' ORDER BY created_at) FROM dm_channels`);

  // events
  const events = async (query, u = "alice", ch = AB) => S("GET", `/api/dms/${ch}/events${query}`, null, u);
  out.eventsFrom0 = await events("?after=0");
  out.eventsBob = await events("?after=0", "bob");
  out.eventsFrom5 = await events("?after=5");
  out.eventsAhead = await events("?after=9999");
  out.eventsBad = await events("?after=x");
  out.eventsNegative = await events("?after=-1");
  out.eventsMissing = await events("");
  out.eventsNotMember = await events("?after=0", "carol");
  out.eventsRequest = await events("?after=0", "eve", AE);

  // stored rows
  const idemHash = createHash("sha256").update(goJson({ client_message_id: key, content: "idem <x>", reply_to_id: created.m1, encryption_version: 0 })).digest("hex");
  out.receipts = sortedRows(`SELECT string_agg(concat_ws(' ', dm_channel_id, user_id, request_id, request_hash = '${idemHash}', message_id), E'\n') FROM dm_send_receipts`);
  out.stored = rows(`SELECT string_agg(concat_ws(' ', id, dm_channel_id, user_id, coalesce(content,'NULL'), coalesce(ciphertext,'NULL'), coalesce(sender_device_id,'NULL'), coalesce(e2ee_metadata,'NULL'), encryption_version, coalesce(reply_to_id,'NULL'), edited_at IS NOT NULL, is_pinned, coalesce(application_id,'-'), source_sequence), E'\n' ORDER BY created_at) FROM dm_messages`);
  out.channels = rows(`SELECT string_agg(concat_ws(' ', id, user1_id < user2_id OR user1_id = user2_id, status, coalesce(initiated_by,'-'), e2ee_enabled, last_message_at IS NOT NULL), E'\n' ORDER BY created_at) FROM dm_channels`);
  out.reactionRows = sortedRows(`SELECT string_agg(concat_ws(' ', dm_message_id, user_id, emoji), E'\n') FROM dm_reactions`);
  out.notifications = rows(`SELECT string_agg(concat_ws(' ', id, user_id, kind, coalesce(actor_id,'-'), coalesce(server_id,'-'), coalesce(channel_id,'-'), coalesce(message_id,'-'), coalesce(dm_channel_id,'-'), payload, read_at IS NULL), E'\n' ORDER BY created_at) FROM notifications`);
  // Derived inbox ids: sha256 of Go's json.Marshal of the identity.
  const hashId = (prefix, v) => prefix + createHash("sha256").update(goJson(v)).digest("hex");
  out.notificationIds = JSON.parse(q(`SELECT coalesce(json_agg(json_build_array(id,user_id,actor_id,message_id,dm_channel_id,payload) ORDER BY created_at),'[]') FROM notifications WHERE id LIKE 'dm-message-%' OR id LIKE 'reaction-%'`))
    .map(([nid, user, actor, message, channel, payload]) => (nid.startsWith("reaction-")
      ? nid === hashId("reaction-", [user, actor, message, JSON.parse(payload).emoji])
      : nid === hashId("dm-message-", ["dm", user, channel, message])));
  out.emails = rows(`SELECT string_agg(concat_ws(' ', user_id, category, dedupe_key, subject, body_html, coalesce(dm_message_id,'-'), round(extract(epoch FROM expires_at - next_attempt_at) / 60), next_attempt_at > now() + interval '9 minutes'), E'\n' ORDER BY created_at) FROM email_delivery_jobs`);

  // ---- hub frames: what each participant's socket receives for a new
  // conversation, the durable outbox events (dm:<id>, dm_sequence), read
  // state, settings and a message request's accept and decline.
  {
    await sleep(5200);
    q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('f3','${id("dave")}','${id("alice")}','accepted')`);
    const ws = wsClients(h, port, { fix: pairs });
    const c = {};
    for (const u of ["alice", "dave", "bob", "grace", "eve"]) c[u] = await ws.open(u);
    await ws.drain(c);
    // Each step waits for the outbox to publish what it queued.
    const wsDM = async (key) => {
      for (let i = 0; i < 40 && q("SELECT count(*) FROM dm_delivery_outbox WHERE published_at IS NULL AND ready") !== "0"; i++) await sleep(100);
      out[key] = await ws.step(c, 600);
    };
    const ad = (await send("POST", "/api/dms", { user_id: id("dave") }, "alice")).json?.data?.id;
    label(ad);
    await wsDM("wsCreate");
    const w1 = (await send("POST", `/api/dms/${ad}/messages`, { content: "ws <b>&" }, "alice")).json?.data?.id;
    const w2 = (await send("POST", `/api/dms/${ad}/messages`, { content: "second", reply_to_id: w1 }, "dave")).json?.data?.id;
    label(w1); label(w2);
    await wsDM("wsSend");
    await send("PATCH", `/api/dms/messages/${w1}`, { content: "edited" }, "alice");
    await wsDM("wsEdit");
    await send("POST", `/api/dms/messages/${w1}/reactions`, { emoji: "\u{1F44D}" }, "dave");
    await wsDM("wsReact");
    await send("POST", `/api/dms/messages/${w1}/reactions`, { emoji: "\u{1F44D}" }, "dave");
    await wsDM("wsUnreact");
    await send("POST", `/api/dms/messages/${w2}/pin`, null, "alice");
    await wsDM("wsPin");
    await send("DELETE", `/api/dms/messages/${w2}/pin`, null, "alice");
    await wsDM("wsUnpin");
    await send("POST", `/api/dms/${ad}/read`, "", "alice");
    await wsDM("wsRead");
    await send("POST", `/api/dms/${ad}/unread`, JSON.stringify({ message_id: w2 }), "alice");
    await wsDM("wsUnread");
    await send("DELETE", `/api/dms/messages/${w2}`, null, "dave");
    await wsDM("wsDelete");
    for (const [m, p, b] of [["POST", "hide", null], ["DELETE", "hide", null], ["POST", "pin-conversation", null], ["DELETE", "pin-conversation", null], ["POST", "mute", { duration: "1h" }], ["DELETE", "mute", null]]) {
      await send(m, `/api/dms/channels/${ad}/${p}`, b, "dave");
      await wsDM(`wsSetting ${m} ${p}`);
    }
    await send("PATCH", `/api/dms/channels/${ad}/e2ee`, { enabled: true }, "dave");
    await wsDM("wsE2ee");
    const bg = (await send("POST", "/api/dms", { user_id: id("grace") }, "bob")).json?.data?.id;
    label(bg);
    await wsDM("wsRequest");
    await send("POST", `/api/dms/${bg}/messages`, { content: "knock" }, "bob");
    await wsDM("wsRequestSend");
    await send("POST", `/api/dms/channels/${bg}/accept`, null, "grace");
    await wsDM("wsAccept");
    const be = (await send("POST", "/api/dms", { user_id: id("eve") }, "bob")).json?.data?.id;
    label(be);
    await send("POST", `/api/dms/${be}/messages`, { content: "knock" }, "bob");
    await wsDM("wsRequest2");
    await send("POST", `/api/dms/channels/${be}/decline`, null, "eve");
    await wsDM("wsDecline");
    ws.closeAll();
  }

  // A restart runs the startup recovery and the staged-upload cleanup.
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url) VALUES ('dattach3','${created.m2}','kept.bin','/api/uploads/dmstage_0123456789abcdef_kept.bin')`);
  q(`UPDATE dm_delivery_outbox SET ready=FALSE,lease_until=now() + interval '1 hour',published_at=NULL WHERE dm_sequence=1`);
  out.stagedFirst = existsSync(stagedFirst);
  const stagedOld = file("dmstage_0123456789abcdef_old.bin", true);
  const stagedKept = file("dmstage_0123456789abcdef_kept.bin", true);
  const stagedNew = file("dmstage_0123456789abcdef_new.bin", false);
  const stagedOther = file("dmstage_XYZ_old.bin", true);
  await h.restart({ UPLOAD_DIR: uploads });
  for (let i = 0; i < 40 && existsSync(stagedOld); i++) await sleep(250);
  out.staged = [existsSync(stagedOld), existsSync(stagedKept), existsSync(stagedNew), existsSync(stagedOther)];
  for (let i = 0; i < 40 && q("SELECT count(*) FROM dm_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(250);
  out.recovered = q(`SELECT count(*) FROM dm_delivery_outbox WHERE NOT ready OR lease_until IS NOT NULL OR published_at IS NULL`);
  // Go writes its per-minute runtime_telemetry rollup (not this domain).
  out.tables = h.tables().replace(/runtime_telemetry=\d+/, "runtime_telemetry=*");
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
