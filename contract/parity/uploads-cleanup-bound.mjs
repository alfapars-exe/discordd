// The account asset cleanup pass that hits its 30 second bound: three URLs
// are due, and another session holds the second one's row for longer than
// the bound. The pass removes the first, waits on the second until the
// bound, and reports what it had done until then in
// checks.account_asset_cleanup of /api/health: the partial counts, one more
// failure, and no success time. The third URL is not reached.
// Takes about a minute a server.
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

// A time as "null" or its zone's kind; the zone itself is localtime.mjs's.
const cleanup = async () => {
  const r = await h.call("GET", "/api/health");
  const c = r.json?.checks?.account_asset_cleanup ?? null;
  if (c === null) return r.text.slice(0, 300);
  const time = (v) => (v === null ? null : typeof v === "string" && /^\d{4}-/.test(v) ? "time" : v);
  return { health: r.status, ...c, last_checked_at: time(c.last_checked_at), last_success_at: time(c.last_success_at) };
};
const rows = () => q(`SELECT string_agg(file_url||' attempts='||attempts||' retired='||(retired_at IS NOT NULL)||' completed='||(completed_at IS NOT NULL), E'\n' ORDER BY requested_at) FROM account_asset_cleanup`);

const out = {};
let holder = null;
try {
  await sleep(1500);
  out.start = await cleanup();
  mkdirSync(dir, { recursive: true });
  for (const n of ["first.png", "held.png", "third.png"]) writeFileSync(join(dir, n), "x");
  q(`INSERT INTO account_asset_cleanup(file_url,requested_at,attempts,next_attempt_at,completed_at) VALUES
    ('/api/uploads/first.png',1,0,0,NULL), ('/api/uploads/held.png',2,0,0,NULL), ('/api/uploads/third.png',3,0,0,NULL)`);
  // The other session: it locks held.png's row and keeps it for 50 seconds.
  const db = q("SELECT current_database()");
  holder = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "pipe", "ignore"] });
  const locked = new Promise((resolve) => holder.stdout.on("data", (d) => { if (String(d).includes("held.png")) resolve(true); }));
  const ended = new Promise((resolve) => holder.on("exit", resolve));
  holder.stdin.end("BEGIN;\nSELECT file_url FROM account_asset_cleanup WHERE file_url='/api/uploads/held.png' FOR UPDATE;\nSELECT pg_sleep(50);\nCOMMIT;\n");
  out.locked = await Promise.race([locked, sleep(15000).then(() => false)]);

  await h.restart();
  // The first pass starts with the server. A few seconds in it has removed
  // first.png and is waiting on held.png: nothing has been reported yet.
  await sleep(4000);
  out.waiting = await cleanup();
  out.waitingRows = rows();
  out.waitingFiles = Object.fromEntries(["first.png", "held.png", "third.png"].map((n) => [n, existsSync(join(dir, n))]));
  // Past the bound.
  await sleep(31000);
  out.bound = await cleanup();
  out.boundRows = rows();
  out.boundFiles = Object.fromEntries(["first.png", "held.png", "third.png"].map((n) => [n, existsSync(join(dir, n))]));
  out.warned = h.log().includes("personal asset cleanup incomplete; durable retry remains");
  await Promise.race([ended, sleep(30000)]);
} catch (e) {
  out.crash = String(e.stack);
}
if (holder && holder.exitCode === null) holder.kill();
h.done(out);
