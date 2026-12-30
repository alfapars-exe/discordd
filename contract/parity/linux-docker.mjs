// harness.mjs for a Linux server binary in a Docker container, for the
// scripts that need what only Linux does: real signals (docker stop sends
// SIGTERM, docker kill -s INT sends SIGINT), glibc errno texts, the Unix
// resolver, /etc/mime.types and /etc/localtime.
//
// Layout (all containers are the caller's own; see
// crates/server/parity-notes/w13-linux-run.md for how they were made):
//   - PostgreSQL in container $LINUX_PG (default hichat-w13-linux-pg), from
//     the e2e fixture image with the shared test certificates, verify-full
//     mTLS. Its network namespace is the servers': the server certificate
//     names 127.0.0.1 only. The ports the scripts use are published on it.
//   - The server binary (a Linux build on this machine's disk) is mounted
//     read-only into $LINUX_IMAGE (default: the Go server's own runtime
//     image, so tzdata, mime.types and CA files are production's) and runs
//     as PID 1, stdout and stderr in one stream: `sh -c 'exec bin 2>&1'`.
//   - Client certificates come from the volume $LINUX_CERTS (default
//     hichat-w13-linux-certs, key mode 0600).
// Each open() makes a fresh database in that PostgreSQL.
//
// The returned object has harness.mjs's shape (q, call, register, as,
// tables, restart, log, base, anon, label, users, done) plus
//   signal(sig)  "STOP" is `docker stop -t 60` (SIGTERM, then waits), any
//                other name `docker kill -s <sig>`
//   proc()       { exitCode, once("exit", cb) } of the running server
//   name         the server container's name
//   exec(cmd)    runs a shell command in the server's container
//   restart(env, { dockerArgs, pre })  a new container on the same database
// Connections from this machine reach the server through Docker Desktop's
// port forwarder, which accepts and closes on its own: whether a connect is
// refused, or how a socket ended, describes the forwarder, not the server.
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, rmSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../..", import.meta.url));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const PG = process.env.LINUX_PG || "hichat-w13-linux-pg";
export const IMAGE = process.env.LINUX_IMAGE || "hichat-primary-qa:20261024-fatal-logging";
export const CERTS = process.env.LINUX_CERTS || "hichat-w13-linux-certs";
const docker = (args, input) => spawnSync("docker", args, { input, encoding: "utf8", env: { ...process.env, MSYS_NO_PATHCONV: "1" } });

