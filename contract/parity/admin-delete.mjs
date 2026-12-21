// The platform admin's destructive endpoints on a fresh database, with a
// fake Resend API on this machine for the reason mails: hard-deleting a user
// (self, missing, admin and retained targets, the rows reassigned or removed
// around it, owned servers cascaded, their files removed from disk, the
// realtime disconnect), deleting a server (the server_delete event, files,
// the owner's mail) and the badge icon upload (sniffed type, the file on
// disk). Run once per server and diff.
// Usage: node contract/parity/admin-delete.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createServer } from "node:http";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { open } from "./harness.mjs";
import { listen, ops } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const seen = [];
const fake = createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    seen.push({ url: req.url, body });
    const fail = body.includes("fail");
    res.writeHead(fail ? 500 : 200, { "Content-Type": "application/json" });
    res.end(fail ? `{"statusCode":500,"name":"application_error","message":"boom"}` : `{"id":"re_${seen.length}"}`);
  });
});
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
const area = join(tmpdir(), `hichat-parity-admin-delete-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
for (const d of ["emojis", "soundboard", "badges"]) mkdirSync(join(uploads, d), { recursive: true });
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
Object.assign(process.env, {
  RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test",
  RESEND_BASE_URL: `http://127.0.0.1:${fake.address().port}/`, UPLOAD_DIR: uploads,
});

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? "<no data>" : JSON.parse(anon(JSON.stringify(r.json.data)))), r.text.endsWith("\n")];
const take = () => seen.splice(0).map((s) => ({ url: s.url, body: anon(s.body).replace(/re_\d+/g, "re_N") })).sort((a, b) => (a.body < b.body ? -1 : 1));
const files = () => Object.fromEntries(["emojis", "soundboard", "badges"].map((d) => [d, readdirSync(join(uploads, d)).sort()]));

