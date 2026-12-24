// The account asset cleanup job and checks.account_asset_cleanup in
// /api/health: queued URLs are claimed, kept while referenced, retired and
// removed otherwise, retried when the URL is not a canonical local upload;
// rows not yet due or already complete are left alone. The job's first
// pass runs at start, so the queue is filled and the server restarted.
// Usage: node contract/parity/uploads-cleanup.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users } = h;
const dir = join(h.runDir, "data", "uploads");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const iso = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?(Z|[+-]\d\d:\d\d)$/;
const mask = (d) => {
  if (d === null || typeof d !== "object") return typeof d === "string" && iso.test(d) ? "time" : d;
  if (Array.isArray(d)) return d.map(mask);
  return Object.fromEntries(Object.entries(d).map(([k, v]) => [k, k.endsWith("seconds_ago") || k === "uptime_seconds" ? typeof v : mask(v)]));
};
const health = async () => {
  const r = await h.call("GET", "/api/health");
  return { status: r.status, body: mask(r.json), cleanup: r.text.match(/"account_asset_cleanup":(\{.*?\}\})/)?.[1]?.replace(/"\d{4}-[^"]*"/g, '"T"') ?? null };
};

const out = {};
try {
  await sleep(1500);
  out.start = await health();
  await h.register(["alice"]);
  mkdirSync(join(dir, "sub"), { recursive: true });
  for (const n of ["gone.png", "kept.png", "Case.png", "sub/deep.png", "later.png", "done.png"]) writeFileSync(join(dir, n), "x");
  mkdirSync(join(dir, "adir"), { recursive: true });
  q(`UPDATE users SET avatar_url='/api/uploads/KEPT.png' WHERE id='${users.alice.id}'`);
  const now = Math.floor(Date.now() / 1000);
  q(`INSERT INTO account_asset_cleanup(file_url,requested_at,attempts,next_attempt_at,completed_at) VALUES
    ('/api/uploads/gone.png',1,0,0,NULL), ('/api/uploads/kept.png',2,0,0,NULL), ('/api/uploads/missing.png',3,0,0,NULL),
    ('/api/uploads/sub/deep.png',4,0,0,NULL), ('/api/uploads/bad%20x.png',5,0,0,NULL), ('/api/uploads/adir',6,0,0,NULL),
    ('/elsewhere/x.png',7,0,0,NULL), ('/api/uploads/later.png',8,0,${now + 3600},NULL), ('/api/uploads/done.png',9,0,0,5)`);
  await h.restart();
  await sleep(2500);
  out.after = await health();
  out.rows = q(`SELECT string_agg(file_url||' attempts='||attempts||' next='||CASE WHEN next_attempt_at=0 THEN '0' WHEN next_attempt_at>${now + 1000} THEN 'later' ELSE 'soon' END||' retired='||(retired_at IS NOT NULL)||' completed='||coalesce(completed_at::text,'null'), E'\n' ORDER BY requested_at) FROM account_asset_cleanup`).replace(/completed=\d{6,}/g, "completed=now").split("\n");
  out.files = Object.fromEntries(["gone.png", "kept.png", "Case.png", "sub/deep.png", "later.png", "done.png", "adir"].map((n) => [n, existsSync(join(dir, n))]));
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
