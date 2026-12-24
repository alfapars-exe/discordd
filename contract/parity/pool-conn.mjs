// One free pooled connection: every request here must get by with a single
// connection at a time, and must not keep one while it waits for the client.
//
// The server is restarted with a small pool and one request is parked on a
// table lock, which leaves exactly one connection for everything else. A
// request that checks out a second connection while it holds one (a gate
// reading on its own connection and a permission-cache miss taking another)
// can then never finish, and a request that keeps a connection while the
// client is still sending its body starves the next one. Each step reports
// its answer and whether it came within STEP_MS.
//
// The steps: the server list, the history (three cursors), the permission
// gate on a cold cache (allowed and refused), a stranger at the membership
// gate, sends (plain, replayed, reply), the same through a bot token, a
// refused and an accepted send whose body arrives late while another request
// runs, and a burst of all of them at once. Last, with no connection free at
// all: a read and a send wait for one and are answered after 12 s; a read
// that waits past the 15 s write deadline gets no answer. (A send that waits
// that long is not here: parity-notes/w13-pg-pem.md.)
//
// Both servers keep their ownership session inside the pool (db.Conn), so
// POOL_OPEN=3 leaves two connections for requests:
//   POOL_OPEN=3 node contract/parity/pool-conn.mjs <exe> <port>
// Run once per server and diff.
//
// Then `idle`: POSTGRES_MAX_OPEN_CONNS=8, POSTGRES_MAX_IDLE_CONNS=2,
// POSTGRES_CONN_MAX_IDLE_SECONDS=3. Six requests are parked on a table lock
// (six pool connections busy), the lock goes, and the server's sessions in
// pg_stat_activity are counted every 500 ms for 7 s. Compared: every sample
// at most 1 + POSTGRES_MAX_IDLE_CONNS sessions (the owner and two idle; the
// cap closes what comes back beyond two) and the owner still held. The raw
// series depends on the pool's queue order and goes to stderr.
//
// Then `waiters`: POSTGRES_MAX_OPEN_CONNS=4 with POSTGRES_MAX_IDLE_CONNS 1 and
// 0, 300 requests from 30 clients. A returned connection goes to a waiting
// request before the idle cap is looked at (database/sql putConnDBLocked), so
// few sessions are opened (pg_stat_database.sessions). Compared: at most
// WAITERS_MAX of them; a cap applied first opens one per returned connection
// (51 and 309 measured). The counts go to stderr, with those of 60 requests
// made one after the other (not compared: a session per checkout is what
// either server opens at 0, but the workers' own checkouts are in the count).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { request } from "node:http";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const POOL_OPEN = process.env.POOL_OPEN ?? "2";
const STEP_MS = 5000;
const h = await open(exe, port);
const { q, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const base = `http://127.0.0.1:${port}`;

// A request with a deadline: a stalled one is reported, not waited for.
const timed = async (method, path, body, headers = {}) => {
  try {
    const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body, signal: AbortSignal.timeout(STEP_MS) });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json };
  } catch (e) {
    return { stalled: e.name };
  }
};
const count = (d) => (Array.isArray(d) ? d.length : Array.isArray(d?.messages) ? d.messages.length : d === null ? null : typeof d);
const sum = (r) => (r.stalled ? `stalled (${r.stalled})` : [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, count(r.json?.data ?? null)]);

// A POST whose body arrives in two halves; `between` runs while the server
// has the head and half the body.
const lateBody = (path, body, headers, between) => new Promise((resolve) => {
  const buf = Buffer.from(body);
  const req = request({ host: "127.0.0.1", port, method: "POST", path, headers: { "Content-Type": "application/json", "Content-Length": buf.length, ...headers } }, (res) => {
    let text = "";
    res.on("data", (d) => (text += d));
    res.on("end", () => { let json = null; try { json = JSON.parse(text); } catch {} resolve({ first: sum({ status: res.statusCode, json }), meanwhile }); });
  });
  let meanwhile = null;
  req.on("error", (e) => resolve({ first: `error ${e.code ?? e.message}`, meanwhile }));
  req.setTimeout(4 * STEP_MS, () => req.destroy(new Error("stalled")));
  req.write(buf.subarray(0, buf.length >> 1));
  setTimeout(async () => { meanwhile = await between(); req.end(buf.subarray(buf.length >> 1)); }, 300);
});

