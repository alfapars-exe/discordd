// The spam inbox on a fresh database: the strict body (unknown keys, a
// second value, the 8 KiB cap), validation order, the read gate per source
// (channel, DM, group; missing, foreign, hidden and own messages), stale
// revisions, the upsert that keeps an unchanged revision, the 5000-entry
// limit, keyset pages and cursors (seeded rows with fixed text times, bad
// cursors), the availability re-check of List, decisions (dismiss without
// the read gate, restore with it) and the spam_decision event. Run once per
// server and diff.
// Usage: node contract/parity/spam.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";
import { listen, ops } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const live = (s) => s.replace(/\b(?!2025-0[35]-0[46])\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d(:\d\d)?)?/g, "<live>");
const mask = (v) => (v === undefined ? "<no data>" : JSON.parse(live(anon(JSON.stringify(v)))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : mask(r.json?.data), r.text.endsWith("\n")];
// A cursor holds a live created_at: show its decoded form, masked.
const cursorView = (c) => (c ? live(anon(Buffer.from(c, "base64url").toString())) : c);
const pageSum = (r) => {
  const s = sum(r);
  if (s[4] && typeof s[4] === "object" && "entries" in s[4]) s[4] = { ...s[4], next_cursor: cursorView(r.json.data.next_cursor) };
  return s;
};

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "botty"]);
  const id = (u) => users[u].id;
  const send = async (method, path, body, u = "alice") =>
    sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','every','s1'),('${id("bob")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}),
     ('t2','s1','hidden','text',1,${T}), ('tx','s2','other','text',0,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("owner")}','hi',${T}),
     ('m2','t2','${id("owner")}','secret',${T}), ('m3','t1','${id("alice")}','mine',${T}), ('mx','tx','${id("owner")}','x',${T}),
     ('m4','t1','${id("bob")}','b',${T}), ('m5','t1','${id("bob")}','c',${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,edited_at,created_at) VALUES ('me','t1','${id("owner")}','edited',TIMESTAMPTZ '2025-05-06 07:08:09.1+00',${T})`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('d1','${id("alice")}','${id("owner")}',${T}), ('d2','${id("bob")}','${id("owner")}',${T})`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content,created_at) VALUES ('dm1','d1','${id("owner")}','yo',${T}), ('dm2','d1','${id("alice")}','own',${T}), ('dm3','d2','${id("owner")}','x',${T})`);
  q(`INSERT INTO group_dm_channels(id,owner_id,name,call_room_key,created_at) VALUES ('g1','${id("owner")}','Group','room-g1',${T})`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('g1','${id("owner")}'),('g1','${id("alice")}')`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,content,key_epoch,created_at) VALUES ('gm1','g1','${id("owner")}','g',1,${T})`);

  const ticket = (await call("POST", "/api/auth/ws-ticket", "", as("alice"))).json?.data?.ticket;
  const ws = await listen(port, ticket);

  const ref = (kind, channel, message, extra = {}) => ({ source_kind: kind, channel_id: channel, message_id: message, revision: "original", reasons: ["credential-link"], ...extra });
  // ---------------------------------------------------------------- record
  for (const [name, body] of Object.entries({
    empty: "", syntax: "{", arr: "[]", str: `"x"`, nul: "null", obj: "{}",
    unknown: { ...ref("channel", "t1", "m1"), extra: 1 },
    userIdKey: { ...ref("channel", "t1", "m1"), UserID: "x" },
    second: `${JSON.stringify(ref("channel", "t1", "m1"))} {}`,
    trailingGarbage: `${JSON.stringify(ref("channel", "t1", "m1"))} x`,
    trailingSpace: `${JSON.stringify(ref("channel", "t1", "m4"))} \n\t`,
    big: { ...ref("channel", "t1", "m1"), status: "x".repeat(8200) },
    typeReason: { ...ref("channel", "t1", "m1"), reasons: "credential-link" },
    typeUnavailable: { ...ref("channel", "t1", "m1"), unavailable: "yes" },
    badKind: ref("server", "t1", "m1"),
    spaced: ref("channel", " t1", "m1"),
    emptyMsg: ref("channel", "t1", ""),
    longRef: ref("channel", "t1", "m".repeat(129)),
    badRevision: ref("channel", "t1", "m1", { revision: "yesterday" }),
    longRevision: ref("channel", "t1", "m1", { revision: `2025-05-06T07:08:09.${"1".repeat(60)}Z` }),
    noReasons: ref("channel", "t1", "m1", { reasons: [] }),
    nullReasons: ref("channel", "t1", "m1", { reasons: null }),
    fourReasons: ref("channel", "t1", "m1", { reasons: ["credential-link", "mass-mention-links", "repeated-links", "repeated-links"] }),
    dupReason: ref("channel", "t1", "m1", { reasons: ["repeated-links", "repeated-links"] }),
    unknownReason: ref("channel", "t1", "m1", { reasons: ["phishing"] }),
    missing: ref("channel", "t1", "nope"),
    mismatch: ref("channel", "t2", "m1"),
    hidden: ref("channel", "t2", "m2"),
    foreignServer: ref("channel", "tx", "mx"),
    own: ref("channel", "t1", "m3"),
    stale: ref("channel", "t1", "me"),
    dmMissing: ref("dm", "d1", "nope"),
    dmMismatch: ref("dm", "d2", "dm1"),
    dmForeign: ref("dm", "d2", "dm3"),
    dmOwn: ref("dm", "d1", "dm2"),
    groupMissing: ref("group", "g1", "nope"),
    groupNotMember: ref("group", "g2", "gm1"),
    okChannel: ref("channel", "t1", "m1", { reasons: ["repeated-links", "credential-link"], status: "dismissed", created_at: "x", unavailable: true, server_id: "zz", author_id: "zz" }),
    okEdited: ref("channel", "t1", "me", { revision: "2025-05-06T07:08:09.1Z", reasons: ["mass-mention-links"] }),
    okEditedOffset: ref("channel", "t1", "me", { revision: "2025-05-06T09:08:09.10+02:00" }),
    okDm: ref("dm", "d1", "dm1"),
    okGroup: ref("group", "g1", "gm1"),
    folded: `{"SOURCE_KIND":"channel","Channel_ID":"t1","message_id":"m5","revision":"original","reasons":["repeated-links"]}`,
  })) out[`record_${name}`] = await send("POST", "/api/users/me/spam", body);
  out.groupNotMemberBob = await send("POST", "/api/users/me/spam", ref("group", "g1", "gm1"), "bob");
  const rows = () => anon(q(`SELECT source_kind, channel_id, message_id, revision, reasons, status, created_at = updated_at FROM spam_inbox s ORDER BY (SELECT u.username FROM users u WHERE u.id=s.user_id), source_kind, message_id`));
  out.rows1 = rows();
  out.recordAgain = await send("POST", "/api/users/me/spam", ref("dm", "d1", "dm1", { reasons: ["repeated-links"] }));
  out.rows2 = rows();

  // ---------------------------------------------------------------- list
  const list = async (qs = "", u = "alice", path = "/api/users/me/spam") => pageSum(await call("GET", `${path}${qs}`, undefined, as(u)));
  out.list = await list();
  out.listEmpty = await list("", "bob");
  // Unavailable: the message edited after the record, a hidden channel.
  q(`UPDATE messages SET edited_at=TIMESTAMPTZ '2025-05-06 07:08:10+00' WHERE id='m4'`);
  q(`DELETE FROM group_dm_messages WHERE id='gm1'`);
  out.listUnavailable = await list();
  // Seeded rows with fixed text times for the keyset.
  q(`INSERT INTO spam_inbox(user_id,source_kind,channel_id,message_id,revision,reasons,status,created_at,updated_at) VALUES
     ('${id("bob")}','channel','t1','k1','original','["credential-link"]','quarantined','2025-03-04 10:11:12','2025-03-04 10:11:12'),
     ('${id("bob")}','channel','t1','k2','original','["credential-link"]','quarantined','2025-03-04 10:11:12','2025-03-04 10:11:12'),
     ('${id("bob")}','dm','d1','k3','original','null','quarantined','2025-03-04 10:11:12','2025-03-04 10:11:12'),
     ('${id("bob")}','group','g1','k4','original','[]','quarantined','2025-03-04 10:11:13.5','2025-03-04 10:11:12'),
     ('${id("bob")}','channel','t1','k5','original','["a<b>&"]','quarantined','2025-03-04 10:11:11+00','2025-03-04 10:11:12'),
     ('${id("bob")}','channel','t1','k6','original','["x"]','restored','2025-03-04 10:11:10','2025-03-04 10:11:12'),
     ('${id("bob")}','dm','d1','k7','original','["x"]','dismissed','2025-02-30 10:11:10','2025-03-04 10:11:12')`);
  const pages = [];
  let cursor = "";
  for (let i = 0; i < 5; i++) {
    const r = await call("GET", `/api/users/me/spam?limit=2${cursor ? `&cursor=${cursor}` : ""}`, undefined, as("bob"));
    pages.push(pageSum(r));
    cursor = r.json?.data?.next_cursor;
    if (!cursor) break;
  }
  out.pages = pages;
  for (const [name, qs] of Object.entries({
    limitText: "?limit=abc", limitZero: "?limit=0", limit101: "?limit=101", limitPlus: "?limit=+1", limitHuge: "?limit=99999999999999999999",
    limitNeg: "?limit=-1", limitSpace: "?limit=%201",
    cursorLong: `?cursor=${"a".repeat(1025)}`, cursorBad: "?cursor=***", cursorPadded: `?cursor=${Buffer.from('["a","b","c"]').toString("base64")}`,
    cursorObj: `?cursor=${Buffer.from('{"a":1}').toString("base64url")}`, cursorTwo: `?cursor=${Buffer.from('["a","b"]').toString("base64url")}`,
    cursorNum: `?cursor=${Buffer.from('["a",1,"c"]').toString("base64url")}`, cursorNull: `?cursor=${Buffer.from('["2025-03-04 10:11:12",null,"zz"]').toString("base64url")}`,
    cursorTrail: `?cursor=${Buffer.from('["a","b","c"] x').toString("base64url")}`,
    cursorFuture: `?cursor=${Buffer.from('["9999","z","z"]').toString("base64url")}`,
    cursorNewline: `?cursor=${Buffer.from('["9999","z","z"]').toString("base64url").replace(/^(.{4})/, "$1%0A")}`,
  })) out[`list_${name}`] = await list(qs, "bob");
  out.decisionsBob = await list("?limit=1", "bob", "/api/users/me/spam/decisions");
  const r2 = await call("GET", "/api/users/me/spam/decisions?limit=1", undefined, as("bob"));
  out.decisionsBob2 = await list(`?limit=1&cursor=${r2.json?.data?.next_cursor}`, "bob", "/api/users/me/spam/decisions");

  // ---------------------------------------------------------------- decisions
  ws.take();
  for (const [name, [path, body]] of Object.entries({
    dismissEmpty: ["dismiss", ""], dismissUnknown: ["dismiss", { ...ref("channel", "t1", "m1"), x: 1 }],
    dismissBadRef: ["dismiss", ref("channel", "t1", " m1")], dismissNoReasonsOk: ["dismiss", ref("channel", "t1", "m1", { reasons: [] })],
    dismissAgain: ["dismiss", ref("channel", "t1", "m1")],
    dismissWrongRevision: ["dismiss", ref("dm", "d1", "dm1", { revision: "2025-05-06T07:08:09Z" })],
    dismissMissing: ["dismiss", ref("group", "g1", "nope")],
    dismissGoneMessage: ["dismiss", ref("group", "g1", "gm1")],
    restoreStale: ["restore", ref("channel", "t1", "m4")],
    restoreHiddenMissing: ["restore", ref("channel", "t2", "m2")],
    restoreEdited: ["restore", ref("channel", "t1", "me", { revision: "2025-05-06T07:08:09.1Z", reasons: null })],
    restoreNotRecorded: ["restore", ref("dm", "d1", "dm1", { revision: "original" })],
    restoreFolded: ["restore", `{"Source_Kind":"channel","channel_id":"t1","message_id":"m5","revision":"original"}`],
  })) out[`decide_${name}`] = await send("POST", `/api/users/me/spam/${path}`, body);
  await new Promise((r) => setTimeout(r, 400));
  out.events = mask(ops(ws.take(), ["spam_decision"]));
  out.rows3 = rows();
  out.decisions = await list("", "alice", "/api/users/me/spam/decisions");
  out.listAfter = await list();

  // ---------------------------------------------------------------- limits
  q(`UPDATE users SET is_bot=1 WHERE id='${id("botty")}'`);
  out.bot = [await send("GET", "/api/users/me/spam", undefined, "botty"), await send("POST", "/api/users/me/spam", ref("channel", "t1", "m1"), "botty")];
  q(`INSERT INTO spam_inbox(user_id,source_kind,channel_id,message_id,revision,reasons) SELECT '${id("bob")}','channel','t1','f'||g,'original','[]' FROM generate_series(1,4993) g`);
  out.atLimit = q(`SELECT count(*) FROM spam_inbox WHERE user_id='${id("bob")}'`);
  out.limitRecord = await send("POST", "/api/users/me/spam", ref("dm", "d2", "dm3"), "bob");
  out.limitUpdateExisting = await send("POST", "/api/users/me/spam", ref("channel", "t1", "k1", { revision: "original" }), "bob");
  out.anon = sum(await call("GET", "/api/users/me/spam"));
  ws.end();
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