const out = {};
try {
  await h.register(["root", "mod", "owner", "alice", "bob", "carol", "ghost", "phantom"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12+00'`;
  q(`UPDATE users SET is_platform_admin=1 WHERE id IN ('${id("root")}','${id("mod")}')`);
  q(`UPDATE users SET email='fail@x.io' WHERE id='${id("carol")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Owned <&>','${id("owner")}',${T}), ('s2','Alice''s','${id("alice")}',${T}), ('s3','Carol','${id("carol")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("bob")}'),('s2','${id("alice")}'),('s2','${id("bob")}'),('s2','${id("owner")}'),('s3','${id("carol")}')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s2','general','text',0,${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("owner")}','hi',${T}), ('m2','t2','${id("owner")}','x',${T})`);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url,created_by) VALUES ('e1','s1','one','one',0,'/api/uploads/emojis/e1.png','${id("owner")}'), ('e2','s2','two','two',0,'/api/uploads/emojis/e2.png','${id("owner")}')`);
  q(`INSERT INTO soundboard_sounds(id,server_id,name,file_url,file_size,duration_ms,uploaded_by) VALUES ('sb1','s2','s','/api/uploads/soundboard/sb1.wav',3,100,'${id("alice")}')`);
  q(`INSERT INTO user_entrance_sounds(id,user_id,name,file_url,duration_ms,size,created_at) VALUES ('en1','${id("owner")}','mine','/api/uploads/soundboard/en1.wav',100,3,${T})`);
  for (const f of ["emojis/e1.png", "emojis/e2.png", "emojis/keep.png", "soundboard/sb1.wav", "soundboard/en1.wav"]) writeFileSync(join(uploads, f), "x");
  q(`INSERT INTO reports(id,reporter_id,reported_user_id,reason,description) VALUES ('rp1','${id("bob")}','${id("owner")}','spam','d'), ('rp2','${id("bob")}','${id("alice")}','spam','d')`);
  q(`UPDATE reports SET resolved_by='${id("owner")}' WHERE id='rp2'`);
  q(`INSERT INTO feedback_tickets(id,user_id,type,subject,content) VALUES ('ft1','${id("owner")}','bug','s','c')`);
  q(`INSERT INTO badges(id,name,created_by) VALUES ('b1','Made by owner','${id("owner")}')`);
  q(`INSERT INTO user_badges(id,user_id,badge_id,assigned_by) VALUES ('ub1','${id("bob")}','b1','${id("owner")}')`);
  q(`INSERT INTO notifications(id,user_id,kind,actor_id,payload) VALUES ('n1','${id("bob")}','mention','${id("owner")}','{}')`);
  q(`INSERT INTO spam_inbox(user_id,source_kind,channel_id,message_id,revision,reasons) VALUES ('${id("owner")}','channel','t2','m9','original','[]')`);

  const ticket = async (u) => (await call("POST", "/api/auth/ws-ticket", "", as(u))).json?.data?.ticket;
  const wsOwner = await listen(port, await ticket("owner"));
  const wsBob = await listen(port, await ticket("bob"));
  await sleep(300);

  // ---------------------------------------------------------------- hard delete
  const del = async (target, body, u = "root") => sum(await call("DELETE", `/api/admin/users/${target}`, body, as(u)));
  out.notAdmin = await del(id("bob"), undefined, "alice");
  out.self = await del(id("root"));
  out.missing = await del("nobody");
  out.admin = await del(id("mod"), JSON.stringify({ reason: "x" }));
  q(`UPDATE users SET deleted_at=1700000000 WHERE id='${id("ghost")}'`);
  out.retained = await del(id("ghost"), "{bad");
  out.typeReason = await del(id("phantom"), JSON.stringify({ reason: 5 }));
  out.phantomGone = q(`SELECT count(*) FROM users WHERE id='${id("phantom")}'`);
  await sleep(300);
  out.mailsNone = take();
  wsOwner.take();
  out.owner = await del(id("owner"), JSON.stringify({ reason: "Broke <rules> & more" }));
  await sleep(1500);
  out.mailsOwner = take();
  out.afterOwner = {
    users: q(`SELECT count(*) FROM users WHERE id='${id("owner")}'`),
    servers: q(`SELECT string_agg(id, ',' ORDER BY id) FROM servers`),
    reports: anon(q(`SELECT string_agg(id || ':' || COALESCE(resolved_by,'-'), ',' ORDER BY id) FROM reports`)),
    feedback: q(`SELECT count(*) FROM feedback_tickets`),
    badges: anon(q(`SELECT created_by FROM badges`)), userBadges: anon(q(`SELECT assigned_by FROM user_badges`)),
    notifications: q(`SELECT count(*) FROM notifications`), spam: q(`SELECT count(*) FROM spam_inbox`),
    emojis: anon(q(`SELECT string_agg(id || ':' || COALESCE(created_by,'-'), ',' ORDER BY id) FROM server_emojis`)),
    messages: anon(q(`SELECT string_agg(id || ':' || COALESCE(user_id,'-'), ',' ORDER BY id) FROM messages`)),
    files: files(),
  };
  out.ownerSocket = await call("GET", "/api/users/me", undefined, as("owner")).then((r) => r.status);
  out.carolMailFails = await del(id("carol"), JSON.stringify({ reason: "fail" }));
  await sleep(1500);
  out.mailsCarol = take().length;

  // ---------------------------------------------------------------- server delete
  const sdel = async (sid, body, u = "root") => sum(await call("DELETE", `/api/admin/servers/${sid}`, body, as(u)));
  wsBob.take();
  out.serverNotAdmin = await sdel("s2", undefined, "bob");
  out.serverMissing = await sdel("nope", JSON.stringify({ reason: "x" }));
  out.serverDelete = await sdel("s2", JSON.stringify({ reason: "Server <reason>" }));
  await sleep(1500);
  out.serverEvents = ops(wsBob.take(), ["server_delete"]).map((f) => JSON.parse(anon(JSON.stringify(f))));
  out.mailsServer = take();
  out.afterServer = { servers: q(`SELECT string_agg(id, ',' ORDER BY id) FROM servers`), files: files(), messages: q(`SELECT count(*) FROM messages`) };
  out.serverAgain = await sdel("s2");

  // ---------------------------------------------------------------- badge icon
  const PNG = Buffer.from("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d4944415478da6300010000050001" + "0d0a2db40000000049454e44ae426082", "hex");
  const GIF = Buffer.from("GIF89a\x01\x00\x01\x00\x00\x00\x00;", "latin1");
  const WEBP = Buffer.concat([Buffer.from("RIFF\x10\x00\x00\x00WEBPVP8 ", "latin1"), Buffer.alloc(8)]);
  const JPEG = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0, 0x10, 0x4a, 0x46, 0x49, 0x46, 0]);
  const upload = async (parts, u = "root") => {
    const fd = new FormData();
    for (const [name, data, filename] of parts) {
      if (filename === undefined) fd.append(name, data);
      else fd.append(name, new Blob([data]), filename);
    }
    const r = await fetch(`http://127.0.0.1:${port}/api/badges/icon`, { method: "POST", headers: as(u), body: fd });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    const url = json?.data?.url;
    const onDisk = url ? (existsSync(join(uploads, url.replace("/api/uploads/", ""))) && Buffer.compare(readFileSync(join(uploads, url.replace("/api/uploads/", ""))), data0(parts)) === 0) : null;
    return [r.status, json?.error ?? null, json?.code ?? null, url ? url.replace(/badge_[0-9a-f]{16}/, "badge_HEX16") : null, onDisk];
  };
  const data0 = (parts) => Buffer.from(parts.find((p) => p[0] === "icon")?.[1] ?? "");
  out.badgeNotAdmin = await upload([["icon", PNG, "a.png"]], "bob");
  out.badgeNotMultipart = sum(await call("POST", "/api/badges/icon", "{}", as("root")));
  out.badgeNoIcon = await upload([["file", PNG, "a.png"]]);
  out.badgeIconAsValue = await upload([["icon", "plain"]]);
  out.badgeText = await upload([["icon", Buffer.from("hello world"), "a.png"]]);
  out.badgeEmpty = await upload([["icon", Buffer.alloc(0), "a.png"]]);
  out.badgeSvg = await upload([["icon", Buffer.from("<svg xmlns='http://www.w3.org/2000/svg'/>"), "a.svg"]]);
  out.badgePng = await upload([["icon", PNG, "x.gif"]]);
  out.badgeGif = await upload([["icon", GIF, "x.png"]]);
  out.badgeWebp = await upload([["icon", WEBP, "x"]]);
  out.badgeJpeg = await upload([["icon", JPEG, "../../x.jpg"]]);
  out.badgeTwo = await upload([["icon", GIF, "1.gif"], ["icon", PNG, "2.png"]]);
  out.badgeBig = await upload([["icon", Buffer.concat([PNG, Buffer.alloc(3 << 20)]), "big.png"]]);
  out.badgeFiles = readdirSync(join(uploads, "badges")).map((f) => f.replace(/badge_[0-9a-f]{16}/, "badge_HEX16")).sort();
  wsOwner.end(); wsBob.end();
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
