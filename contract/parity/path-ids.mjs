// Path ids that unescape to invalid UTF-8, on every ported route with a
// path wildcard. Go hands the raw bytes to its handlers (PostgreSQL refuses
// them when they reach a query); Rust must answer the same at every gate and
// handler. Each route is called with every wildcard invalid, then, for
// routes inside a server, with a real server and the other wildcards
// invalid. Run once per server and diff.
// Usage: node contract/parity/path-ids.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { readFileSync } from "node:fs";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const src = new URL("../../crates/server/src/", import.meta.url);
const table = readFileSync(new URL("routes_table.rs", src), "utf8");
// Every name handed to map.insert, on one line or split over several, so
// lower-case Go receivers such as "d.botHandler.Create" are covered too.
const registry = new Set([...readFileSync(new URL("handlers/mod.rs", src), "utf8").matchAll(/map\.insert\(\s*"([^"]+)"/g)].map((m) => m[1]));
const routes = [...table.matchAll(/method: "([A-Z]+)", pattern: "([^"]+)",.*?handler: "([^"]+)"/g)]
  .map(([, method, pattern, handler]) => ({ method, pattern, handler }))
  .filter((r) => registry.has(r.handler) && /\{[A-Za-z]+(\.\.\.)?\}/.test(r.pattern));

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data))))];

// An invalid byte alone, after valid text, and a truncated sequence.
const BAD = ["%FF", "ab%C3", "%E2%82%20"];

const out = { routes: routes.length };
try {
  await h.register(["owner"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','One','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('e1','s1','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o1','s1','Owner','#E74C3C',100,1073741823,0,1,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','o1','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','general','text',0,${T})`);

  const fill = (pattern, value, server) => pattern.replace(/\{([A-Za-z]+)(\.\.\.)?\}/g, (_, name) => (server && name === "serverId") ? server : value);
  for (const r of routes) {
    const body = r.method === "GET" || r.method === "HEAD" ? undefined : "{}";
    const names = [...r.pattern.matchAll(/\{([A-Za-z]+)/g)].map((m) => m[1]);
    for (const bad of BAD) {
      out[`${r.method} ${r.pattern} all=${bad}`] = sum(await call(r.method, fill(r.pattern, bad), body, as("owner")));
      if (names.includes("serverId") && names.length > 1) {
        out[`${r.method} ${r.pattern} s1+${bad}`] = sum(await call(r.method, fill(r.pattern, bad, "s1"), body, as("owner")));
      }
    }
  }
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
