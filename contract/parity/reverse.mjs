// Rollback check: <writer-exe> creates MFA, password and reset state, then
// <reader-exe> must accept it on the same database (Rust writes, Go reads).
// Usage: node contract/parity/reverse.mjs <writer-exe> <reader-exe> <port>
// From the repository root, with GO the Go server binary and RS
// crates/server/target/release/hichat-server.exe; each mixed run is
// compared with the Go-only baseline:
//   node contract/parity/reverse.mjs $GO $GO 9591 > rev-go-go.json
//   node contract/parity/reverse.mjs $RS $GO 9591 > rev-rs-go.json   (Rust writes, Go reads)
//   node contract/parity/reverse.mjs $GO $RS 9591 > rev-go-rs.json   (Go writes, Rust reads)
//   diff rev-go-go.json rev-rs-go.json; diff rev-go-go.json rev-go-rs.json
// Needs HICHAT_E2E_POSTGRES_DSN (contract/README.md) and
// HICHAT_E2E_PG_CONTAINER, the fixture container's name, for psql.
import { spawn, spawnSync } from "node:child_process";
import { createHash, createHmac, randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [writerExe, readerExe, PORT] = process.argv.slice(2);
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


const s = (r) => [r.status, r.json?.code ?? null, r.json?.data ? Object.keys(r.json.data).sort().join(",") : null];
try {
  // Phase 1: the writer (Rust) creates the security state.
  await start(writerExe);
  const reg = await call("POST", "/api/auth/register", { username: "rev", password: "password123", email: "r@x.io" });
  const uid = reg.json.data.user.id, A = { Authorization: `Bearer ${reg.json.data.access_token}` };
  const setup = await call("POST", "/api/users/me/mfa/setup", { expected_user_id: uid, password: "password123" }, A);
  const secret = setup.json.data.secret;
  const S = Math.floor(Date.now() / 1000 / 30);
  const confirm = await call("POST", "/api/users/me/mfa/confirm", { expected_user_id: uid, setup_id: setup.json.data.setup_id, code: totp(secret, S) }, A);
  const codes = confirm.json.data.recovery_codes;
  const pw = await call("POST", "/api/users/me/password", { current_password: "password123", new_password: "password456" }, A);
  // a second account: password set by Rust's reset-password
  await call("POST", "/api/auth/register", { username: "rev2", password: "password123", email: "r2@x.io" }, { "X-Forwarded-For": "203.0.113.9" });
  const uid2 = q("SELECT id FROM users WHERE username='rev2'");
  q(`INSERT INTO password_reset_tokens(user_id, token_hash, expires_at) VALUES ('${uid2}', '${createHash("sha256").update("tok").digest("hex")}', now() + interval '1 hour')`);
  const reset = await call("POST", "/api/auth/reset-password", { token: "tok", new_password: "password789" });
  const out = { writer: [setup.status, confirm.status, pw.status, reset.status, codes.length] };
  stop();
  await sleep(1000);

  // Phase 2: the reader (Go) uses it.
  await start(readerExe);
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  const login = (u, p, extra, ipN) => call("POST", "/api/auth/login", { username: u, password: p, ...extra }, { "X-Forwarded-For": `198.51.100.${ipN}` });
  out.oldPassword = s(await login("rev", "password123", { mfa_code: totp(secret, S + 1) }, 1));
  out.noCode = s(await login("rev", "password456", {}, 2));
  const l = await login("rev", "password456", { mfa_code: totp(secret, S + 1) }, 3);
  out.totp = s(l);
  out.recovery = s(await login("rev", "password456", { mfa_code: codes[5] }, 4));
  out.recoveryLeft = q(`SELECT json_array_length(recovery_hashes) FROM account_mfa WHERE user_id='${uid}'`);
  out.status = (await call("GET", `/api/users/me/mfa?expected_user_id=${uid}`, undefined, { Authorization: `Bearer ${l.json.data.access_token}` })).json?.data;
  out.disable = s(await call("POST", "/api/users/me/mfa/disable", { expected_user_id: uid, password: "password456", code: codes[6] }, { Authorization: `Bearer ${l.json.data.access_token}` }));
  out.resetLogin = s(await login("rev2", "password789", {}, 5));
  console.log(JSON.stringify(out));
} finally { cleanup(); }