export async function open(exe, port, opts = {}) {
  const db = `w13_${randomBytes(6).toString("hex")}`;
  const name = `hichat-w13-linux-srv${port}`;
  const runDir = join(root, "e2e", ".tmp", `linux-${db}`);
  mkdirSync(runDir, { recursive: true });
  const psql = (sql, database = db) => {
    const r = docker(["exec", "-i", PG, "psql", "-U", "hichat_e2e", "-d", database, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1"], sql);
    if (r.status !== 0) throw new Error(`psql: ${(r.stderr || "").trim()}`);
    return r.stdout.trim();
  };
  psql(`CREATE DATABASE ${db}`, "postgres");
  let server = null;
  const kill = () => { docker(["rm", "-f", name]); };
  process.on("exit", () => { kill(); try { psql(`DROP DATABASE IF EXISTS ${db} WITH (FORCE)`, "postgres"); } catch {} rmSync(runDir, { recursive: true, force: true }); });
  kill();

  const url = `postgres://hichat_e2e@127.0.0.1:5432/${db}?sslmode=verify-full&sslrootcert=/certs/ca.crt&sslcert=/certs/client.crt&sslkey=/certs/client.key`;
  const logFile = join(runDir, "server.log");
  const base = `http://127.0.0.1:${port}`;
  const bin = resolve(exe);
  const launch = async (extraEnv = {}, extra = {}) => {
    const env = { SERVER_HOST: "0.0.0.0", SERVER_PORT: String(port), DATABASE_URL: url,
      JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
      LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development",
      UPLOAD_DIR: "/work/data/uploads", DATA_EXPORT_DIR: "/work/data/exports",
      // Requests arrive from the port forwarder's address, not loopback.
      TRUSTED_PROXIES: "0.0.0.0/0", ...opts.env, ...extraEnv };
    const args = ["run", "--rm", "--name", name, "--network", `container:${PG}`, "--tmpfs", "/work:exec,size=512m", "-w", "/work",
      "-v", `${dirname(bin)}:/srvbin:ro`, "-v", `${CERTS}:/certs:ro`, ...(opts.dockerArgs || []), ...(extra.dockerArgs || []),
      ...Object.entries(env).flatMap(([k, v]) => ["-e", `${k}=${v}`]),
      "--entrypoint", "sh", IMAGE, "-c", `${extra.pre ? `${extra.pre} && ` : ""}exec /srvbin/${basename(bin)} 2>&1`];
    const fd = openSync(logFile, "a");
    const p = spawn("docker", args, { stdio: ["ignore", fd, fd], env: { ...process.env, MSYS_NO_PATHCONV: "1" } });
    closeSync(fd);
    p.on("error", (e) => { console.error(e); process.exit(2); });
    server = p;
    for (let i = 0; ; i++) {
      try { if ((await fetch(`${base}/api/health`)).ok) break; } catch {}
      if (p.exitCode !== null) throw new Error(`server exited ${p.exitCode}: ${readFileSync(logFile, "utf8").slice(-2000)}`);
      if (i > 400) throw new Error("not healthy");
      await sleep(250);
    }
  };
  await launch();
  // extra.dockerArgs: more `docker run` arguments; extra.pre: a shell
  // command run before the server is exec'd (as root, in the container).
  const restart = async (extraEnv, extra) => {
    kill();
    if (server && server.exitCode === null) await new Promise((r) => server.once("exit", r));
    await sleep(500);
    await launch(extraEnv, extra);
  };
  // A shell command in the running server's container.
  const exec = (cmd, input) => docker(["exec", "-i", name, "sh", "-c", cmd], input);
  const log = () => readFileSync(logFile, "utf8");
  const signal = (sig) => {
    const args = sig === "STOP" ? ["stop", "-t", "60", name] : ["kill", "-s", sig, name];
    return new Promise((r) => { const p = spawn("docker", args, { stdio: "ignore" }); p.on("exit", r); });
  };

  const ids = new Map();
  const label = (v) => { if (!ids.has(v)) ids.set(v, `id${ids.size}`); return ids.get(v); };
  const anon = (s) => typeof s === "string" ? s.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b[0-9a-f]{16}\b/g, label) : s;
  const call = async (method, path, body, headers = {}) => {
    const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json, text, type: r.headers.get("content-type") };
  };
  const users = {};
  let n = 0;
  const register = async (names) => {
    for (const u of names) {
      const r = await call("POST", "/api/auth/register", JSON.stringify({ username: u, password: "password123", email: `${u}@x.io` }), { "X-Forwarded-For": `203.0.113.${++n}` });
      if (!r.json?.data?.user) throw new Error(`register ${u}: ${r.status} ${r.text}`);
      users[u] = { id: r.json.data.user.id, token: r.json.data.access_token };
      label(users[u].id);
    }
  };
  const as = (u) => ({ Authorization: `Bearer ${users[u].token}` });
  const tables = () => psql(`SELECT string_agg(t.tablename || '=' || (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', t.schemaname, t.tablename), false, true, '')))[1]::text, ',' ORDER BY t.tablename) FROM pg_tables t WHERE t.schemaname='public' AND t.tablename <> 'app_logs'`);
  const done = (out) => { if (out !== undefined) console.log(JSON.stringify(out, null, 1)); process.exit(0); };
  return { q: psql, exec, call, label, anon, users, register, as, tables, done, restart, log, runDir, base, signal, name, db, proc: () => server };
}
