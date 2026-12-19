// The maintenance sweep at startup: expired refresh-token sessions and
// link-preview cache rows older than a week are deleted. Rows are seeded,
// then the server is restarted so its boot sweep sees them. The orphan
// census logs nothing on a consistent database; orphans cannot be seeded
// to compare it, because Go's startup repair (repairOrphanedServerData,
// not yet in Rust) deletes them before the sweep runs. Log formats differ
// between the servers, so only census facts (table and count) would be
// compared. Run once per server and diff.
// Usage: node contract/parity/maintenance.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// `table … orphan_rows N` from a plain or JSON log line.
const census = (log) => log.split(/\r?\n/).filter((l) => l.includes("orphan")).map((l) => {
  const m = l.match(/"?table"?\s*[=:]\s*"?([a-z_]+)"?.*?"?orphan_rows"?\s*[=:]\s*(\d+)/);
  return m ? `${m[1]}=${m[2]}` : null;
}).filter(Boolean).sort();

const out = {};
try {
  await h.register(["owner"]);
  const id = (u) => users[u].id;
  out.censusBefore = census(h.log());
  q(`INSERT INTO sessions(id,user_id,refresh_token,expires_at) VALUES
     ('old1','${id("owner")}','rt-old1',now() - interval '1 hour'),
     ('old2','${id("owner")}','rt-old2',now() - interval '30 days'),
     ('live','${id("owner")}','rt-live',now() + interval '1 hour')`);
  q(`INSERT INTO link_previews(url,fetched_at) VALUES
     ('https://a.example/8d', now() - interval '8 days'),
     ('https://a.example/7d1m', now() - interval '7 days 1 minute'),
     ('https://a.example/6d', now() - interval '6 days'),
     ('https://a.example/now', now())`);
  await h.restart();
  // The sweep runs in the background right after startup.
  await sleep(3000);
  out.sessions = q(`SELECT id FROM sessions WHERE id IN ('old1','old2','live') ORDER BY id`);
  out.previews = q(`SELECT url FROM link_previews ORDER BY url`);
  out.census = census(h.log());
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
