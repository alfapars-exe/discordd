// Friend requests, mutual accept, decline and cancel, removal, blocks, the
// friend-request privacy rules, pending-DM acceptance, the friendship e-mail
// queue and the shared social limiter, on a fresh database. Run once per
// server and diff the output.
// Usage: node contract/parity/friends.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN (contract/README.md) and
// HICHAT_E2E_PG_CONTAINER, the fixture container's name, for psql.
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [exe, PORT] = process.argv.slice(2);
const root = fileURLToPath(new URL("../..", import.meta.url));
const container = process.env.HICHAT_E2E_PG_CONTAINER;
if (!container) throw new Error("set HICHAT_E2E_PG_CONTAINER");
const runId = `run-${Math.floor(Date.now() / 1000)}-${process.pid}-${randomBytes(8).toString("hex")}`;
const runDir = join(root, "e2e", ".tmp", runId);
mkdirSync(join(runDir, "bin"), { recursive: true });
writeFileSync(join(runDir, "owner.json"), JSON.stringify({ pid: process.pid }));
const fixture = join(runDir, "bin", "fx.exe");
const fxEnv = { ...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
let server = null;
let created = false;
const stop = () => { if (server) spawnSync("taskkill", ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" }); server = null; };
const cleanup = () => { stop(); if (created) spawnSync(fixture, ["drop", runDir, runId], { env: fxEnv, stdio: "ignore" }); rmSync(runDir, { recursive: true, force: true }); };
process.on("exit", cleanup);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function start(bin) {
  server = spawn(resolve(bin), [], { cwd: runDir, env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: PORT, DATABASE_URL: url,
    JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
    LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development" }, stdio: "ignore" });
  server.on("error", (e) => { console.error(e); process.exit(2); });
  for (let i = 0; ; i++) {
    try { if ((await fetch(`http://127.0.0.1:${PORT}/api/health`)).ok) return; } catch {}
    if (i > 400) throw new Error("not healthy");
    await sleep(500);
  }
}

if (spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
if (c.status !== 0) throw new Error(c.stderr);
created = true;
const url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
const q = (sql) => {
  // A failed statement throws: a scenario must not run on a setup that did not happen.
  const r = spawnSync("docker", ["exec", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1", "-c", sql], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
  return r.stdout.trim();
};
const base = `http://127.0.0.1:${PORT}`;
const ids = new Map();
const label = (v) => { if (!ids.has(v)) ids.set(v, `id${ids.size}`); return ids.get(v); };
const anon = (s) => typeof s === "string" ? s.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b[0-9a-f]{16}\b/g, label) : s;
function shape(d) {
  if (d === null || typeof d !== "object") return d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) {
    if (k === "id" || k === "user_id") o[k] = label(v);
    else if (k === "created_at") o[k] = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$/.test(v);
    else if (k === "access_token" || k === "refresh_token" || k === "user") o[k] = typeof v;
    else o[k] = shape(v);
  }
  return o;
}
const call = async (method, path, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, text, retry: r.headers.get("retry-after"), type: r.headers.get("content-type") };
};
// Go on Windows reads a coarse clock, so a cooldown checked in the same tick
// it started reports 31 s instead of 30 s.
const wait = (s) => typeof s === "string" ? s.replace(/please wait 3[01] second/, "please wait 30 second") : s;
const sum = (r) => [r.status, wait(anon(r.json?.error ?? null)), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry === null ? null : "set", r.type, r.json === null ? r.text : (r.json?.data === undefined ? null : shape(r.json.data))];

try {
  await start(exe);
  const out = {};
  const users = {};
  let n = 0;
  for (const u of ["alice", "bob", "carol", "dave", "erin", "frank", "gina", "hank", "ivan", "judy", "limit"]) {
    const r = await call("POST", "/api/auth/register", JSON.stringify({ username: u, password: "password123", email: `${u}@x.io` }), { "X-Forwarded-For": `203.0.113.${++n}` });
    users[u] = { id: r.json.data.user.id, token: r.json.data.access_token };
    label(users[u].id);
  }
  const A = (u) => ({ Authorization: `Bearer ${users[u].token}` });
  const send = (u, body) => call("POST", "/api/friends/requests", typeof body === "string" ? body : JSON.stringify(body), A(u));
  const get = (u, path) => call("GET", path, undefined, A(u));
  const del = (u, path) => call("DELETE", path, undefined, A(u));
  const post = (u, path) => call("POST", path, undefined, A(u));
  const reqId = (from, to) => q(`SELECT id FROM friendships WHERE user_id='${users[from].id}' AND friend_id='${users[to].id}'`);
  const rows = () => anon(q(`SELECT u1.username, u2.username, f.status, f.accepted_at IS NOT NULL, f.anniversary_day IS NOT NULL, f.anniversary_day = to_char(f.accepted_at AT TIME ZONE 'UTC', 'MM-DD'), f.updated_at >= f.created_at FROM friendships f JOIN users u1 ON u1.id=f.user_id JOIN users u2 ON u2.id=f.friend_id ORDER BY 1,2`));
  const notes = () => anon(q(`SELECT u.username, n.kind, a.username, n.read_at IS NOT NULL, n.payload LIKE '{"friendship_id":"%"}' FROM notifications n JOIN users u ON u.id=n.user_id LEFT JOIN users a ON a.id=n.actor_id ORDER BY n.created_at, 1, 3`));

  out.emptyFriends = sum(await get("alice", "/api/friends"));
  out.emptyRequests = sum(await get("alice", "/api/friends/requests"));
  out.emptyBlocked = sum(await get("alice", "/api/users/blocked"));
  out.mismatch = sum(await get("alice", "/api/friends?expected_user_id=x"));
  out.matchOk = sum(await get("alice", `/api/friends?expected_user_id=${users.alice.id}`));
  out.blockMismatch = sum(await get("alice", "/api/users/blocked?expected_user_id=x"));
  out.sendEmpty = sum(await send("alice", ""));
  out.sendBad = sum(await send("alice", "{"));
  out.sendArray = sum(await send("alice", "[]"));
  out.sendNoName = sum(await send("alice", {}));
  out.sendBlank = sum(await send("alice", { username: "  \t" }));
  out.sendGhost = sum(await send("alice", { username: " ghost\"<x>\n\u00a0é " }));
  out.sendSelf = sum(await send("alice", { USERNAME: "ALICE" }));
  out.sendTrailing = sum(await send("alice", JSON.stringify({ username: "bob" }) + " junk"));
  out.sendDup = sum(await send("alice", { username: "Bob" }));
  out.bobRequests = sum(await get("bob", "/api/friends/requests"));
  out.aliceRequests = sum(await get("alice", "/api/friends/requests"));
  out.notes1 = notes();
  out.mutual = sum(await send("bob", { username: "alice" }));
  out.notes2 = notes();
  out.alreadyFriends = sum(await send("alice", { username: "BOB" }));
  out.friendsAlice = sum(await get("alice", "/api/friends"));
  out.acceptNotPending = sum(await post("bob", `/api/friends/requests/${reqId("alice", "bob")}/accept`));
  out.acceptMissing = sum(await post("bob", "/api/friends/requests/nope/accept"));
  out.declineMissing = sum(await del("bob", "/api/friends/requests/nope"));

  out.toCarol = sum(await send("alice", { username: "carol" }));
  out.daveAccept = sum(await post("dave", `/api/friends/requests/${reqId("alice", "carol")}/accept`));
  out.daveDecline = sum(await del("dave", `/api/friends/requests/${reqId("alice", "carol")}`));
  out.senderAccept = sum(await post("alice", `/api/friends/requests/${reqId("alice", "carol")}/accept`));
  out.acceptMismatch = sum(await post("carol", `/api/friends/requests/${reqId("alice", "carol")}/accept?expected_user_id=x`));
  out.carolDeclines = sum(await del("carol", `/api/friends/requests/${reqId("alice", "carol")}`));
  out.toCarol2 = sum(await send("alice", { username: "carol" }));
  out.aliceCancels = sum(await del("alice", `/api/friends/requests/${reqId("alice", "carol")}`));
  out.declineAccepted = sum(await del("bob", `/api/friends/requests/${reqId("alice", "bob")}`));
  out.toCarol3 = sum(await send("alice", { username: "carol" }));
  out.carolAccepts = sum(await post("carol", `/api/friends/requests/${reqId("alice", "carol")}/accept`));
  out.notes3 = notes();
  out.rows1 = rows();

  out.removeBob = sum(await del("alice", `/api/friends/${users.bob.id}`));
  out.removeBobAgain = sum(await del("alice", `/api/friends/${users.bob.id}`));
  out.removeMismatch = sum(await del("alice", `/api/friends/${users.carol.id}?expected_user_id=x`));
  out.toDave = sum(await send("alice", { username: "dave" }));
  out.removePending = sum(await del("alice", `/api/friends/${users.dave.id}`));

  out.blockSelf = sum(await post("alice", `/api/users/${users.alice.id}/block`));
  out.blockGhost = sum(await post("alice", "/api/users/ghost/block"));
  out.blockCarol = sum(await post("alice", `/api/users/${users.carol.id}/block`));
  out.blockCarolAgain = sum(await post("alice", `/api/users/${users.carol.id}/block`));
  out.carolToAlice = sum(await send("carol", { username: "alice" }));
  out.aliceToCarol = sum(await send("alice", { username: "carol" }));
  out.carolBlocksAlice = sum(await post("carol", `/api/users/${users.alice.id}/block`));
  out.blockedAlice = sum(await get("alice", "/api/users/blocked"));
  out.blockedCarol = sum(await get("carol", "/api/users/blocked"));
  out.removeBlocked = sum(await del("alice", `/api/friends/${users.carol.id}`));
  out.unblockOwn = sum(await del("alice", `/api/users/${users.carol.id}/block`));
  out.unblockTheirs = sum(await del("alice", `/api/users/${users.carol.id}/block`));
  out.unblockNone = sum(await del("dave", `/api/users/${users.erin.id}/block`));
  out.unblockFriend = sum(await del("alice", `/api/users/${users.dave.id}/block`));
  out.blockDave = sum(await post("alice", `/api/users/${users.dave.id}/block`));
  out.rows2 = rows();

  // privacy rules: erin is the target
  const prefs = (u, data) => q(`INSERT INTO user_preferences(user_id,data) VALUES ('${users[u].id}', '${data}') ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
  prefs("erin", '{"privacy":{"friendRequests":{"everyone":false}}}');
  out.polNone = sum(await send("frank", { username: "erin" }));
  prefs("erin", '{"privacy":{"friendRequests":{"everyone":"no"}}}');
  out.polBadType = sum(await send("frank", { username: "erin" }));
  prefs("erin", 'not json');
  out.polBadJson = sum(await send("frank", { username: "erin" }));
  prefs("erin", '{"Privacy":{"FriendRequests":{"Everyone":false,"MUTUAL":true}}}');
  out.polMutualNo = sum(await send("frank", { username: "erin" }));
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('m1','${users.erin.id}','${users.gina.id}','accepted',now()-interval '1 hour',now()), ('m2','${users.frank.id}','${users.gina.id}','accepted',now()-interval '2 hour',now())`);
  out.polMutualYes = sum(await send("frank", { username: "erin" }));
  prefs("hank", '{"privacy":{"friendRequests":{"everyone":false,"server":true},"serverDMOverrides":{"s1":false}}}');
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S1','${users.judy.id}'), ('s2','S2','${users.judy.id}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${users.ivan.id}'), ('s1','${users.hank.id}')`);
  out.polServerOverride = sum(await send("ivan", { username: "hank" }));
  prefs("hank", '{"privacy":{"friendRequests":{"everyone":false,"server":true},"serverDMDefault":false,"serverDMOverrides":{"s2":true}}}');
  out.polServerDefaultOff = sum(await send("ivan", { username: "hank" }));
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s2','${users.ivan.id}'), ('s2','${users.hank.id}')`);
  out.polServerYes = sum(await send("ivan", { username: "hank" }));
  // a stored null override is no choice: the default decides, both ways
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${users.erin.id}')`);
  prefs("hank", '{"privacy":{"friendRequests":{"everyone":false,"server":true},"serverDMDefault":false,"serverDMOverrides":{"s1":null}}}');
  out.polServerNullDefaultOff = sum(await send("erin", { username: "hank" }));
  prefs("hank", '{"privacy":{"friendRequests":{"everyone":false,"server":true},"serverDMOverrides":{"s1":null}}}');
  out.polServerNullDefaultOn = sum(await send("erin", { username: "hank" }));
  q(`DELETE FROM friendships WHERE user_id='${users.erin.id}' AND friend_id='${users.hank.id}'`);
  q(`DELETE FROM server_members WHERE user_id='${users.erin.id}'`);
  prefs("judy", 'null');
  out.polNullDoc = sum(await send("ivan", { username: "judy" }));

  // pending DM accepted by the friendship, and the e-mail queue
  const [u1, u2] = [users.gina.id, users.judy.id].sort();
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,status,initiated_by) VALUES ('dm1','${u1}','${u2}','pending','${users.gina.id}')`);
  q(`INSERT INTO notifications(id,user_id,kind,actor_id,dm_channel_id,payload) VALUES ('n1','${users.judy.id}','dm_request','${users.gina.id}','dm1','{}')`);
  q(`UPDATE users SET email_verified_at=1 WHERE username IN ('gina','judy','hank')`);
  prefs("judy", '{"email_preferences":{"social":true}}');
  prefs("gina", '{"email_preferences":{"social":false}}');
  out.ginaToJudy = sum(await send("gina", { username: "judy" }));
  out.judyAccepts = sum(await post("judy", `/api/friends/requests/${reqId("gina", "judy")}/accept`));
  q(`UPDATE users SET email_verified_at=1 WHERE username='ivan'`);
  out.hankAccepts = sum(await post("hank", `/api/friends/requests/${reqId("ivan", "hank")}/accept`));
  out.dm = q("SELECT status FROM dm_channels WHERE id='dm1'") + " " + q("SELECT read_at IS NOT NULL FROM notifications WHERE id='n1'");
  out.emails = anon(q("SELECT u.username, j.category, j.dedupe_key LIKE 'friend-' || j.friendship_event || ':' || j.friendship_id, j.friendship_event, j.subject, j.body_html, j.next_attempt_at IS NOT NULL, j.expires_at IS NULL, j.status FROM email_delivery_jobs j JOIN users u ON u.id=j.user_id ORDER BY 1, 4"));

  // the shared SocialAction limiter: 20 a minute, then 30 s of cooldown
  const limited = [];
  for (let i = 0; i < 20; i++) limited.push((await post("limit", `/api/users/nobody${i}/block`)).status);
  out.limitStatuses = limited.join(",");
  out.limitBlock = sum(await post("limit", `/api/users/${users.alice.id}/block`));
  out.limitSend = sum(await send("limit", { username: "alice" }));
  out.limitBadBody = sum(await send("limit", "{"));
  out.rows3 = rows();
  out.notes4 = notes();
  // Every table's row count, so a write to a table the checks above do not
  // look at still shows up. app_logs is left out: Go also stores each 5xx
  // "server error" log line there, which Rust does not yet (PARITY.md).
  out.tables = q(`SELECT string_agg(t.tablename || '=' || (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', t.schemaname, t.tablename), false, true, '')))[1]::text, ',' ORDER BY t.tablename) FROM pg_tables t WHERE t.schemaname='public' AND t.tablename <> 'app_logs'`);
  console.log(JSON.stringify(out, null, 1));
} finally { cleanup(); }
