// The Go server enables MFA, then <exe> serves MFA login, verified logout-all
// and refresh reuse on the same database. Run once with Go and once with Rust
// as <exe> and diff the output.
// Usage: node contract/parity/mfa-login.mjs <go-exe> <exe> <port>
// Go against Rust, from the repository root (Go enables MFA in both runs):
//   node contract/parity/mfa-login.mjs $GO $GO 9590 > mfa-go.json
//   node contract/parity/mfa-login.mjs $GO crates/server/target/release/hichat-server.exe 9590 > mfa-rs.json
//   diff mfa-go.json mfa-rs.json
// with GO the Go server binary. The second argument is the server under
// test; passing Rust as the first is not the comparison.
// Needs HICHAT_E2E_POSTGRES_DSN (contract/README.md) and
// HICHAT_E2E_PG_CONTAINER, the fixture container's name, for psql.
import { spawn, spawnSync } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [goExe, exe, PORT] = process.argv.slice(2);
const root = fileURLToPath(new URL("../..", import.meta.url));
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
const stop = () => { if (server) spawnSync("taskkill", ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" }); server = null; };
const cleanup = () => { stop(); if (created) spawnSync(fixture, ["drop", runDir, runId], { env: fxEnv, stdio: "ignore" }); rmSync(runDir, { recursive: true, force: true }); };
process.on("exit", cleanup);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function b32decode(s) {
  const alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"; let bits = 0, value = 0; const out = [];
  for (const ch of s) { value = (value << 5) | alpha.indexOf(ch); bits += 5; if (bits >= 8) { out.push((value >>> (bits - 8)) & 255); bits -= 8; } }
  return Buffer.from(out);
}
function totp(secret, step) {
  const counter = Buffer.alloc(8); counter.writeBigUInt64BE(BigInt(step));
  const sum = createHmac("sha1", b32decode(secret)).update(counter).digest();
  const off = sum[sum.length - 1] & 15;
  return String((sum.readUInt32BE(off) & 0x7fffffff) % 1000000).padStart(6, "0");
}

async function start(bin) {
  server = spawn(resolve(bin), [], { cwd: runDir, env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: PORT, DATABASE_URL: url,
    JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
    LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development" }, stdio: "ignore" });
  server.on("error", (e) => { console.error(e); process.exit(2); });
  for (let i = 0; ; i++) {
    try { if ((await fetch(`http://127.0.0.1:${PORT}/api/health`)).ok) return; } catch {}
    if (i > 400) throw new Error("not healthy");
    await sleep(500);
  }
}

if (spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
if (c.status !== 0) throw new Error(c.stderr);
created = true;
const url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
const q = (sql) => {
  // A failed statement throws: a scenario must not run on a setup that did not happen.
  const r = spawnSync("docker", ["exec", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1", "-c", sql], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
  return r.stdout.trim();
};
const base = `http://127.0.0.1:${PORT}`;
const call = async (method, path, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body: body === undefined ? undefined : JSON.stringify(body) });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, retry: r.headers.get("retry-after"), cookies: r.headers.getSetCookie() };
};
const summary = (r) => [r.status, r.json?.error ?? null, r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry, r.json?.data ? Object.keys(r.json.data).sort().join(",") : null];
const resetAttempts = () => q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");

try {
  // Phase 1: Go enables MFA for "mfa_user".
  await start(goExe);
  const reg = await call("POST", "/api/auth/register", { username: "mfa_user", password: "password123", email: "m@x.io" });
  const token = reg.json.data.access_token, userId = reg.json.data.user.id;
  const setup = await call("POST", "/api/users/me/mfa/setup", { expected_user_id: userId, password: "password123" }, { Authorization: `Bearer ${token}` });
  const secret = setup.json.data.secret;
  const S = Math.floor(Date.now() / 1000 / 30);
  const confirm = await call("POST", "/api/users/me/mfa/confirm", { expected_user_id: userId, setup_id: setup.json.data.setup_id, code: totp(secret, S) }, { Authorization: `Bearer ${token}` });
  const recovery = confirm.json.data.recovery_codes;
  const lastStep0 = Number(q("SELECT last_step FROM account_mfa"));
  stop();
  await sleep(1000);

  // Phase 2: the server under test.
  await start(exe);
  const out = { setup: setup.status, confirm: confirm.status, recoveryCodes: recovery.length };
  let ipN = 1;
  const login = (extra) => call("POST", "/api/auth/login", { username: "mfa_user", password: "password123", ...extra }, { "X-Forwarded-For": `198.51.100.${ipN++}` });
  resetAttempts();
  out.noCode = summary(await login({}));
  out.wrongCode = summary(await login({ mfa_code: "000000" === totp(secret, S + 1) ? "111111" : "000000" }));
  resetAttempts();
  const fresh = totp(secret, lastStep0 + 1);
  out.validTotp = summary(await login({ mfa_code: fresh }));
  out.lastStepAfterTotp = Number(q("SELECT last_step FROM account_mfa")) - lastStep0;
  out.replay = summary(await login({ mfa_code: fresh }));
  resetAttempts();
  const viaRecovery = await login({ mfa_code: recovery[0] });
  out.recovery = summary(viaRecovery);
  out.recoveryLeft = q("SELECT json_array_length(recovery_hashes) FROM account_mfa");
  out.recoveryReuse = summary(await login({ mfa_code: recovery[0] }));
  resetAttempts();
  const limited = [];
  for (let i = 0; i < 6; i++) limited.push(summary(await login({ mfa_code: "12345x" })));
  out.rateLimit = limited;
  out.attempts = q("SELECT attempt_count FROM account_mfa");
  resetAttempts();
  const access = viaRecovery.json.data.access_token, mfaUserId = viaRecovery.json.data.user.id;
  const auth = { Authorization: `Bearer ${access}` };
  out.logoutAllNoCode = summary(await call("POST", "/api/auth/logout-all", { expected_user_id: mfaUserId, password: "password123" }, auth));
  out.logoutAllWrongCode = summary(await call("POST", "/api/auth/logout-all", { expected_user_id: mfaUserId, password: "password123", code: "abc" }, auth));
  out.logoutAllOk = summary(await call("POST", "/api/auth/logout-all", { expected_user_id: mfaUserId, password: "password123", code: recovery[1] }, auth));
  out.meAfterLogoutAll = summary(await call("GET", "/api/users/me", undefined, auth));
  out.mfaUserRows = q(`SELECT u.token_version, (SELECT count(*) FROM auth_sessions a WHERE a.user_id=u.id AND a.revoked_at IS NULL), (SELECT count(*) FROM sessions s WHERE s.user_id=u.id) FROM users u WHERE u.username='mfa_user'`);

  // Refresh reuse after the 5-second window, on a user without MFA.
  await call("POST", "/api/auth/register", { username: "reuse_user", password: "password123", email: "r@x.io" });
  const l = await call("POST", "/api/auth/login", { username: "reuse_user", password: "password123" }, { "X-Forwarded-For": "203.0.113.7" });
  const rt1 = l.json && l.cookies.find((x) => x.startsWith("hichat_refresh=")).split(";")[0].split("=")[1];
  const r2 = await call("POST", "/api/auth/refresh", { refresh_token: rt1 });
  out.rotate = summary(r2);
  await sleep(6000);
  out.reuse = summary(await call("POST", "/api/auth/refresh", { refresh_token: rt1 }));
  out.meAfterReuse = summary(await call("GET", "/api/users/me", undefined, { Authorization: `Bearer ${r2.json.data.access_token}` }));
  out.reuseRows = q(`SELECT u.token_version, (SELECT count(*) FROM auth_sessions a WHERE a.user_id=u.id AND a.revoked_at IS NULL), (SELECT count(*) FROM sessions s WHERE s.user_id=u.id) FROM users u WHERE u.username='reuse_user'`);
  console.log(JSON.stringify(out, null, 1));
} finally { cleanup(); }
