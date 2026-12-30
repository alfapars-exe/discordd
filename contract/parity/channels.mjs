// Channel writes on a fresh database: create (positions per category, the
// voice bitrate, the one-audit-channel rule, category checks, refused names,
// types and topics), update (renames, topics, category moves, the voice
// fields Go answers but does not store, the audit channel's locks), delete
// (saved references, inbox rows, the entrance switch and upload files, inside
// and outside the upload directory) and reorder (moves, refusals, redacted
// ids), with the audit rows each write leaves. Run once per server and diff.
// Usage: node contract/parity/channels.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
// The upload directory, and a file outside it that a traversal URL names.
const area = join(tmpdir(), `hichat-parity-channels-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
for (const d of ["a", "keep", "emptydir"]) mkdirSync(join(uploads, d), { recursive: true });
const files = { inside: join(uploads, "a", "one.png"), second: join(uploads, "two.png"), outside: join(area, "outside.png"), kept: join(uploads, "keep", "k.png") };
for (const f of Object.values(files)) writeFileSync(f, "x");
process.env.UPLOAD_DIR = uploads;
process.on("exit", () => rmSync(area, { recursive: true, force: true }));

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/"(?!2025-|0001-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET display_name='Own <er> & "co"', avatar_url='/api/uploads/av.png' WHERE id='${id("owner")}'`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T}), ('s3','Broken','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s2','${id("owner")}'),('s3','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${4096 | 2048},1,0,0,${T}),
     ('r_owner','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}), ('r_owner3','s3','Owner','#FF0000',9,512,0,1,1,${T}),
     ('r_mod','s1','Mod','#00FF00',5,${4096 | 2048 | 1},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("owner")}','r_owner2','s2'),('${id("owner")}','r_owner3','s3'),
     ('${id("alice")}','r_mod','s1'),('${id("alice")}','r_every','s1'),('${id("bob")}','r_every','s1')`);
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES ('c1','s1','General',0,${T}), ('c2','s1','Staff',1,${T}), ('cx','s2','Elsewhere',0,${T})`);
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES ('cnoserver',NULL,'No server',0,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,topic,position,user_limit,bitrate,created_at) VALUES
     ('t1','s1','general','text','c1','Hi',3,0,64000,${T}), ('t2','s1','random','text',NULL,NULL,7,0,64000,${T}),
     ('v1','s1','Voice','voice','c2',NULL,0,5,96000,${T}), ('aud','s1','denetim','audit',NULL,NULL,9,0,64000,${T}),
     ('tx','s2','elsewhere','text','c1',NULL,40,0,64000,${T}), ('vx','s2','vx','voice','cx',NULL,0,0,64000,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,position,user_limit,bitrate,created_at) VALUES ('brk','s3','broken','text',NULL,0,NULL,64000,${T})`);
  // t1's history: messages with attachments, a bookmark, inbox rows, a
  // queued notification job and the entrance switch.
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("owner")}','hi',${T}), ('m2','t1','${id("owner")}','yo',${T}), ('m3','t2','${id("owner")}','keep',${T})`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url) VALUES ('a1','m1','one.png','/api/uploads/a/one.png'), ('a2','m1','two.png','/api/uploads/two.png'),
     ('a3','m2','out.png','/api/uploads/../outside.png'), ('a4','m2','ext.png','https://cdn.example/x.png'), ('a5','m2','dir','/api/uploads/emptydir'),
     ('a6','m2','none','/api/uploads/missing.png'), ('a7','m2','blank','/api/uploads/'), ('a8','m3','k.png','/api/uploads/keep/k.png')`);
  q(`INSERT INTO saved_messages(id,user_id,message_id) VALUES ('sv1','${id("alice")}','m1'), ('sv2','${id("alice")}','m3')`);
  q(`INSERT INTO notifications(id,user_id,kind,server_id,channel_id,message_id) VALUES ('n1','${id("alice")}','mention','s1','t1','m1'), ('n2','${id("alice")}','mention','s1','t2','m3')`);
  q(`INSERT INTO channel_message_notification_jobs(message_id,server_id,channel_id,actor_id,next_attempt_at) VALUES ('m2','s1','t1','${id("owner")}','2099-01-01')`);
  q(`INSERT INTO channel_entrance_disabled(channel_id,server_id) VALUES ('t1','s1'), ('v1','s1')`);

  const send = (method, path, body, u) => call(method, path, body, as(u));
  const C = "/api/servers/s1/channels";
  const post = async (body, u = "owner", path = C) => sum(await send("POST", path, typeof body === "string" ? body : JSON.stringify(body), u));
  // create
  out.createText = await post({ name: "  news ", type: "text", category_id: "c1", topic: "  t  " }, "alice");
  out.createUncat = await post({ name: "loose", type: "text" });
  out.createVoice = await post({ name: "talk", type: "voice", category_id: "c2", topic: "   " });
  out.createQuoted = await post({ name: `a"b\\c é 😀`, type: "text", category_id: "c2" });
  out.createAuditDup = await post({ name: "audit2", type: "audit" });
  out.createAuditS2 = await post({ name: "denetim", type: "audit" }, "owner", "/api/servers/s2/channels");
  out.createAuditBroken = await post({ name: "denetim", type: "audit" }, "owner", "/api/servers/s3/channels");
  out.createForeignCat = await post({ name: "x", type: "text", category_id: "cx" });
  out.createMissingCat = await post({ name: "x", type: "text", category_id: "nope" });
  out.createNoServerCat = await post({ name: "x", type: "text", category_id: "cnoserver" });
  out.createBadType = await post({ name: "x", type: "thread" });
  out.createNoType = await post({ name: "x" });
  out.createLongTopic = await post({ name: "x", type: "text", topic: "é".repeat(1025) });
  out.createMaxTopic = await post({ name: "maxtopic", type: "text", topic: " " + "é".repeat(1024) + " " });
  out.createSteer = await post({ name: "a\u202eb", type: "text" });
  out.createSteerTopic = await post({ name: "steertopic", type: "text", topic: "a\u202eb" });
  out.createLong = await post({ name: "x".repeat(51), type: "text" });
  for (const [k, body] of Object.entries({ empty: "", nul: "null", arr: "[]", num: `{"name":"x","type":"text","category_id":5}`, syntax: `{"name":` }))
    out[`create_${k}`] = await post(body);
  out.createBob = await post({ name: "x", type: "text" }, "bob");
  out.createCarol = await post({ name: "x", type: "text" }, "carol");

  // update
  const patch = async (ch, body, u = "owner", srv = "s1") => sum(await send("PATCH", `/api/servers/${srv}/channels/${ch}`, typeof body === "string" ? body : JSON.stringify(body), u));
  out.rename = await patch("t2", { name: " renamed ", topic: " new topic " }, "alice");
  out.sameName = await patch("t2", { name: "renamed", topic: "" });
  out.topicNull = await patch("t2", { topic: null });
  out.moveCat = await patch("t2", { category_id: "c2" });
  out.uncat = await patch("t2", { category_id: "" });
  out.moveForeign = await patch("t2", { category_id: "cx" });
  out.moveMissing = await patch("t2", { category_id: "nope" });
  out.voiceFields = await patch("v1", { bitrate: 8000, user_limit: 99 });
  out.textVoiceFields = await patch("t2", { bitrate: 384000, user_limit: 0 });
  out.badBitrate = await patch("v1", { bitrate: 7999 });
  out.badLimit = await patch("v1", { user_limit: 100 });
  out.fracBitrate = await patch("v1", `{"bitrate":8000.5}`);
  out.auditRename = await patch("aud", { name: "other" });
  out.auditSame = await patch("aud", { name: " denetim ", topic: "log" });
  out.foreign = await patch("tx", { name: "y" });
  out.missing = await patch("nope", { name: "y" });
  out.broken = await patch("brk", { name: "y" }, "owner", "s3");
  out.updateEmptyBody = await patch("t2", "");
  out.updateBob = await patch("t2", { name: "y" }, "bob");

  // reorder
  const R = `${C}/reorder`;
  const reorder = async (body, u = "owner") => sum(await send("PATCH", R, typeof body === "string" ? body : JSON.stringify(body), u));
  out.reorder = await reorder({ items: [{ id: "t2", position: 1, category_id: "c1" }, { id: "t1", position: 0 }, { id: "v1", position: 2, category_id: "" }] }, "alice");
  out.reorderNullCat = await reorder(`{"items":[{"id":"v1","position":4,"category_id":null}]}`);
  out.reorderDup = await reorder({ items: [{ id: "token=abc", position: 1 }, { id: "token=abc", position: 2 }] });
  out.reorderNeg = await reorder({ items: [{ id: "t1", position: -1 }] });
  out.reorderNoId = await reorder(`{"items":[null]}`);
  out.reorderEmpty = await reorder(`{"items":[]}`);
  out.reorderForeign = await reorder({ items: [{ id: "tx", position: 1 }] });
  out.reorderMissing = await reorder({ items: [{ id: "nope", position: 1 }] });
  out.reorderForeignCat = await reorder({ items: [{ id: "t1", position: 1, category_id: "cx" }] });
  out.reorderMissingCat = await reorder({ items: [{ id: "t1", position: 1, category_id: "nope" }] });
  out.reorderBad = await reorder(`{"items":[{"id":"t1","position":"1"}]}`);
  out.reorderBob = await reorder({ items: [{ id: "t1", position: 1 }] }, "bob");

  // delete
  const del = async (ch, u = "owner", srv = "s1") => sum(await send("DELETE", `/api/servers/${srv}/channels/${ch}`, undefined, u));
  out.delAudit = await del("aud");
  out.delText = await del("t1", "alice");
  out.delAgain = await del("t1");
  out.delVoice = await del("v1");
  out.delForeign = await del("tx");
  out.delBroken = await del("brk", "owner", "s3");
  out.delBob = await del("t2", "bob");

  // The audit writer is asynchronous: wait for its rows to settle.
  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q("SELECT count(*) FROM audit_logs");
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
  out.audit = anon(q(`SELECT server_id, coalesce(actor_user_id,'-'), coalesce(target_user_id,'-'), event_type, metadata, coalesce(actor_snapshot,'-'), coalesce(target_snapshot,'-'), length(id), created_at > now() - interval '1 hour' FROM audit_logs ORDER BY event_type, metadata`));
  out.channels = anon(q(`SELECT id, server_id, name, type, coalesce(category_id,'NULL'), coalesce(topic,'NULL'), position, coalesce(user_limit::text,'NULL'), bitrate, created_at IS NULL FROM channels ORDER BY server_id, name, type`));
  out.history = q(`SELECT (SELECT string_agg(id, ',' ORDER BY id) FROM messages), (SELECT string_agg(id, ',' ORDER BY id) FROM attachments), (SELECT string_agg(id, ',' ORDER BY id) FROM saved_messages), (SELECT string_agg(id, ',' ORDER BY id) FROM notifications), (SELECT count(*) FROM channel_message_notification_jobs), (SELECT string_agg(channel_id, ',' ORDER BY channel_id) FROM channel_entrance_disabled)`);
  out.files = Object.fromEntries(Object.entries(files).map(([k, f]) => [k, existsSync(f)]));
  out.emptyDir = existsSync(join(uploads, "emptydir"));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
