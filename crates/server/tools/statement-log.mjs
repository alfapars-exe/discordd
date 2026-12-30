// What one request sends to PostgreSQL: its statements in order, and how many
// backends they ran on. The run's own database gets log_statement=all, each
// request is bracketed by marker statements, and the container's log between
// the markers is filtered to this server's sessions. Statements the server
// also sends when idle (workers polling) are left out, and every request is
// sampled three times, the sample with the fewest statements kept: a worker
// that wakes inside the window only adds lines.
//
// - `shape` (verb and first table of each statement) must be the same for Go
//   and Rust. The texts differ where the port selects a timestamp as
//   microseconds or binds a list as an array, so `statements` is for
//   comparing two builds of one server.
// - `backends` is the pool's business and differs. Go checks out per
//   statement and reuses its most recently returned connection, so a lone
//   request stays on one backend. sqlx hands out the longest-idle
//   connection, so in Rust the number of backends is the number of
//   checkouts the request made.
// - The session's last_active_at write is left out: Go queues it for a
//   writer and Rust sends it from the gate (see `touch` below).
// - cold: a user's first request after the restart, when the identity and
//   permission caches do not have them yet. warm: the same request again.
//
// A check, not a parity script: a send's statements race the delivery
// worker's, so the two sends are compared as sorted lists.
// Usage: node crates/server/tools/statement-log.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (contract/parity/harness.mjs).
import { spawnSync } from "node:child_process";
import { open } from "../../../contract/parity/harness.mjs";

const [exe, port] = process.argv.slice(2);
const container = process.env.HICHAT_E2E_PG_CONTAINER;
const h = await open(exe, port);
const { q, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const started = new Date(Date.now() - 2000).toISOString();
const entries = () => {
  const r = spawnSync("docker", ["logs", "--since", started, container], { encoding: "utf8", maxBuffer: 1 << 30 });
  const out = [];
  for (const line of (r.stdout + r.stderr).split(/\r?\n/)) {
    const m = /^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d+) UTC \[(\d+)\] (\w+):  (.*)$/.exec(line);
    if (m) out.push({ at: m[1], pid: m[2], level: m[3], text: m[4] });
    else if (out.length) out.at(-1).text += " " + line;
  }
  return out.sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
};
const sql = (text) => {
  const m = /^(?:statement|execute [^:]*): (.*)$/s.exec(text);
  if (!m) return null;
  const s = m[1].replace(/\s+/g, " ").trim().replace(/;$/, "");
  return /^(begin|commit|rollback)\b/i.test(s) ? s.toUpperCase() : s;
};
const shape = (s) => {
  // Not the FROM of EXTRACT(EPOCH FROM column).
  const table = /\b(?:FROM|INTO|UPDATE)\s+([a-z_]+)/i.exec(s.replace(/EXTRACT\s*\([^()]*\)/gi, "x"));
  return table ? `${s.split(" ")[0].toUpperCase()} ${table[1]}` : s.split(" ")[0].toUpperCase();
};
const control = (s) => /^(BEGIN|COMMIT|ROLLBACK)\b/.test(s);
// ValidateSession's last_active_at write, at most once a minute per session.
// Go queues it for a writer (auth_session_touch_writer.go) and Rust sends it
// from the gate, so its place in the order differs; it is left out.
const touch = (s) => s.startsWith("UPDATE auth_sessions SET last_active_at=");
// Without a worker's transaction that the idle filter emptied: a BEGIN whose
// next statement on the same backend ends it.
const emptied = (list) => {
  const drop = new Set();
  const open = new Map();
  list.forEach((e, i) => {
    if (e.sql === "BEGIN") open.set(e.pid, i);
    else {
      if (control(e.sql) && open.has(e.pid)) { drop.add(open.get(e.pid)); drop.add(i); }
      open.delete(e.pid);
    }
  });
  return list.filter((_, i) => !drop.has(i));
};
const mine = new Set();
const sessions = () => { for (const pid of q("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat'").split(/\s+/)) if (pid) mine.add(pid); };
// The log is the whole container's: the markers carry this run's database.
let marks = 0;
const run = q("SELECT current_database()");
const mark = () => { const m = `stmtlog-${run}-${++marks}`; q(`SELECT '${m}'`); return m; };
// The statements between two markers, on this server's sessions.
const between = (a, b) => {
  const all = entries();
  const from = all.findIndex((e) => e.text.includes(`'${a}'`));
  const to = all.findIndex((e) => e.text.includes(`'${b}'`));
  if (from < 0 || to < 0) throw new Error(`markers ${a}..${b} not in the log`);
  return all.slice(from + 1, to).filter((e) => e.level === "LOG" && mine.has(e.pid)).map((e) => ({ pid: e.pid, sql: sql(e.text) })).filter((e) => e.sql);
};

