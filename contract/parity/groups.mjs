// Group DMs on a fresh database: create (decoding, validation, friends,
// blocks), list, get, profile update, admission and removal (key epochs),
// mute, JSON sends with and without a durable send operation (replays,
// conflicts), history (before, around), edit, delete, reactions and their
// inbox rows (reaction modes), read and unread cursors, pins, the send
// operations (get, cancel tombstones, reconcile of seeded committed sends),
// the device roster, call tokens without LiveKit, leave (owner hand-over,
// the last member's delete) and the rows all of that leaves. Multipart
// sends are not here: Rust answers 501 until uploads are ported.
// Each user stays under the 20-per-minute social action limiter and the
// 10-per-5-seconds message limiter. Run once per server and diff.
// Usage: node contract/parity/groups.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, label, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const live = (s) => s.replace(/\b(?!2025-03-04)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (_, f, z) => `<live ${z}>`);
const ids = (s) => s.replace(/gdm_room_[0-9a-f]{32}|gdm_[0-9a-f]{32}|(group-message|reaction)-[0-9a-f]{64}|\b[0-9a-f]{64}\b/g, (m) => label(m));
// The owner hand-over goes to the next member by (joined_at, user_id): the
// user id that rule picks is shown as "next-member" in owner_id fields.
let next = null;
const handOver = (s) => next ? s.replaceAll(`"owner_id":"${next}"`, `"owner_id":"next-member"`) : s;
const mask = (v) => v === undefined ? "<undefined>" : JSON.parse(live(ids(anon(handOver(JSON.stringify(v))))));
// Members joined in one transaction tie on joined_at and then go by their
// random user ids: each `members` list is checked against the database's
// (joined_at, user_id) order at response time, then shown sorted by name.
const nameOf = (uid) => Object.keys(users).find((u) => users[u].id === uid) ?? uid;
const norm = (v, gid) => {
  if (Array.isArray(v)) return v.map((x) => norm(x, gid));
  if (v === null || typeof v !== "object") return v;
  const own = typeof v.id === "string" && v.id.startsWith("gdm_") ? v.id : gid;
  const o = {};
  for (const [k, x] of Object.entries(v)) {
    if (k === "members" && Array.isArray(x) && own) {
      const key = (m) => m.id ?? m.user_id;
      const listed = x.map(key);
      const db = q(`SELECT user_id FROM group_dm_members WHERE group_id='${own}' ORDER BY joined_at,user_id`).split("\n").filter((u) => listed.includes(u));
      o[k] = { inDbOrder: JSON.stringify(listed) === JSON.stringify(db), sorted: norm([...x].sort((a, b) => nameOf(key(a)).localeCompare(nameOf(key(b)))), own) };
    } else o[k] = norm(x, own);
  }
  return o;
};
const sum = (r, gid) => mask([r.status, r.json?.error ?? null, r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? r.text : (r.json?.data === undefined ? "<no data>" : norm(r.json.data, gid)), r.cache, r.retry]);

