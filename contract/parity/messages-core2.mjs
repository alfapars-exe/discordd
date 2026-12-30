// Channel messages, slice 2, on a fresh database: the channel message
// notification worker (a page boundary past 100 opted-in members,
// malformed, string, case-variant and duplicate-key preferences, ignored
// authors, channel, parent and server mutes, an expired mute, blocks both
// ways, a deleted account, a member who cannot read, an existing mention
// row, a thread message and a hidden channel), reactions (toggle, custom
// emojis, every refusal and the reaction inbox row), pins, read state and
// threads. Run once per server and diff.
// Usage: node contract/parity/messages-core2.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as, label } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Live times keep only their zone and whether the fraction has Go's form.
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,5}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anon(JSON.stringify(v)))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : norm(r.json?.data)];
const sorted = (text) => anon(text).split("\n").sort().join("\n");
// json.Marshal of a string list (HTML escaping), as the stable ids hash it.
const goJson = (v) => JSON.stringify(v).replace(/[<>&\u2028\u2029]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
const sha = (s) => createHash("sha256").update(s).digest("hex");

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave", "erin"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, MANAGE = 1 << 4;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob", "carol", "dave", "erin"].map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mod','s1','Mod','#00FF00',5,${VIEW | READ | SEND | MANAGE},0,0,1,${T}),
     ('mute','s1','Mute','#000000',3,${VIEW | READ},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','mod','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1'),('${id("dave")}','mute','s1'),('${id("erin")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s1','secret','text',1,${T}),
     ('t5','s1','pinned','text',2,${T}), ('v1','s1','voice','voice',3,${T}), ('tx','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  q(`INSERT INTO member_timeouts(server_id,user_id,expires_at,applied_by) VALUES ('s1','${id("carol")}',now() + interval '1 hour','${id("owner")}')`);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url) VALUES ('0123456789abcdef','s1','party','Party',0,'/api/uploads/emojis/0123456789abcdef.png'),
     ('fedcba9876543210','s2','other','Other',0,'/api/uploads/emojis/fedcba9876543210.png')`);
  // 105 members opted in through SQL, plus the variants.
  const on = `{"notifications":{"channelMessageNotifications":true}}`;
  q(`INSERT INTO users(id,username,password_hash) SELECT 'b' || lpad(i::text,3,'0'), 'bulk' || i, 'x' FROM generate_series(1,110) i`);
  q(`INSERT INTO server_members(server_id,user_id) SELECT 's1', 'b' || lpad(i::text,3,'0') FROM generate_series(1,110) i`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) SELECT 'b' || lpad(i::text,3,'0'), 'every', 's1' FROM generate_series(1,110) i WHERE i <> 12`);
  q(`INSERT INTO user_preferences(user_id,data) SELECT 'b' || lpad(i::text,3,'0'), '${on}' FROM generate_series(1,110) i WHERE i > 20`);
  const variants = {
    b001: `{bad`,
    b002: `{"notifications":{"channelMessageNotifications":"true"}}`,
    b003: `{"Notifications":{"ChannelMessageNotifications":true}}`,
    b004: `{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"x":1}}}`,
    b005: `{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"${id("owner")}":true}}}`,
    b006: on, b007: on, b008: on, b009: on, b010: on, b011: on, b012: on,
    b013: `[1]`,
    b014: `{"notifications":{"channelMessageNotifications":false},"notifications":{"channelMessageNotifications":true}}`,
    b015: `{"notifications":{"channelMessageNotifications":true},"Notifications":{"channelMessageNotifications":false}}`,
    b016: `{"notifications":{"channelMessageNotifications":true},"Notifications":{"channelMessageNotifications":"x"}}`,
    b017: `{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"${id("owner")}":false,"${id("alice")}":true}}}`,
    b018: `{"notifications":{"channelMessageNotifications":true},"privacy":null,"voice_settings":{"inputDevice":"x"}}`,
    b019: `{"notifications":{"channelMessageNotifications":true,"reactionMode":"all"}}`,
    b020: `{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":"${id("owner")}"}}`,
  };
  for (const [u, data] of Object.entries(variants)) q(`INSERT INTO user_preferences(user_id,data) VALUES ('${u}', '${data.replace(/'/g, "''")}')`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("alice")}','${on}'), ('${id("bob")}','${on}'), ('${id("dave")}','${on}'),
     ('${id("owner")}','{"notifications":{"reactionMode":"all"}}'), ('${id("erin")}','{"notifications":{"reactionMode":"direct","channelMessageNotifications":true}}')`);
  q(`INSERT INTO channel_mutes(user_id,channel_id,server_id) VALUES ('b006','t1','s1')`);
  q(`INSERT INTO channel_mutes(user_id,channel_id,server_id,muted_until) VALUES ('b007','t1','s1',now() - interval '1 minute')`);
  q(`INSERT INTO server_mutes(user_id,server_id) VALUES ('b008','s1')`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('f1','b009','${id("owner")}','blocked'), ('f2','${id("owner")}','b010','blocked')`);
  q(`UPDATE users SET deleted_at=1 WHERE id='b011'`);

  const send = (method, path, body, u) => call(method, path, body === null ? null : (typeof body === "string" ? body : JSON.stringify(body)), u ? as(u) : {});
  const S = "/api/servers/s1";
  const msg = async (u, ch, content) => {
    const r = await send("POST", `${S}/channels/${ch}/messages`, { content }, u);
    label(r.json.data.id);
    return r.json.data.id;
  };

  // threads
  const m1 = await msg("owner", "t1", `hello <@${id("alice")}>`);
  const m0 = await msg("alice", "t1", "starter by alice");
  const th = (ch = "t1") => `${S}/channels/${ch}/threads`;
  const created = await send("POST", th(), { name: "  Topic  ", message_id: m0 }, "alice");
  const thread = created.json?.data?.id;
  out.threadCreate = (label(thread), sum(created));
  out.threadDuplicate = sum(await send("POST", th(), { name: "again", message_id: m0 }, "alice"));
  out.threadEmptyName = sum(await send("POST", th(), { name: " ", message_id: m1 }, "alice"));
  out.threadLongName = sum(await send("POST", th(), { name: "x".repeat(101), message_id: m1 }, "alice"));
  out.threadSteering = sum(await send("POST", th(), { name: "a\u200bb", message_id: m1 }, "alice"));
  out.threadNoMessage = sum(await send("POST", th(), { name: "n", message_id: " " }, "alice"));
  out.threadBadJson = sum(await send("POST", th(), "{", "alice"));
  out.threadWrongStarter = sum(await send("POST", th("t5"), { name: "n", message_id: m1 }, "alice"));
  out.threadMissingStarter = sum(await send("POST", th(), { name: "n", message_id: "nope" }, "alice"));
  out.threadVoiceParent = sum(await send("POST", th("v1"), { name: "n", message_id: m1 }, "alice"));
  out.threadMissingParent = sum(await send("POST", th("nochan"), { name: "n", message_id: m1 }, "alice"));
  out.threadOtherServer = sum(await send("POST", th("tx"), { name: "n", message_id: m1 }, "owner"));
  out.threadNoSend = sum(await send("POST", th(), { name: "n", message_id: m1 }, "dave"));
  out.threadHidden = sum(await send("POST", th("t2"), { name: "n", message_id: m1 }, "bob"));
  out.threadMismatch = sum(await send("POST", `${th()}?expected_user_id=someone`, { name: "n", message_id: m1 }, "alice"));
  out.threadMatch = sum(await send("GET", `${th()}?expected_user_id=${id("alice")}`, null, "alice"));
  out.threadListEmpty = sum(await send("GET", th("t5"), null, "alice"));
  out.threadListHidden = sum(await send("GET", th("t2"), null, "bob"));
  out.threadGet = sum(await send("GET", `${S}/threads/${thread}`, null, "bob"));
  out.threadGetText = sum(await send("GET", `${S}/threads/t1`, null, "bob"));
  out.threadGetMissing = sum(await send("GET", `${S}/threads/nope`, null, "bob"));
  out.threadGetOther = sum(await send("GET", `/api/servers/s2/threads/${thread}`, null, "owner"));
  out.threadArchiveBob = sum(await send("PATCH", `${S}/threads/${thread}`, { archived: true }, "bob"));
  out.threadArchiveBad = sum(await send("PATCH", `${S}/threads/${thread}`, { archived: "yes" }, "alice"));
  out.threadArchive = sum(await send("PATCH", `${S}/threads/${thread}`, { archived: true }, "alice"));
  out.threadListActive = sum(await send("GET", th(), null, "bob"));
  out.threadListArchived = sum(await send("GET", `${th()}?archived=true`, null, "bob"));
  out.threadSendArchived = sum(await send("POST", `${S}/channels/${thread}/messages`, { content: "x" }, "owner"));
  out.threadUnarchive = sum(await send("PATCH", `${S}/threads/${thread}`, { archived: false }, "owner"));
  const m2 = await msg("owner", thread, "in the thread");
  const m3 = await msg("owner", "t2", "secret");
  const m4 = await msg("erin", "t1", "erin writes");
  out.threadListReplies = sum(await send("GET", th(), null, "bob"));

  // reactions
  const R = (m, s = "s1") => `/api/servers/${s}/messages/${m}/reactions`;
  const react = async (u, m, emoji, s) => sum(await send("POST", R(m, s), emoji === undefined ? "{}" : (typeof emoji === "string" ? { emoji } : emoji), u));
  out.reactAdd = await react("alice", m1, " 👍 ");
  out.reactRemove = await react("alice", m1, "👍");
  out.reactReadd = await react("alice", m1, "👍");
  out.reactAmp = await react("bob", m1, "a&b");
  out.reactCustom = await react("bob", m1, "<:0123456789abcdef>");
  out.reactAnimatedMismatch = await react("bob", m1, "<a:0123456789abcdef>");
  out.reactForeignEmoji = await react("bob", m1, "<:fedcba9876543210>");
  out.reactUnknownEmoji = await react("bob", m1, "<:aaaaaaaaaaaaaaaa>");
  out.reactEmpty = await react("bob", m1, "  ");
  out.reactMissingField = await react("bob", m1);
  out.reactTooLong = await react("bob", m1, "x".repeat(33));
  out.reactMarkup = await react("bob", m1, "<b>");
  out.reactControl = await react("bob", m1, "a\u0007");
  out.reactBidi = await react("bob", m1, "a\u202e");
  out.reactBadJson = sum(await send("POST", R(m1), "[", "bob"));
  out.reactMissingMessage = await react("bob", "nope", "👍");
  out.reactOtherServer = await react("owner", m1, "👍", "s2");
  out.reactTimedOut = await react("carol", m1, "👍");
  out.reactHidden = await react("bob", m3, "👍");
  out.reactOwnMessage = await react("owner", m1, "🎉");
  out.reactDirectAuthor = await react("bob", m4, "🎉");
  out.reactThread = await react("bob", m2, "🧵");
  // The emoji turns animated: bob's static reaction may only be taken back.
  q(`UPDATE server_emojis SET animated=1 WHERE id='0123456789abcdef'`);
  out.reactCustomRemoveOnly = await react("bob", m1, "<:0123456789abcdef>");
  out.reactCustomRemoveNothing = await react("bob", m1, "<:0123456789abcdef>");
  q(`UPDATE server_emojis SET animated=2 WHERE id='0123456789abcdef'`);
  out.reactCustomBadFlag = await react("bob", m1, "<:0123456789abcdef>");
  out.reactions = sorted(q(`SELECT string_agg(concat_ws(' ', message_id, user_id, emoji), E'\n') FROM reactions`));

  // pins
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) SELECT 'p' || lpad(i::text,3,'0'), 't5', '${id("bob")}', 'pin ' || i, ${T} + i * interval '1 second' FROM generate_series(1,51) i`);
  q(`INSERT INTO pinned_messages(id,message_id,channel_id,pinned_by,created_at) SELECT 'pin' || lpad(i::text,3,'0'), 'p' || lpad(i::text,3,'0'), 't5', '${id("alice")}', ${T} + i * interval '1 second' FROM generate_series(1,50) i`);
  q(`UPDATE messages SET edited_at=${T} WHERE id='p002'`);
  const P = (ch, m) => `${S}/channels/${ch}/messages/${m}/pin`;
  out.pinFull = sum(await send("POST", P("t5", "p051"), null, "alice"));
  out.pinListSeeded = sum(await send("GET", `${S}/channels/t5/pins`, null, "bob"));
  out.pinList = sum(await send("GET", `${S}/channels/t1/pins`, null, "bob"));
  out.pinByBob = sum(await send("POST", P("t1", m1), null, "bob"));
  out.pin = sum(await send("POST", P("t1", m1), null, "alice"));
  out.pinAgain = sum(await send("POST", P("t1", m1), null, "alice"));
  out.pinWrongChannel = sum(await send("POST", P("t5", m1), null, "alice"));
  out.pinMissing = sum(await send("POST", P("t1", "nope"), null, "alice"));
  out.pinOtherServer = sum(await send("POST", P("tx", m1), null, "alice"));
  out.pinMissingChannel = sum(await send("POST", P("nochan", m1), null, "alice"));
  out.pinListAfter = sum(await send("GET", `${S}/channels/t1/pins`, null, "bob"));
  out.pinListHidden = sum(await send("GET", `${S}/channels/t2/pins`, null, "bob"));
  out.pinListOther = sum(await send("GET", `${S}/channels/tx/pins`, null, "owner"));
  out.unpinByBob = sum(await send("DELETE", P("t1", m1), null, "bob"));
  out.unpin = sum(await send("DELETE", P("t1", m1), null, "alice"));
  out.unpinAgain = sum(await send("DELETE", P("t1", m1), null, "alice"));
  out.pinsStored = q(`SELECT count(*) FROM pinned_messages`);

  // read state
  const RD = (ch, what = "read") => `${S}/channels/${ch}/${what}`;
  out.unreadsBefore = sum(await send("GET", `${S}/channels/unread`, null, "bob"));
  out.read = sum(await send("POST", RD("t1"), { message_id: m1 }, "bob"));
  out.readEmpty = sum(await send("POST", RD("t1"), { message_id: "  " }, "bob"));
  out.readMissing = sum(await send("POST", RD("t1"), { message_id: "nope" }, "bob"));
  out.readWrongChannel = sum(await send("POST", RD("t5"), { message_id: m1 }, "bob"));
  out.readHiddenAllowed = sum(await send("POST", RD("t2"), { message_id: m3 }, "bob"));
  out.readBadJson = sum(await send("POST", RD("t1"), "x", "bob"));
  out.unreadsAfterRead = sum(await send("GET", `${S}/channels/unread`, null, "bob"));
  out.markUnread = sum(await send("POST", RD("t1", "unread"), { message_id: m1 }, "bob"));
  out.markUnreadHidden = sum(await send("POST", RD("t2", "unread"), { message_id: m3 }, "bob"));
  out.markUnreadMissingChannel = sum(await send("POST", RD("nochan", "unread"), { message_id: m1 }, "bob"));
  out.markUnreadMissing = sum(await send("POST", RD("t1", "unread"), { message_id: "nope" }, "bob"));
  out.markUnreadEmpty = sum(await send("POST", RD("t1", "unread"), {}, "bob"));
  out.unreadsAlice = sum(await send("GET", `${S}/channels/unread`, null, "alice"));
  out.readAll = sum(await send("POST", `${S}/channels/read-all`, null, "bob"));
  out.unreadsAfterAll = sum(await send("GET", `${S}/channels/unread`, null, "bob"));
  out.channelReads = sorted(q(`SELECT string_agg(concat_ws(' ', user_id, channel_id, coalesce(last_read_message_id,'-'), last_read_source_sequence, unread_count), E'\n') FROM channel_reads`));

  // The notification worker drains its jobs; the outbox drains after it.
  for (let i = 0; i < 160 && q("SELECT count(*) FROM channel_message_notification_jobs") !== "0"; i++) await sleep(250);
  for (let i = 0; i < 160 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(250);
  out.jobsLeft = q("SELECT count(*) FROM channel_message_notification_jobs");
  const rows = q(`SELECT string_agg(concat_ws('|', id, user_id, kind, coalesce(actor_id,'-'), coalesce(server_id,'-'), coalesce(channel_id,'-'), coalesce(message_id,'-'), coalesce(dm_channel_id,'-'), payload, read_at IS NULL), E'\n') FROM notifications`);
  out.notifications = sorted(rows.split("\n").filter(Boolean).map((line) => {
    const [nid, user, kind, actor, server, channel, message, ...rest] = line.split("|");
    const payload = rest.slice(1, -1).join("|");
    let want = "";
    if (nid.startsWith("channel-message-")) want = `channel-message-${sha(goJson(["channel", user, channel, message]))}`;
    if (nid.startsWith("reaction-")) want = `reaction-${sha(goJson([user, actor, message, JSON.parse(payload).emoji]))}`;
    const shape = want ? (nid === want ? "stable-id" : `BAD-ID ${nid}`) : `random-id(${nid.length})`;
    return [shape, user, kind, actor, server, channel, message, ...rest].join(" ");
  }).join("\n"));
  out.outbox = sorted(q(`SELECT string_agg(concat_ws(' ', channel_id, op, coalesce(recipient_id,'-'), published_at IS NOT NULL), E'\n') FROM channel_delivery_outbox WHERE op='notification_create'`));
  out.tables = h.tables();

  // ---- hub frames: each online member's view of pins, reactions (with the
  // author's reaction inbox row) and thread events; dave reads but cannot
  // see t2, erin's reactionMode is direct.
  const ws = wsClients(h, port);
  const c = {};
  for (const u of ["owner", "alice", "bob", "dave", "erin"]) c[u] = await ws.open(u);
  await ws.drain(c);
  const wm = await msg("owner", "t1", "ws <b>&");
  const we = await msg("erin", "t1", "by erin");
  // Rust's notification worker has no queue waker (up to 5 s idle poll):
  // wait for the jobs and the outbox to drain before reading the frames.
  for (let i = 0; i < 80 && q("SELECT count(*) FROM channel_message_notification_jobs") !== "0"; i++) await sleep(250);
  for (let i = 0; i < 80 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(250);
  out.wsSend = await ws.step(c, 1000);
  await send("POST", P("t1", wm), null, "alice");
  out.wsPin = await ws.step(c);
  await send("DELETE", P("t1", wm), null, "alice");
  out.wsUnpin = await ws.step(c);
  await send("POST", R(wm), { emoji: "\u{1F44D}" }, "bob");
  out.wsReact = await ws.step(c);
  await send("POST", R(wm), { emoji: "<a&b>" }, "dave");
  out.wsReactSecond = await ws.step(c);
  await send("POST", R(wm), { emoji: "\u{1F44D}" }, "bob");
  await send("POST", R(wm), { emoji: "<a&b>" }, "dave");
  out.wsUnreact = await ws.step(c);
  await send("POST", R(we), { emoji: "\u{1F44D}" }, "bob");
  out.wsReactDirect = await ws.step(c);
  const wt = await send("POST", th(), { name: "ws thread", message_id: wm }, "bob");
  out.wsThread = await ws.step(c);
  await send("PATCH", `${S}/threads/${wt.json?.data?.id}`, { archived: true }, "owner");
  out.wsThreadArchive = await ws.step(c);
  ws.closeAll();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