const out = {};
let lock = null;
try {
  await h.register(["owner", "alice", "bob", "carol", "dave", "erin"]);
  const id = (u) => users[u].id;
  const made = await h.call("POST", "/api/bots", JSON.stringify({ username: "pool_bot" }), as("owner"));
  const bot = { Authorization: `Bearer ${made.json.data.token}` };
  const botId = made.json.data.bot.id;
  const VIEW = 4096, READ = 2048, SEND = 32, ADMIN = 512, BAN = 8;
  const members = ["owner", "alice", "bob", "dave", "erin"].map(id).concat(botId);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Pool','${id("owner")}');
INSERT INTO server_members(server_id,user_id) VALUES ${members.map((u) => `('s1','${u}')`).join(",")};
INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
  ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0), ('own','s1','Owner','#FF0000',9,${ADMIN},0,1,1), ('mod','s1','Mod','#00FF00',5,${BAN},0,0,1);
INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','own','s1'), ('${id("alice")}','mod','s1'), ('${id("erin")}','mod','s1'), ${members.map((u) => `('${u}','every','s1')`).join(",")};
INSERT INTO categories(id,server_id,name,position) VALUES ('c1','s1','General',0);
INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0);
INSERT INTO messages(id,channel_id,user_id,content,created_at) SELECT 'h'||g,'t1','${id("owner")}','history '||g, now() - make_interval(secs => 100-g) FROM generate_series(1,60) g;`);
  for (let i = 0; i < 300 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(200);

  // A small pool and cold caches.
  await h.restart({ POSTGRES_MAX_OPEN_CONNS: POOL_OPEN });

  // Park one request on a table lock: it keeps one connection until the
  // lock goes.
  const url = JSON.parse(readFileSync(join(h.runDir, "hichat-e2e-postgres.json"), "utf8")).url;
  const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
  lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "ignore", "inherit"] });
  lock.stdin.write("BEGIN;\nLOCK TABLE server_stickers IN ACCESS EXCLUSIVE MODE;\n");
  const locked = "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE c.relname='server_stickers' AND l.mode='AccessExclusiveLock' AND l.granted";
  for (let i = 0; i < 100 && q(locked) !== "1"; i++) await sleep(100);
  const parked = fetch(`${base}/api/servers/s1/stickers`, { headers: as("owner") }).then(async (r) => [r.status, count((await r.json()).data)], (e) => `error ${e.cause?.code ?? e.message}`);
  const waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat' AND wait_event_type='Lock'";
  for (let i = 0; i < 100 && q(waiting) !== "1"; i++) await sleep(100);
  out.parked = q(waiting);

  const history = "/api/servers/s1/channels/t1/messages";
  const steps = {
    servers: () => timed("GET", "/api/servers", undefined, as("alice")),
    serversAgain: () => timed("GET", "/api/servers", undefined, as("alice")),
    history: () => timed("GET", `${history}?limit=50`, undefined, as("alice")),
    historyAfter: () => timed("GET", `${history}?after=h10&limit=5`, undefined, as("bob")),
    historyAround: () => timed("GET", `${history}?around=h30&limit=10`, undefined, as("bob")),
    historyNoAnchor: () => timed("GET", `${history}?around=nope`, undefined, as("bob")),
    permAllowed: () => timed("GET", "/api/servers/s1/bans", undefined, as("erin")),
    permRefused: () => timed("GET", "/api/servers/s1/bans", undefined, as("dave")),
    permAdmin: () => timed("GET", "/api/servers/s1/livekit", undefined, as("owner")),
    stranger: () => timed("GET", `${history}?limit=50`, undefined, as("carol")),
    strangerPerm: () => timed("GET", "/api/servers/s1/bans", undefined, as("carol")),
    me: () => timed("GET", "/api/users/me", undefined, as("bob")),
    channels: () => timed("GET", "/api/servers/s1/channels", undefined, as("bob")),
    send: () => timed("POST", history, JSON.stringify({ content: "one" }), as("alice")),
    sendKeyed: () => timed("POST", history, JSON.stringify({ content: "two", client_message_id: "k1" }), as("alice")),
    sendReplayed: () => timed("POST", history, JSON.stringify({ content: "two", client_message_id: "k1" }), as("alice")),
    sendReply: () => timed("POST", history, JSON.stringify({ content: "re <@" + id("bob") + ">", reply_to_id: "h60" }), as("alice")),
    sendStranger: () => timed("POST", history, JSON.stringify({ content: "no" }), as("carol")),
    botServers: () => timed("GET", "/api/servers", undefined, bot),
    botHistory: () => timed("GET", `${history}?limit=5`, undefined, bot),
    botPermRefused: () => timed("GET", "/api/servers/s1/bans", undefined, bot),
    botSend: () => timed("POST", history, JSON.stringify({ content: "from the bot" }), bot),
    badToken: () => timed("GET", "/api/servers", undefined, { Authorization: "Bearer nope" }),
  };
  for (const [name, step] of Object.entries(steps)) out[name] = sum(await step());

  // The body arrives late; the other request must not wait for it.
  const other = async () => sum(await timed("GET", "/api/servers", undefined, as("bob")));
  out.lateBodyRefused = await lateBody(history, JSON.stringify({ content: "x".repeat(600) }), as("carol"), other);
  out.lateBodySent = await lateBody(history, JSON.stringify({ content: "late" }), as("bob"), other);

  // Everything at once, on the one free connection. The sends are left out
  // of the second round: the send limiter is not what is measured here.
  const burst = Object.entries(steps).filter(([name]) => !/^send|^botSend/.test(name));
  const all = await Promise.all([...burst, ...burst].map(async ([name, step]) => [name, sum(await step())]));
  out.burst = all.map(([name, r]) => `${name}: ${JSON.stringify(r)}`);

  lock.stdin.end("ROLLBACK;\n");
  await new Promise((r) => lock.on("close", r));
  lock = null;
  out.parkedAnswer = await parked;

  // No connection left: two requests on the lock, and a third that waits.
  const wait = async (seconds, send) => {
    const holder = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "ignore", "inherit"] });
    lock = holder;
    holder.stdin.write("BEGIN;\nLOCK TABLE server_stickers IN ACCESS EXCLUSIVE MODE;\n");
    for (let i = 0; i < 100 && q(locked) !== "1"; i++) await sleep(100);
    const park = () => fetch(`${base}/api/servers/s1/stickers`, { headers: as("owner") }).then((r) => r.status, () => "no answer");
    const both = [park(), park()];
    for (let i = 0; i < 100 && q(waiting) !== "2"; i++) await sleep(100);
    const parkedNow = q(waiting);
    const start = Date.now();
    const until = (request) => request.then((r) => r.status, () => "no answer").then((status) => ({ status, waited: Date.now() - start > (seconds - 1) * 1000 }));
    const read = until(fetch(base + history, { headers: as("bob") }));
    const sent = send && until(fetch(base + history, { method: "POST", headers: { "Content-Type": "application/json", ...as("alice") }, body: JSON.stringify({ content: "waited" }) }));
    await sleep(seconds * 1000);
    holder.stdin.end("ROLLBACK;\n");
    await new Promise((r) => holder.on("close", r));
    lock = null;
    return { parkedNow, read: await read, sent: await sent, parked: await Promise.all(both) };
  };
  out.waits12 = await wait(12, true);
  out.waits18 = await wait(18, false);
  await sleep(1000);
  out.messages = anon(q("SELECT string_agg(content, '|' ORDER BY created_at, id) FROM messages WHERE id NOT LIKE 'h%'"));
  out.tables = h.tables();

  // The idle cap and idle time, over time.
  await h.restart({ POSTGRES_MAX_OPEN_CONNS: "8", POSTGRES_MAX_IDLE_CONNS: "2", POSTGRES_CONN_MAX_IDLE_SECONDS: "3" });
  const sessions = "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat' AND query NOT ILIKE 'LISTEN%'";
  const ownerPid = "SELECT l.pid FROM pg_locks l WHERE l.locktype='advisory' AND l.classid=7341982 AND l.objid=30 AND l.granted AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database())";
  await sleep(4000); // the startup connections age out first
  console.error(`idle before: ${q(sessions)}`);
  out.idle = {};
  lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "ignore", "inherit"] });
  lock.stdin.write("BEGIN;\nLOCK TABLE server_stickers IN ACCESS EXCLUSIVE MODE;\n");
  for (let i = 0; i < 100 && q(locked) !== "1"; i++) await sleep(100);
  const six = Array.from({ length: 6 }, () => fetch(`${base}/api/servers/s1/stickers`, { headers: as("owner") }).then((r) => r.status, (e) => `error ${e.cause?.code ?? e.message}`));
  for (let i = 0; i < 100 && q(waiting) !== "6"; i++) await sleep(100);
  out.idle.parked = q(waiting);
  // The six, the owner, and an idle one that has not aged out yet or has.
  const busy = Number(q(sessions));
  console.error(`idle busy: ${busy}`);
  out.idle.busy = busy >= 7 && busy <= 8 ? "7 or 8" : busy;
  lock.stdin.end("ROLLBACK;\n");
  await new Promise((r) => lock.on("close", r));
  lock = null;
  out.idle.answers = await Promise.all(six);
  const series = [];
  for (let i = 0; i <= 14; i++) { series.push(q(sessions)); await sleep(500); }
  console.error(`idle series: ${series.join(" ")}`);
  out.idle.capped = series.every((n) => Number(n) <= 3) ? "at most 3 sessions after the burst" : `over 3: ${series.join(" ")}`;
  out.idle.owner = q(ownerPid) ? "held" : "none";

  // Requests that wait for a connection.
  const WAITERS_MAX = 40;
  const opened = "SELECT sessions FROM pg_stat_database WHERE datname=current_database()";
  // Sessions opened while `work` runs; each reading is a session of its own.
  const during = async (work) => {
    await sleep(2500);
    const before = Number(q(opened));
    const r = await work();
    await sleep(2500);
    return [r, Number(q(opened)) - before - 1];
  };
  const me = () => fetch(`${base}/api/users/me`, { headers: as("bob") }).then(async (r) => { await r.arrayBuffer(); return r.status; }, (e) => `error ${e.cause?.code ?? e.message}`);
  const many = (clients, each) => async () => {
    const answers = {};
    await Promise.all(Array.from({ length: clients }, async () => {
      for (let i = 0; i < each; i++) { const s = await me(); answers[s] = (answers[s] ?? 0) + 1; }
    }));
    return answers;
  };
  out.waiters = {};
  for (const idle of ["1", "0"]) {
    await h.restart({ POSTGRES_MAX_OPEN_CONNS: "4", POSTGRES_MAX_IDLE_CONNS: idle });
    const [answers, sessionsOpened] = await during(many(30, 10));
    const [, alone] = await during(many(1, 60));
    console.error(`waiters idle=${idle}: ${sessionsOpened} sessions for 300 requests, ${alone} for 60 one by one`);
    out.waiters[`idle${idle}`] = { answers, sessions: sessionsOpened <= WAITERS_MAX ? `at most ${WAITERS_MAX}` : `${sessionsOpened}, over ${WAITERS_MAX}` };
  }
} catch (e) {
  out.error = String(e.stack || e);
}
if (lock) lock.kill();
h.done(out);