const out = {};
try {
  const names = ["own", "ali", "bob", "cat", "dee", "edd", "stu", "blk", "fox"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const pairs = [["own", "ali"], ["own", "bob"], ["own", "cat"], ["own", "dee"], ["ali", "bob"], ["edd", "ali"], ["own", "fox"]];
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ${pairs.map(([a, b], i) => `('f${i}','${id(a)}','${id(b)}','accepted',${T},${T})`).join(",")},
     ('fb','${id("blk")}','${id("own")}','blocked',${T},${T})`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"notifications":{"reactionMode":"none"}}'),('${id("cat")}','{"notifications":{"reactionMode":"all"}}')`);
  q(`INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,last_seen_at,created_at) VALUES
    ('0000000000000001','${id("ali")}','zz','x','ik<1>',NULL,'sp',1,'sig',5,${T},${T}),('0000000000000002','${id("ali")}','aa',NULL,'ik2','sk','sp',1,'sig',7,${T},${T}),
    ('0000000000000003','${id("bob")}','b1',NULL,'ikb','','sp',1,'sig',0,${T},${T})`);

  const send = async (method, path, body, u, headers = {}) => sum(await call(method, path,
    body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), { ...as(u), ...headers }), path.match(/gdm_[0-9a-f]{32}/)?.[0]);
  const G = "/api/group-dms";

  // Create: decoding and validation by ed, friendship rules by own.
  out.createBad = {};
  for (const [k, b] of Object.entries({
    empty: "", nul: "null", arr: "[]", bad: "{", unknown: { name: "x", user_ids: [id("ali")], extra: 1 }, trailing: `{"name":"x","user_ids":["a"]} {}`,
    typed: `{"name":1,"user_ids":["a"]}`, idsTyped: `{"name":"x","user_ids":"a"}`, blank: { name: "  ", user_ids: [id("ali")] },
    long: { name: "é".repeat(101), user_ids: [id("ali")] }, none: { name: "x", user_ids: [] }, ten: { name: "x", user_ids: Array.from({ length: 10 }, (_, i) => `u${i}`) },
    steer: { name: "a\u202Eb", user_ids: [id("ali")] }, self: { name: "x", user_ids: [id("edd")] }, dup: { name: "x", user_ids: [id("ali"), ` ${id("ali")} `] },
    blankId: { name: "x", user_ids: [" "] }, unknownUser: { name: "x", user_ids: ["nope"] },
  })) out.createBad[k] = await send("POST", G, b, "edd");
  out.createStranger = await send("POST", G, { name: "x", user_ids: [id("stu")] }, "own");
  out.createBlocked = await send("POST", G, { name: "x", user_ids: [id("blk")] }, "own");
  out.createNotFriendOfFriend = await send("POST", G, { name: "x", user_ids: [id("ali"), id("edd")] }, "own");
  const c1 = await call("POST", G, JSON.stringify({ name: " Team <1> & co ", user_ids: [` ${id("ali")}`, id("bob")], USER_IDS: [id("ali"), id("bob")] }), as("own"));
  out.create1 = sum(c1);
  const g1 = c1.json?.data?.id;
  const c2 = await call("POST", G, JSON.stringify({ name: "Pair", user_ids: [id("cat")] }), as("own"));
  out.create2 = sum(c2);
  const g2 = c2.json?.data?.id;
  const c3 = await call("POST", G, JSON.stringify({ name: "Ed's", user_ids: [id("ali")] }), as("edd"));
  const g3 = c3.json?.data?.id;
  out.create3 = sum(c3);

  out.list = { al: await send("GET", G, undefined, "ali"), st: await send("GET", G, undefined, "stu") };
  out.get = { al: await send("GET", `${G}/${g1}`, undefined, "ali"), st: await send("GET", `${G}/${g1}`, undefined, "stu"), missing: await send("GET", `${G}/gdm_nope`, undefined, "ali") };

  out.update = {
    nonOwner: await send("PATCH", `${G}/${g1}`, { name: "x" }, "ali"),
    blank: await send("PATCH", `${G}/${g1}`, { name: " " }, "own"),
    unknown: await send("PATCH", `${G}/${g1}`, { name: "x", owner_id: "y" }, "own"),
    steer: await send("PATCH", `${G}/${g1}`, { name: "a\u200Fb" }, "own"),
    ok: await send("PATCH", `${G}/${g1}`, { name: " Renamed ", icon_url: "https://x/<i>.png" }, "own"),
    stranger: await send("PATCH", `${G}/${g1}`, { name: "x" }, "stu"),
  };

  out.add = {
    mismatch: await send("POST", `${G}/${g1}/members?expected_user_id=other`, { user_id: id("cat") }, "own"),
    blank: await send("POST", `${G}/${g1}/members`, { user_id: "  " }, "own"),
    unknownField: await send("POST", `${G}/${g1}/members`, { user_id: id("cat"), x: 1 }, "own"),
    nonOwner: await send("POST", `${G}/${g1}/members`, { user_id: id("cat") }, "ali"),
    stranger: await send("POST", `${G}/${g1}/members`, { user_id: id("stu") }, "own"),
    blocked: await send("POST", `${G}/${g1}/members`, { user_id: id("blk") }, "own"),
    missing: await send("POST", `${G}/${g1}/members`, { user_id: "nope" }, "own"),
    self: await send("POST", `${G}/${g1}/members`, { user_id: id("own") }, "own"),
    ok: await send("POST", `${G}/${g1}/members?expected_user_id=${id("own")}`, { user_id: ` ${id("cat")} ` }, "own"),
    again: await send("POST", `${G}/${g1}/members`, { user_id: id("cat") }, "own"),
    de: await send("POST", `${G}/${g1}/members`, { user_id: id("dee") }, "own"),
  };
  out.remove = {
    self: await send("DELETE", `${G}/${g1}/members/${id("own")}`, undefined, "own"),
    nonOwner: await send("DELETE", `${G}/${g1}/members/${id("cat")}`, undefined, "ali"),
    notMember: await send("DELETE", `${G}/${g1}/members/${id("stu")}`, undefined, "own"),
    ok: await send("DELETE", `${G}/${g1}/members/${id("dee")}`, undefined, "own"),
  };
  const epoch = Number(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${g1}'`));
  out.epoch = epoch;

  // Sends by al (message limiter: 10 per 5 seconds per user).
  const M = `${G}/${g1}/messages`;
  const msg = (extra = {}) => ({ ciphertext: "c<1>", sender_device_id: "aa", e2ee_metadata: "{\"k\":1}", key_epoch: epoch, ...extra });
  const s1 = await call("POST", M, JSON.stringify(msg()), as("ali"));
  out.send1 = sum(s1);
  const m1 = s1.json?.data?.id;
  out.sendBad = {
    noCipher: await send("POST", M, { sender_device_id: "aa", key_epoch: epoch }, "ali"),
    blankDevice: await send("POST", M, msg({ sender_device_id: " " }), "ali"),
    noEpoch: await send("POST", M, msg({ key_epoch: 0 }), "ali"),
    oldEpoch: await send("POST", M, msg({ key_epoch: epoch - 1 }), "ali"),
    meta: await send("POST", M, msg({ e2ee_metadata: "{bad" }), "ali"),
    reply: await send("POST", M, msg({ reply_to_id: "nope" }), "ali"),
    unknown: await send("POST", M, { ...msg(), request_hash: "x" }, "ali"),
    stranger: await send("POST", M, msg(), "stu"),
  };
  await sleep(5500);
  const key = "req-0123456789abcdef";
  const s2 = await call("POST", M, JSON.stringify(msg({ client_request_id: key, content: "ignored", reply_to_id: m1 })), as("ali"));
  out.send2 = sum(s2);
  const m2 = s2.json?.data?.id;
  out.sendReplay = await send("POST", M, msg({ client_request_id: key, content: "ignored", reply_to_id: m1 }), "ali");
  out.sendReplayChanged = await send("POST", M, msg({ client_request_id: key, ciphertext: "other" }), "ali");
  out.sendBadKey = await send("POST", M, msg({ client_request_id: "short" }), "ali");
  out.sendBadKeyPayload = await send("POST", M, msg({ client_request_id: key, key_epoch: 0 }), "ali");
  out.sendOpMeta = await send("POST", M, msg({ client_request_id: "req-meta-0123456789", e2ee_metadata: "nope" }), "ali");
  await sleep(5500);
  const s3 = await call("POST", M, JSON.stringify(msg({ ciphertext: "third" })), as("bob"));
  out.send3 = sum(s3);
  const m3 = s3.json?.data?.id;
  const s4 = await call("POST", M, JSON.stringify(msg({ ciphertext: "fourth", client_request_id: "req-four-0123456789" })), as("cat"));
  const m4 = s4.json?.data?.id;
  out.send4 = sum(s4);
  // Attachments come only from multipart sends (multipart-sends.mjs): seeded.
  q(`INSERT INTO group_dm_attachments(id,group_message_id,filename,file_url,file_size,mime_type,created_at,file_key_index) VALUES
    ('att1','${m1}','a<1>&.txt','/uploads/group/x1',NULL,NULL,TIMESTAMPTZ '2025-03-04 10:11:13+00',NULL),
    ('att2','${m4}','b.bin','/uploads/group/x2',42,'application/octet-stream',TIMESTAMPTZ '2025-03-04 10:11:14.5+00',0),
    ('att0','${m1}','c.png','/uploads/group/x0',7,'image/png',TIMESTAMPTZ '2025-03-04 10:11:13+00',3)`);
  out.sendG3 = await send("POST", `${G}/${g3}/messages`, msg({ key_epoch: 1, ciphertext: "g3" }), "ali");

  out.history = {
    all: await send("GET", M, undefined, "bob"),
    limit: await send("GET", `${M}?limit=2`, undefined, "bob"),
    before: await send("GET", `${M}?before=${m3}&limit=abc`, undefined, "bob"),
    beforeMissing: await send("GET", `${M}?before=nope`, undefined, "bob"),
    around: await send("GET", `${M}?around=%20${m2}%20&limit=2`, undefined, "bob"),
    aroundAll: await send("GET", `${M}?around=${m3}&limit=500`, undefined, "bob"),
    aroundMissing: await send("GET", `${M}?around=nope`, undefined, "bob"),
    stranger: await send("GET", M, undefined, "stu"),
  };

  out.edit = {
    other: await send("PATCH", `${M}/${m1}`, { ciphertext: "x", sender_device_id: "d", key_epoch: epoch }, "bob"),
    blank: await send("PATCH", `${M}/${m1}`, { ciphertext: " ", sender_device_id: "d", key_epoch: epoch }, "ali"),
    epoch: await send("PATCH", `${M}/${m1}`, { ciphertext: "x", sender_device_id: "d", key_epoch: epoch + 5 }, "ali"),
    missing: await send("PATCH", `${M}/nope`, { ciphertext: "x", sender_device_id: "d", key_epoch: epoch }, "ali"),
    unknown: await send("PATCH", `${M}/${m1}`, { ciphertext: "x", sender_device_id: "d", key_epoch: epoch, content: "y" }, "ali"),
    ok: await send("PATCH", `${M}/${m1}`, { ciphertext: "edited", sender_device_id: "zz", key_epoch: epoch }, "ali"),
  };

  const R = (m) => `${M}/${m}/reactions`;
  out.react = {
    blank: await send("POST", R(m1), { emoji: " " }, "bob"),
    custom: await send("POST", R(m1), { emoji: "<:0123456789abcdef>" }, "bob"),
    invalid: await send("POST", R(m1), { emoji: "<3" }, "bob"),
    long: await send("POST", R(m1), { emoji: "a".repeat(33) }, "bob"),
    missing: await send("POST", R("nope"), { emoji: "x" }, "bob"),
    add: await send("POST", R(m1), { emoji: " 👍 " }, "bob"),
    ca: await send("POST", R(m1), { emoji: "👍" }, "cat"),
    own: await send("POST", R(m1), { emoji: "🎉" }, "ali"),
    toNone: await send("POST", R(m3), { emoji: "❤️" }, "ali"),
    toAll: await send("POST", R(m4), { emoji: "&" }, "bob"),
    remove: await send("POST", R(m1), { emoji: "👍" }, "bob"),
    readd: await send("POST", R(m1), { emoji: "👍" }, "bob"),
  };

  out.read = {
    noBody: await send("POST", `${G}/${g1}/read`, undefined, "bob"),
    empty: await send("POST", `${G}/${g1}/read`, "", "bob"),
    bad: await send("POST", `${G}/${g1}/read`, "{", "bob"),
    zero: await send("POST", `${G}/${g1}/read`, { key_epoch: 0 }, "bob"),
    wrong: await send("POST", `${G}/${g1}/read`, { key_epoch: epoch + 1 }, "bob"),
    missing: await send("POST", `${G}/${g1}/read`, { message_id: "nope" }, "bob"),
    msg: await send("POST", `${G}/${g1}/read`, { message_id: m2, key_epoch: epoch }, "cat"),
    back: await send("POST", `${G}/${g1}/read`, { message_id: m1 }, "cat"),
    stranger: await send("POST", `${G}/${g1}/read`, undefined, "stu"),
  };
  out.unread = {
    blank: await send("POST", `${G}/${g1}/unread`, { message_id: " " }, "bob"),
    missing: await send("POST", `${G}/${g1}/unread`, { message_id: "nope" }, "bob"),
    zero: await send("POST", `${G}/${g1}/unread`, { message_id: m1, key_epoch: -1 }, "bob"),
    ok: await send("POST", `${G}/${g1}/unread`, { message_id: m2 }, "bob"),
    noBody: await send("POST", `${G}/${g1}/unread`, "", "bob"),
  };
  out.mute = {
    missing: await send("PATCH", `${G}/${g1}/settings`, {}, "bob"),
    typed: await send("PATCH", `${G}/${g1}/settings`, { is_muted: 1 }, "bob"),
    wrong: await send("PATCH", `${G}/${g1}/settings`, { is_muted: true, key_epoch: 99 }, "bob"),
    on: await send("PATCH", `${G}/${g1}/settings`, { is_muted: true, key_epoch: epoch }, "bob"),
    again: await send("PATCH", `${G}/${g1}/settings`, { is_muted: true }, "bob"),
    mismatch: await send("PATCH", `${G}/${g1}/settings?expected_user_id=x`, { is_muted: false }, "bob"),
    stranger: await send("PATCH", `${G}/${g1}/settings`, { is_muted: true }, "stu"),
  };
  out.getAfter = await send("GET", `${G}/${g1}`, undefined, "bob");

  const P = (m) => `${M}/${m}/pin`;
  out.pins = {
    pin: await send("POST", P(m1), undefined, "bob"),
    again: await send("POST", P(m1), undefined, "ali"),
    pin3: await send("POST", P(m3), undefined, "bob"),
    missing: await send("POST", P("nope"), undefined, "bob"),
    stranger: await send("POST", P(m1), undefined, "stu"),
    list: await send("GET", `${G}/${g1}/pinned`, undefined, "cat"),
    unpin: await send("DELETE", P(m1), undefined, "bob"),
    unpinAgain: await send("DELETE", P(m1), undefined, "bob"),
    listAfter: await send("GET", `${G}/${g1}/pinned?expected_user_id=${id("cat")}`, undefined, "cat"),
  };

  const S = (k) => `${G}/${g1}/send-operations/${k}`;
  out.ops = {
    get: await send("GET", S(key), undefined, "ali"),
    getOther: await send("GET", S(key), undefined, "bob"),
    getShort: await send("GET", S("short"), undefined, "ali"),
    getUnknown: await send("GET", S("req-unknown-0123456"), undefined, "ali"),
    cancelUnknown: await send("POST", `${S("req-cancel-0123456")}/cancel`, undefined, "ali"),
    cancelShort: await send("POST", `${S("bad key!")}/cancel`, undefined, "ali"),
    cancelDone: await send("POST", `${S(key)}/cancel`, undefined, "ali"),
    sendCancelled: await send("POST", M, msg({ client_request_id: "req-cancel-0123456" }), "ali"),
    reconcileDone: await send("POST", `${S(key)}/reconcile`, undefined, "ali"),
  };
  // Seeded committed operations: an old one with two missing uploads, a
  // fresh one, and an old one without files.
  q(`UPDATE group_dm_send_operations SET phase='committed',file_count=2,failed_indices='[]',updated_at=now()-interval '5 minutes' WHERE request_id='req-four-0123456789'`);
  q(`UPDATE group_dm_send_operations SET phase='committed',updated_at=now() WHERE request_id='${key}'`);
  out.ops.reconcileOld = await send("POST", `${S("req-four-0123456789")}/reconcile`, undefined, "cat");
  out.ops.getCompleted = await send("GET", S("req-four-0123456789"), undefined, "cat");
  out.ops.reconcileFresh = await send("POST", `${S(key)}/reconcile`, undefined, "ali");
  out.ops.replayCompleted = await send("POST", M, msg({ ciphertext: "fourth", client_request_id: "req-four-0123456789" }), "cat");

  out.roster = { al: await send("GET", `${G}/${g1}/device-roster`, undefined, "ali"), st: await send("GET", `${G}/${g1}/device-roster`, undefined, "stu") };
  out.call = { al: await send("POST", `${G}/${g1}/call-token`, undefined, "ali"), st: await send("POST", `${G}/${g1}/call-token`, undefined, "stu") };

  out.del = {
    other: await send("DELETE", `${M}/${m1}`, undefined, "bob"),
    ok: await send("DELETE", `${M}/${m2}`, undefined, "ali"),
    again: await send("DELETE", `${M}/${m2}`, undefined, "ali"),
  };
  out.ops.afterDelete = await send("GET", S(key), undefined, "ali");
  out.ops.reconcileDeleted = await send("POST", `${S(key)}/reconcile`, undefined, "ali");

  next = q(`SELECT user_id FROM group_dm_members WHERE group_id='${g1}' AND user_id<>'${id("own")}' ORDER BY joined_at,user_id LIMIT 1`);
  out.leave = {
    mismatch: await send("POST", `${G}/${g1}/leave?expected_user_id=x`, undefined, "own"),
    stranger: await send("POST", `${G}/${g1}/leave`, undefined, "stu"),
    owner: await send("POST", `${G}/${g1}/leave`, undefined, "own"),
    member: await send("POST", `${G}/${g2}/leave`, undefined, "cat"),
    last: await send("POST", `${G}/${g2}/leave`, undefined, "own"),
    gone: await send("GET", `${G}/${g2}`, undefined, "own"),
  };
  out.afterLeave = await send("GET", `${G}/${g1}`, undefined, "ali");
  out.listAfter = await send("GET", G, undefined, "cat");

  // Which cached groups are gone: g2 was deleted by its last member, g1 lives
  // on without its owner. The former member and an outsider ask alike.
  const D = `${G}/deleted`;
  out.deleted = {};
  for (const [k, b] of Object.entries({
    mixed: { group_ids: [g2, g1, "never-was", g2] }, living: { group_ids: [g1] },
    empty: { group_ids: [] }, nullIds: { group_ids: null }, none: {}, noBody: "",
    unknown: { group_ids: [g2], x: 1 }, notList: { group_ids: g2 }, notString: { group_ids: [1] }, nullId: { group_ids: [null] },
    blank: { group_ids: [""] }, badChar: { group_ids: [g2, "a b"] }, nul: { group_ids: ["a\u0000"] },
    long: { group_ids: ["x".repeat(129)] }, longest: { group_ids: ["x".repeat(128)] },
    most: { group_ids: Array(100).fill(g2) }, over: { group_ids: Array(101).fill(g2) }, trailing: `{"group_ids":[]} {}`,
  })) out.deleted[k] = await send("POST", D, b, "cat");
  out.deleted.outsider = await send("POST", D, { group_ids: [g2, g1] }, "stu");
  out.deleted.mismatch = await send("POST", `${D}?expected_user_id=x`, { group_ids: [g2] }, "cat");
  out.deleted.anonymous = sum(await call("POST", D, JSON.stringify({ group_ids: [g2] })));
  out.deleted.get = await send("GET", D, undefined, "cat");

  // Which cached messages are gone, channel, 1:1 and group ids in one list. A living
  // message is never reported, not even to someone who cannot read it.
  const DM = "/api/messages/deleted";
  q(`INSERT INTO dm_channels(id,user1_id,user2_id) VALUES ('ddc','${id("own")}','${id("ali")}')`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content) VALUES ('dalive','ddc','${id("own")}','x')`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,ciphertext,sender_device_id,key_epoch) VALUES ('galive','${g3}','${id("edd")}','p','d',1)`);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('dsv','s','${id("own")}'); INSERT INTO channels(id,server_id,name,type) VALUES ('dch','dsv','c','text'); INSERT INTO messages(id,channel_id,user_id,content) VALUES ('calive','dch','${id("own")}','x')`);
  out.deletedMessages = {};
  for (const [k, b] of Object.entries({
    mixed: { message_ids: ["gone2", "galive", "calive", "dalive", "gone1", "gone2"] }, living: { message_ids: ["dalive", "calive", "galive"] }, groupId: { message_ids: [g3] },
    empty: { message_ids: [] }, nullIds: { message_ids: null }, none: {}, noBody: "", otherField: { group_ids: ["gone1"] },
    unknown: { message_ids: ["gone1"], x: 1 }, notList: { message_ids: "gone1" }, notString: { message_ids: [1] },
    blank: { message_ids: [""] }, badChar: { message_ids: ["gone1", "a b"] }, long: { message_ids: ["x".repeat(129)] },
    most: { message_ids: new Array(500).fill("gone1") }, over: { message_ids: new Array(501).fill("gone1") }, trailing: `{"message_ids":[]} {}`,
  })) out.deletedMessages[k] = await send("POST", DM, b, "stu");
  out.deletedMessages.mismatch = await send("POST", `${DM}?expected_user_id=x`, { message_ids: ["gone1"] }, "stu");
  out.deletedMessages.anonymous = sum(await call("POST", DM, JSON.stringify({ message_ids: ["gone1"] })));
  out.deletedMessages.get = await send("GET", DM, undefined, "stu");
  q(`DELETE FROM messages WHERE id='calive'; DELETE FROM channels WHERE id='dch'; DELETE FROM servers WHERE id='dsv'; DELETE FROM group_dm_messages WHERE id='galive'; DELETE FROM dm_messages WHERE id='dalive'; DELETE FROM dm_channels WHERE id='ddc'`);

  // Go's two caps: 50 pins (seeded in Ed's group) and 10 members.
  await h.register(["gus"]);
  const g3members = ["own", "bob", "cat", "dee", "stu", "blk", "fox", "gus"];
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ${g3members.map((u) => `('${g3}','${id(u)}')`).join(",")}`);
  q(`INSERT INTO group_dm_reads(group_id,user_id) VALUES ${g3members.map((u) => `('${g3}','${id(u)}')`).join(",")}`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,ciphertext,sender_device_id,key_epoch) SELECT 'pin'||n,'${g3}','${id("edd")}','p','d',1 FROM generate_series(1,50) n`);
  q(`INSERT INTO group_dm_pins(group_id,message_id,pinned_by) SELECT '${g3}','pin'||n,'${id("edd")}' FROM generate_series(1,50) n`);
  const g3m = q(`SELECT id FROM group_dm_messages WHERE group_id='${g3}' AND ciphertext='g3'`);
  out.caps = {
    pins: await send("POST", `${G}/${g3}/messages/${g3m}/pin`, undefined, "ali"),
    pinnedAgain: await send("POST", `${G}/${g3}/messages/pin1/pin`, undefined, "ali"),
    members: await send("POST", `${G}/${g3}/members`, { user_id: id("ali") }, "edd"),
  };
  const dump = (sql) => live(ids(anon(q(sql))));
  out.rows = {
    channels: dump(`SELECT id,CASE WHEN owner_id='${next}' THEN 'next-member' ELSE owner_id END,name,coalesce(icon_url,'NULL'),key_epoch,last_source_sequence FROM group_dm_channels ORDER BY name`),
    members: dump(`SELECT g.name,m.user_id,m.is_muted,m.settings_revision FROM group_dm_members m JOIN group_dm_channels g ON g.id=m.group_id ORDER BY g.name,m.joined_at,(SELECT username FROM users WHERE id=m.user_id)`),
    reads: dump(`SELECT g.name,(SELECT username FROM users WHERE id=r.user_id),coalesce(r.last_read_message_id,'NULL'),r.unread_count,r.revision,r.last_read_source_sequence FROM group_dm_reads r JOIN group_dm_channels g ON g.id=r.group_id ORDER BY 1,2`),
    messages: dump(`SELECT id,(SELECT username FROM users WHERE id=user_id),coalesce(content,'NULL'),encryption_version,coalesce(ciphertext,'NULL'),coalesce(sender_device_id,'NULL'),coalesce(e2ee_metadata,'NULL'),key_epoch,coalesce(reply_to_id,'NULL'),edited_at IS NOT NULL,source_sequence FROM group_dm_messages ORDER BY (SELECT name FROM group_dm_channels WHERE id=group_id),source_sequence`),
    reactions: dump(`SELECT group_message_id,(SELECT username FROM users WHERE id=user_id),emoji FROM group_dm_reactions r ORDER BY (SELECT ciphertext FROM group_dm_messages WHERE id=r.group_message_id),2,3`),
    attachments: dump(`SELECT filename,group_message_id,file_url,coalesce(file_size::text,'NULL'),coalesce(file_key_index::text,'NULL') FROM group_dm_attachments ORDER BY filename`),
    pins: dump(`SELECT (SELECT username FROM users WHERE id=pinned_by),message_id FROM group_dm_pins WHERE message_id NOT LIKE 'pin%' ORDER BY 2`),
    ops: dump(`SELECT request_id,(SELECT username FROM users WHERE id=user_id),request_hash,message_id,file_count,phase,failed_indices,cancelled_at IS NOT NULL FROM group_dm_send_operations ORDER BY request_id`),
    notifications: dump(`SELECT id,(SELECT username FROM users WHERE id=user_id),kind,(SELECT username FROM users WHERE id=actor_id),coalesce(message_id,'NULL'),coalesce(group_dm_channel_id,'NULL'),payload,read_at IS NOT NULL FROM notifications ORDER BY 2,created_at,payload`),
  };
  // ---- hub frames: every member's socket (and the outsider's) through a
  // group's life: create, send, reaction, pin, read, mute, rename, a member
  // added and removed (with the rekeys), edit, delete and a leave.
  {
    await sleep(5200);
    // Members joined in one transaction tie on joined_at and then go by
    // their random ids (see norm above): frames list them sorted by name.
    const byId = (v) => {
      if (Array.isArray(v)) return v.map(byId);
      if (v === null || typeof v !== "object") return v;
      const o = Object.fromEntries(Object.entries(v).map(([k, x]) => [k, byId(x)]));
      if (Array.isArray(o.members)) o.members.sort((a, b) => String(a.username ?? nameOf(a.id ?? a.user_id)).localeCompare(String(b.username ?? nameOf(b.id ?? b.user_id))));
      return o;
    };
    const ws = wsClients(h, port, { fix: byId });
    const c = {};
    for (const u of ["own", "ali", "bob", "cat", "stu"]) c[u] = await ws.open(u);
    await ws.drain(c);
    const created = await call("POST", G, JSON.stringify({ name: "ws <g>", user_ids: [id("ali"), id("bob")] }), as("own"));
    const wg = created.json?.data?.id;
    out.wsCreate = mask(await ws.step(c));
    const ep = () => Number(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${wg}'`));
    const WM = `${G}/${wg}/messages`;
    const sent = await call("POST", WM, JSON.stringify({ ciphertext: "w<1>", sender_device_id: "aa", e2ee_metadata: "{}", key_epoch: ep() }), as("ali"));
    const wm = sent.json?.data?.id;
    out.wsSend = mask(await ws.step(c));
    await send("POST", `${WM}/${wm}/reactions`, { emoji: "👍" }, "bob");
    out.wsReact = mask(await ws.step(c));
    await send("POST", `${WM}/${wm}/reactions`, { emoji: "👍" }, "bob");
    out.wsUnreact = mask(await ws.step(c));
    await send("POST", `${WM}/${wm}/pin`, undefined, "own");
    out.wsPin = mask(await ws.step(c));
    await send("POST", `${G}/${wg}/read`, { message_id: wm, key_epoch: ep() }, "bob");
    out.wsRead = mask(await ws.step(c));
    await send("POST", `${G}/${wg}/unread`, { message_id: wm, key_epoch: ep() }, "bob");
    out.wsUnread = mask(await ws.step(c));
    await send("PATCH", `${G}/${wg}/settings`, { is_muted: true, key_epoch: ep() }, "bob");
    out.wsMute = mask(await ws.step(c));
    await send("PATCH", `${G}/${wg}`, { name: "renamed" }, "own");
    out.wsRename = mask(await ws.step(c));
    await send("POST", `${G}/${wg}/members`, { user_id: id("cat") }, "own");
    out.wsAdd = mask(await ws.step(c));
    await send("PATCH", `${WM}/${wm}`, { ciphertext: "w<2>", sender_device_id: "aa", key_epoch: ep() }, "ali");
    out.wsEdit = mask(await ws.step(c));
    await send("DELETE", `${WM}/${wm}`, undefined, "ali");
    out.wsDelete = mask(await ws.step(c));
    await send("DELETE", `${G}/${wg}/members/${id("cat")}`, undefined, "own");
    out.wsRemove = mask(await ws.step(c));
    await send("POST", `${G}/${wg}/leave`, undefined, "bob");
    out.wsLeave = mask(await ws.step(c));
    await send("POST", `${G}/${wg}/leave`, undefined, "own");
    out.wsOwnerLeave = mask(await ws.step(c));
    ws.closeAll();
  }
  out.tables = h.tables().replace(/runtime_telemetry=\d+/, "runtime_telemetry=*");
} catch (e) {
  out.error = String(e.stack ?? e);
}
h.done(out);
