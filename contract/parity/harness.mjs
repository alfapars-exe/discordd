// Shared setup for the parity scenarios: a fresh database from the e2e
// fixture, one server binary on it, psql through the fixture container, and
// response summaries that hide ids and timestamps.
// Needs HICHAT_E2E_POSTGRES_DSN (contract/README.md) and
// HICHAT_E2E_PG_CONTAINER, the fixture container's name.
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../..", import.meta.url));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// `opts.wrap`: a launcher program that starts the server as its child and
// takes commands on stdin (tools/ctrlrun.rs, for console control events);
// `h.proc()` is then the launcher's process.
// `opts.container`: the server is a Linux program in a running container of
// your own that has the port published (0.0.0.0 inside, 127.0.0.1 here);
// `exe` is its path in there. `{ name, env }`: `env` is what it gets besides
// the server's settings. The database's certificates name 127.0.0.1: the
// container needs their directory mounted at /pg and the database's port
// relayed to the host on its own 127.0.0.1.
export async function open(exe, port, opts = {}) {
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
  // In a container: only while the process of that id is the server.
  const KILL = 'p=$(cat /tmp/server.pid) && [ "$(readlink /proc/$p/exe)" = "$(readlink -f "$0")" ] && kill -9 $p; rm -f /tmp/server.pid';
  // A server that already ended on its own (shutdown.mjs) is not killed: its
  // process id may belong to something else by now.
  const stop = () => { if (server && server.exitCode === null && server.signalCode === null) spawnSync("taskkill", ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" }); server = null;
    if (opts.container) spawnSync("docker", ["exec", opts.container.name, "sh", "-c", KILL, exe], { stdio: "ignore" }); };
  process.on("exit", () => { stop(); if (created) spawnSync(fixture, ["drop", runDir, runId], { env: fxEnv, stdio: "ignore" }); rmSync(runDir, { recursive: true, force: true }); });

  if (spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
  const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
  if (c.status !== 0) throw new Error(c.stderr);
  created = true;
  const url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
  const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);

  // Both output streams of every run go to one log file (`log()`).
  const logFile = join(runDir, "server.log");
  const base = `http://127.0.0.1:${port}`;
  const launch = async (extraEnv = {}) => {
    const fd = openSync(logFile, "a");
    const env = { SERVER_HOST: "127.0.0.1", SERVER_PORT: port, DATABASE_URL: url,
      JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
      LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development", ...opts.env, ...extraEnv };
    let [cmd, args] = opts.wrap ? [resolve(opts.wrap), [resolve(exe)]] : [resolve(exe), []];
    if (opts.container) {
      const inside = { ...env, SERVER_HOST: "0.0.0.0", DATABASE_URL: url.replace(/(sslrootcert|sslcert|sslkey)=[^&]*(\/|%2F)/g, "$1=/pg/"), ...opts.container.env };
      [cmd, args] = ["docker", ["exec", ...Object.keys(inside).flatMap((k) => ["-e", k]), ...(opts.container.env?.PATH ? ["-e", `PATH=${opts.container.env.PATH}`] : []), "-w", "/tmp", opts.container.name, "sh", "-c", "echo $$ > /tmp/server.pid; exec \"$0\"", exe]];
      Object.assign(env, inside);
    }
    server = spawn(cmd, args, { cwd: runDir, env: { ...process.env, ...env, ...(opts.container ? { PATH: process.env.PATH } : {}) }, stdio: [opts.wrap ? "pipe" : "ignore", fd, fd] });
    closeSync(fd);
    server.on("error", (e) => { console.error(e); process.exit(2); });
    for (let i = 0; ; i++) {
      try { if ((await fetch(`${base}/api/health`)).ok) break; } catch {}
      if (i > 400) throw new Error("not healthy");
      await sleep(500);
    }
  };
  await launch();
  // Stops the server and boots it again on the same database, for work
  // that happens at startup, with extra environment for the new run.
  // `nextExe`: from here on another server binary (rollback.mjs).
  const restart = async (extraEnv, nextExe) => { stop(); await sleep(1000); exe = nextExe ?? exe; await launch(extraEnv); };
  const log = () => readFileSync(logFile, "utf8");

  // A failed statement throws: a scenario must not run on a setup that did
  // not happen.
  const q = (sql) => {
    const r = spawnSync("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1"], { input: sql, encoding: "utf8" });
    if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
    return r.stdout.trim();
  };
  const ids = new Map();
  const label = (v) => { if (!ids.has(v)) ids.set(v, `id${ids.size}`); return ids.get(v); };
  const anon = (s) => typeof s === "string" ? s.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b[0-9a-f]{16}\b/g, label) : s;
  const call = async (method, path, body, headers = {}) => {
    const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json, text, retry: r.headers.get("retry-after"), type: r.headers.get("content-type"), cache: r.headers.get("cache-control") };
  };
  // RequestLogger's records whose "METHOD path" matches, as "METHOD path
  // status bytes", sorted: the byte count is what the handler wrote, for a HEAD too.
  const accessLog = (re) => [...log().matchAll(/ msg="http request" .*? method=(\S+) path=("(?:[^"\\]|\\.)*"|\S+) status=(\d+) bytes=(\d+) /g)]
    .filter((m) => re.test(`${m[1]} ${m[2]}`)).map((m) => anon(m.slice(1, 5).join(" "))).sort();
  const users = {};
  let n = 0;
  const register = async (names) => {
    for (const u of names) {
      const r = await call("POST", "/api/auth/register", JSON.stringify({ username: u, password: "password123", email: `${u}@x.io` }), { "X-Forwarded-For": `203.0.113.${++n}` });
      users[u] = { id: r.json.data.user.id, token: r.json.data.access_token };
      label(users[u].id);
    }
  };
  const as = (u) => ({ Authorization: `Bearer ${users[u].token}` });
  // Every table's row count but app_logs: its rows are compared by
  // applog-copy.mjs and applog-http.mjs, whose err text can differ
  // (parity-notes/logging.md).
  const tables = () => q(`SELECT string_agg(t.tablename || '=' || (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', t.schemaname, t.tablename), false, true, '')))[1]::text, ',' ORDER BY t.tablename) FROM pg_tables t WHERE t.schemaname='public' AND t.tablename <> 'app_logs'`);
  // The child server keeps the event loop alive: end the run explicitly.
  const done = (out) => { if (out !== undefined) console.log(JSON.stringify(out, null, 1)); process.exit(0); };
  return { q, call, label, anon, users, register, as, tables, done, restart, log, accessLog, runDir, base, proc: () => server };
}