const requests = {
  servers: ["GET", "/api/servers"],
  history: ["GET", "/api/servers/s1/channels/t1/messages?limit=50"],
  historyAround: ["GET", "/api/servers/s1/channels/t1/messages?around=h30&limit=10"],
  channels: ["GET", "/api/servers/s1/channels"],
  me: ["GET", "/api/users/me"],
  bans: ["GET", "/api/servers/s1/bans"],
  send: ["POST", "/api/servers/s1/channels/t1/messages", () => JSON.stringify({ content: "hello" })],
  sendKeyed: ["POST", "/api/servers/s1/channels/t1/messages", (user) => JSON.stringify({ content: "again", client_message_id: `k-${user}` })],
};
const SAMPLES = 3;

const out = {};
try {
  // Three users per request, so each request has three cold samples.
  const names = Object.keys(requests).flatMap((r) => Array.from({ length: SAMPLES }, (_, i) => `${r.toLowerCase()}${i}`));
  await h.register(["owner", ...names]);
  const id = (u) => users[u].id;
  const VIEW = 4096, READ = 2048, SEND = 32, ADMIN = 512, BAN = 8;
  const members = ["owner", ...names].map(id);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Log','${id("owner")}');
INSERT INTO server_members(server_id,user_id) VALUES ${members.map((u) => `('s1','${u}')`).join(",")};
INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
  ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0), ('own','s1','Owner','#FF0000',9,${ADMIN},0,1,1), ('mod','s1','Mod','#00FF00',5,${BAN},0,0,1);
INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','own','s1'), ${members.map((u) => `('${u}','every','s1'), ('${u}','mod','s1')`).join(",")};
INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0);
INSERT INTO messages(id,channel_id,user_id,content,created_at) SELECT 'h'||g,'t1','${id("owner")}','history '||g, now() - make_interval(secs => 100-g) FROM generate_series(1,60) g;`);
  for (let i = 0; i < 300 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(200);
  q(`ALTER DATABASE "${run}" SET log_statement='all'`);
  await h.restart({});
  await sleep(3000);

  // What the idle server sends. Transaction control is kept: a request's
  // own COMMIT reads the same as a worker's.
  sessions();
  const i0 = mark();
  await sleep(12000);
  sessions();
  const idle = new Set(between(i0, mark()).map((e) => e.sql).filter((s) => !control(s)));

  const sample = async (name, user) => {
    const [method, path, body] = requests[name];
    sessions();
    const a = mark();
    const r = await h.call(method, path, body?.(user), as(user));
    // A send's delivery follows it; wait for the outbox so the window is whole.
    if (body) for (let i = 0; i < 100 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(100);
    await sleep(body ? 400 : 100);
    sessions();
    const got = emptied(between(a, mark()).filter((e) => !idle.has(e.sql) && !touch(e.sql)));
    const statements = got.map((e) => e.sql);
    if (body) statements.sort();
    return { status: r.status, backends: new Set(got.map((e) => e.pid)).size, count: statements.length, shape: statements.map(shape), statements };
  };
  const fewest = (samples) => samples.reduce((a, b) => (b.count < a.count ? b : a));
  for (const name of Object.keys(requests)) {
    const askers = Array.from({ length: SAMPLES }, (_, i) => `${name.toLowerCase()}${i}`);
    const cold = [];
    for (const user of askers) cold.push(await sample(name, user));
    out[`${name} (cold)`] = fewest(cold);
    const warm = [];
    for (let i = 0; i < SAMPLES; i++) warm.push(await sample(name, askers[0]));
    out[`${name} (warm)`] = fewest(warm);
  }
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
