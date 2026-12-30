// Register, login, refresh, me and a wrong-password logout-all on a fresh
// database; prints the resulting rows in a comparable form.
// Usage: node contract/parity/rows.mjs <server-exe> <port>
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
if (spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
const fxEnv = { ...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
if (c.status !== 0) throw new Error(c.stderr);
const url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
const server = spawn(resolve(exe), [], { cwd: runDir, env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: PORT, DATABASE_URL: url,
  JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
  LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development" }, stdio: "ignore" });
const cleanup = () => {
  spawnSync("taskkill", ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" });
  spawnSync(fixture, ["drop", runDir, runId], { env: fxEnv, stdio: "ignore" });
  rmSync(runDir, { recursive: true, force: true });
};
try {
  for (let i = 0; ; i++) {
    try { if ((await fetch(`http://127.0.0.1:${PORT}/api/health`)).ok) break; } catch {}
    if (i > 240) throw new Error("not healthy");
    await new Promise((r) => setTimeout(r, 500));
  }
  const base = `http://127.0.0.1:${PORT}`;
  const post = (path, body, headers = {}) => fetch(base + path, { method: "POST", headers: { "Content-Type": "application/json", ...headers }, body: JSON.stringify(body) });
  const out = {};
  const longUA = "Ü".repeat(130) + "-tail";
  let r = await post("/api/auth/register", { username: "parity_user", password: "password123", display_name: " Par ", email: " p@x.io " }, { "X-HiChat-Client": "web", "User-Agent": longUA });
  out.register = r.status;
  r = await post("/api/auth/login", { username: "PARITY_user", password: "password123" }, { "X-HiChat-Client": "electron", "User-Agent": "Electron/1 \t tab" });
  out.login = r.status;
  const login = await r.json();
  const cookie = r.headers.getSetCookie().find((x) => x.startsWith("hichat_refresh=")).split(";")[0].split("=")[1];
  r = await post("/api/auth/refresh", { refresh_token: cookie }, { "User-Agent": "later-ua" });
  out.refresh = r.status;
  const refreshed = await r.json();
  r = await fetch(base + "/api/users/me", { headers: { Authorization: `Bearer ${refreshed.data.access_token}` } });
  out.me = r.status;
  const me = (await r.json()).data;
  out.meKeys = Object.keys(me).join(",");
  out.loginLastSeen = login.data.user.last_seen_at;
  r = await post("/api/auth/logout-all", { expected_user_id: me.id, password: "wrong-password" }, { Authorization: `Bearer ${refreshed.data.access_token}` });
  out.logoutAllWrong = r.status;
  const q = (sql) => {
  // A failed statement throws: a scenario must not run on a setup that did not happen.
  const r = spawnSync("docker", ["exec", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1", "-c", sql], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
  return r.stdout.trim();
};
  out.users = q("SELECT username, display_name, email, status, pref_status, language, dm_privacy, token_version, length(id), last_seen_at IS NULL, is_platform_admin FROM users");
  out.sessions = q("SELECT length(id), refresh_token = refresh_token_hash, length(refresh_token_hash), extract(microseconds from expires_at)::bigint % 1000000, round(extract(epoch from expires_at - created_at)/86400), auth_session_id IS NOT NULL, token_version, device_id IS NULL FROM sessions ORDER BY created_at");
  out.authSessions = q("SELECT length(id), client_type, user_agent, octet_length(user_agent), token_version, revoked_at IS NULL, round((expires_at - created_at)/86400.0), last_active_at >= created_at FROM auth_sessions ORDER BY client_type");
  out.mfa = q("SELECT attempt_count, attempt_window > 0, secret IS NULL, recovery_hashes, last_step FROM account_mfa");
  console.log(JSON.stringify(out, null, 1));
} finally { cleanup(); }
