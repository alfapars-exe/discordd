// The account asset cleanup pass that hits its 30 second bound, and the
// passes after it. Four URLs are due: one that a user row still references,
// one that is free, one whose row another session keeps locked, and one
// behind it. That session holds its lock across two passes.
//
// Pass 1 keeps the referenced URL, removes the free one, waits on the held
// row until the bound, and reports what it had done until then in
// checks.account_asset_cleanup of /api/health: the partial counts, one more
// failure, no success time. The statement it was waiting on is cancelled on
// the server when the bound ends (Go's driver sends a cancel request and
// closes the connection), so nothing of that pass stays in the lock tables.
// Pass 2, a minute after the first, therefore gets the advisory lock, finds
// the referenced URL due again and counts it, and waits on the held row in
// its turn. A server that leaves the first statement running stops pass 2
// at the advisory lock with every count at zero.
// Pass 3 runs after the other session has let go: everything is done.
//
// Takes a little over two minutes a server.
// Usage: node contract/parity/uploads-cleanup-bound.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q } = h;
const dir = join(h.runDir, "data", "uploads");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const NAMES = ["kept.png", "first.png", "held.png", "third.png"];
const WARNING = "personal asset cleanup incomplete; durable retry remains";

// A time as "null" or its zone's kind; the zone itself is localtime.mjs's.
const cleanup = async () => {
  const r = await h.call("GET", "/api/health");
  const c = r.json?.checks?.account_asset_cleanup ?? null;
  if (c === null) return r.text.slice(0, 300);
  const time = (v) => (v === null ? null : typeof v === "string" && /^\d{4}-/.test(v) ? "time" : v);
  return { health: r.status, ...c, last_checked_at: time(c.last_checked_at), last_success_at: time(c.last_success_at) };
};
const rows = () => q(`SELECT string_agg(file_url||' attempts='||attempts||' retired='||(retired_at IS NOT NULL)||' completed='||(completed_at IS NOT NULL), E'\n' ORDER BY requested_at) FROM account_asset_cleanup`);
const files = () => Object.fromEntries(NAMES.map((n) => [n, existsSync(join(dir, n))]));
// What the server's sessions hold or wait for in this database: sessions
// waiting for a lock, and advisory locks held. One is always held, the
// server's ownership lock; a pass in progress holds a second.
const locks = () => {
  const [waiting, advisory] = q(`SELECT
      (SELECT count(DISTINCT l.pid) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted),
      (SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.oid=l.database WHERE d.datname=current_database() AND l.locktype='advisory' AND l.granted)`).split("|");
  return { waiting: Number(waiting), advisoryHeld: Number(advisory) };
};
const warnings = () => h.log().split(WARNING).length - 1;
const look = async () => ({ status: await cleanup(), rows: rows(), files: files(), locks: locks(), warnings: warnings() });

const out = {};
let holder = null;
try {
  await h.register(["alice"]);
  await sleep(1500);
  out.start = await cleanup();
  mkdirSync(dir, { recursive: true });
  for (const n of NAMES) writeFileSync(join(dir, n), "x");
  q(`UPDATE users SET avatar_url='/api/uploads/kept.png' WHERE id='${h.users.alice.id}'`);
  q(`INSERT INTO account_asset_cleanup(file_url,requested_at,attempts,next_attempt_at,completed_at) VALUES
    ('/api/uploads/kept.png',1,0,0,NULL), ('/api/uploads/first.png',2,0,0,NULL), ('/api/uploads/held.png',3,0,0,NULL), ('/api/uploads/third.png',4,0,0,NULL)`);
  // The other session: it locks held.png's row and keeps it until told.
  const db = q("SELECT current_database()");
  holder = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "pipe", "ignore"] });
  const locked = new Promise((resolve) => holder.stdout.on("data", (d) => { if (String(d).includes("held.png")) resolve(true); }));
  const ended = new Promise((resolve) => holder.on("exit", resolve));
  holder.stdin.write("BEGIN;\nSELECT file_url FROM account_asset_cleanup WHERE file_url='/api/uploads/held.png' FOR UPDATE;\n");
  out.locked = await Promise.race([locked, sleep(15000).then(() => false)]);

  await h.restart();
  // The first pass starts with the server. The moment it is seen waiting
  // on held.png is taken as its start; it began a little earlier.
  let t0 = 0;
  for (let i = 0; i < 100 && t0 === 0; i++) {
    if (locks().waiting > 0) t0 = Date.now();
    else await sleep(200);
  }
  out.reachedTheLock = t0 !== 0;
  const at = (seconds) => sleep(Math.max(0, t0 + seconds * 1000 - Date.now()));

  // Pass 1, waiting: kept.png and first.png are done, nothing is reported.
  out.pass1Waiting = await look();
  // Pass 1, past its bound.
  await at(34);
  out.pass1Bound = await look();
  // Pass 2 began at 60 s and is waiting on held.png in its turn.
  await at(66);
  out.pass2Waiting = await look();
  // Pass 2, past its bound at 90 s.
  await at(96);
  out.pass2Bound = await look();
  // The other session lets go; pass 3 begins at 120 s.
  holder.stdin.end("COMMIT;\n\\q\n");
  out.holderEnded = (await Promise.race([ended, sleep(15000).then(() => "still running")])) === 0;
  await at(126);
  out.pass3 = await look();
} catch (e) {
  out.crash = String(e.stack);
}
if (holder && holder.exitCode === null) holder.kill();
h.done(out);
