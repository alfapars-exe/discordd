// Sessions, e-mail and password change, reset tokens and MFA management on a
// fresh database. Run once per server and diff the output.
// Usage: node contract/parity/account.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN (contract/README.md) and
// HICHAT_E2E_PG_CONTAINER, the fixture container's name, for psql.
import { spawn, spawnSync } from "node:child_process";
import { createHash, createHmac, randomBytes } from "node:crypto";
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


const ids = new Map();
const label = (v) => { if (!ids.has(v)) ids.set(v, `id${ids.size}`); return ids.get(v); };
const sortSessions = (d) => d && d.sessions ? { sessions: d.sessions, current_session_id: d.current_session_id } : d;
const sum = (r) => [r.status, r.json?.error ?? null, r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry, r.cache ?? null, r.json?.data === undefined ? null : shape(r.json.data)];
function shape(d) {
  if (d === null || typeof d !== "object") return d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) {
    if (k === "id" || k === "current_session_id" || k === "setup_id") o[k] = label(v);
    else if (["created_at", "last_active_at", "expires_at"].includes(k)) o[k] = typeof v;
    else if (k === "secret") o[k] = v.length;
    else if (k === "uri") o[k] = v.replace(/secret=[A-Z2-7]+/, "secret=S").replace(/HiChat:[0-9a-f]+/, "HiChat:U");
    else if (k === "recovery_codes") o[k] = v.map((c) => /^[0-9a-f]{8}(-[0-9a-f]{8}){3}$/.test(c));
    else if (k === "access_token") o[k] = "jwt";
    else if (k === "sessions") o[k] = [...v].sort((a, b) => a.user_agent.localeCompare(b.user_agent)).map(shape);
    else if (k === "user") o[k] = Object.keys(v).length;
    else o[k] = shape(v);
  }
  return o;
}
const raw = async (method, path, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, retry: r.headers.get("retry-after"), cache: r.headers.get("cache-control") };
};
const J = (method, path, body, headers) => raw(method, path, body === undefined ? undefined : JSON.stringify(body), headers);
let ip = 1;
const login = (username, password, ua) => J("POST", "/api/auth/login", { username, password }, { "X-Forwarded-For": `198.51.100.${ip++}`, "User-Agent": ua, "X-HiChat-Client": "web" });

try {
  await start(exe);
  const out = {};
  const reg = await J("POST", "/api/auth/register", { username: "acct", password: "password123", email: "a@x.io" }, { "X-Forwarded-For": "203.0.113.1" });
  await J("POST", "/api/auth/register", { username: "other", password: "password123", email: "b@x.io" }, { "X-Forwarded-For": "203.0.113.2" });
  const uid = reg.json.data.user.id;
  const t1 = reg.json.data.access_token;
  const l2 = await login("acct", "password123", "UA two");
  const l3 = await login("acct", "password123", "UA three");
  const A = (t) => ({ Authorization: `Bearer ${t}` });
  const sessions = (t, qs = `expected_user_id=${uid}`) => J("GET", `/api/users/me/sessions?${qs}`, undefined, A(t));
  out.listMismatch = sum(await sessions(t1, "expected_user_id=nope"));
  out.listBadEscape = sum(await sessions(t1, `expected_user_id=%zz&expected_user_id=${uid}`));
  out.listSemicolon = sum(await sessions(t1, `a=1;b=2&expected_user_id=${uid}`));
  out.listPlus = sum(await sessions(t1, `expected_user_id=${uid}+`));
  const list = await sessions(l3.json.data.access_token);
  out.list = sum(list);
  const sids = list.json.data.sessions.map((s) => s.id);
  const sid2 = list.json.data.sessions.find((s) => s.user_agent === "UA two").id;
  const rv = (t, target, body) => J("POST", `/api/users/me/sessions/${target}/revoke`, body, A(t));
  out.revokeBadBody = sum(await raw("POST", `/api/users/me/sessions/${sid2}/revoke`, "{", A(t1)));
  out.revokeMismatch = sum(await rv(t1, sid2, { expected_user_id: "x", password: "password123" }));
  out.revokeWrongPw = sum(await rv(t1, sid2, { expected_user_id: uid, password: "nope" }));
  out.revokeOk = sum(await rv(t1, sid2, { expected_user_id: uid, password: "password123" }));
  out.revokeAgain = sum(await rv(t1, sid2, { expected_user_id: uid, password: "password123" }));
  out.revokeUnknown = sum(await rv(t1, "deadbeef", { expected_user_id: uid, password: "password123" }));
  resetAttempts();
  out.revokeOthers = sum(await rv(t1, "others", { expected_user_id: uid, password: "password123" }));
  out.revokedTokenMe = sum(await J("GET", "/api/users/me", undefined, A(l3.json.data.access_token)));
  out.listAfter = sum(await sessions(t1));
  out.sessionRows = q(`SELECT count(*) FILTER (WHERE revoked_at IS NULL), count(*) FROM auth_sessions WHERE user_id='${uid}'`);
  resetAttempts();

  const ce = (body, t = t1) => J("PUT", "/api/users/me/email", body, A(t));
  out.emailBadBody = sum(await raw("PUT", "/api/users/me/email", "[", A(t1)));
  out.emailMismatch = sum(await ce({ expected_user_id: "x", password: "p", new_email: "c@x.io" }));
  out.emailNoPw = sum(await ce({ new_email: "c@x.io" }));
  out.emailBad = sum(await ce({ password: "password123", new_email: "not-an-email" }));
  out.emailEmpty = sum(await ce({ password: "password123", new_email: "  " }));
  out.emailWrongPw = sum(await ce({ password: "nope", new_email: "c@x.io" }));
  out.emailSame = sum(await ce({ password: "password123", new_email: " a@x.io " }));
  resetAttempts();
  out.emailTaken = sum(await ce({ password: "password123", new_email: "b@x.io" }));
  out.emailOk = sum(await ce({ password: "password123", new_email: " C@x.io " }));
  out.emailRow = q(`SELECT email FROM users WHERE id='${uid}'`);
  resetAttempts();
  const limited = [];
  for (let i = 0; i < 6; i++) limited.push(sum(await ce({ password: "nope", new_email: "d@x.io" })));
  out.emailLimited = limited;
  resetAttempts();

  const cp = (body, t = t1) => J("POST", "/api/users/me/password", body, A(t));
  out.pwBadBody = sum(await raw("POST", "/api/users/me/password", "", A(t1)));
  out.pwMismatch = sum(await cp({ expected_user_id: "x", current_password: "a", new_password: "b" }));
  out.pwNoNew = sum(await cp({ current_password: "password123" }));
  out.pwNoCurrent = sum(await cp({ new_password: "password456" }));
  out.pwWeak = sum(await cp({ current_password: "password123", new_password: "short" }));
  out.pwWrong = sum(await cp({ current_password: "nope", new_password: "password456" }));
  resetAttempts();
  out.pwOk = sum(await cp({ current_password: "password123", new_password: "password456" }));
  out.pwOldTokenMe = sum(await J("GET", "/api/users/me", undefined, A(t1)));
  out.pwRows = q(`SELECT token_version, (SELECT count(*) FROM sessions WHERE user_id=u.id), (SELECT count(*) FROM auth_sessions WHERE user_id=u.id AND revoked_at IS NULL), password_hash LIKE '$2a$12$%' FROM users u WHERE id='${uid}'`);
  const l4 = await login("acct", "password456", "UA four");
  out.loginNewPw = sum(l4);
  const t4 = l4.json.data.access_token;

  const fp = (body, n) => raw("POST", "/api/auth/forgot-password", body, { "X-Forwarded-For": `192.0.2.${n}` });
  out.forgotBadBody = sum(await fp("x", 1));
  out.forgotEmpty = sum(await fp(JSON.stringify({ identifier: "  " }), 2));
  const forgot = [];
  for (let i = 0; i < 4; i++) forgot.push(sum(await fp(JSON.stringify({ identifier: "acct" }), 3)));
  out.forgot = forgot;

  const rp = (body, n = 10) => raw("POST", "/api/auth/reset-password", typeof body === "string" ? body : JSON.stringify(body), { "X-Forwarded-For": `192.0.2.${n}` });
  out.resetBadBody = sum(await rp("{"));
  out.resetNoToken = sum(await rp({ new_password: "password789" }));
  out.resetWeak = sum(await rp({ token: "t", new_password: "x" }));
  out.resetUnknown = sum(await rp({ token: "nope", new_password: "password789" }));
  const h = (t) => createHash("sha256").update(t).digest("hex");
  q(`INSERT INTO password_reset_tokens(user_id, token_hash, expires_at) VALUES ('${uid}', '${h("expired-token")}', now() - interval '1 minute')`);
  out.resetExpired = sum(await rp({ token: "expired-token", new_password: "password789" }, 11));
  out.expiredRowLeft = q(`SELECT count(*) FROM password_reset_tokens WHERE token_hash='${h("expired-token")}'`);
  q(`INSERT INTO password_reset_tokens(user_id, token_hash, expires_at) VALUES ('${uid}', '${h("good-token")}', now() + interval '1 hour')`);
  q(`INSERT INTO password_reset_tokens(user_id, token_hash, expires_at) VALUES ('${uid}', '${h("second-token")}', now() + interval '1 hour')`);
  out.resetOk = sum(await rp({ token: "good-token", new_password: "password789" }, 12));
  out.resetReuse = sum(await rp({ token: "second-token", new_password: "password000" }, 13));
  out.resetRows = q(`SELECT token_version, (SELECT count(*) FROM password_reset_tokens WHERE user_id=u.id), (SELECT count(*) FROM sessions WHERE user_id=u.id), (SELECT count(*) FROM auth_sessions WHERE user_id=u.id AND revoked_at IS NULL) FROM users u WHERE id='${uid}'`);
  out.resetOldTokenMe = sum(await J("GET", "/api/users/me", undefined, A(t4)));
  const rl = [];
  for (let i = 0; i < 6; i++) rl.push(sum(await rp({ token: "nope", new_password: "password789" }, 20)));
  out.resetLimited = rl;
  const l5 = await login("acct", "password789", "UA five");
  out.loginAfterReset = sum(l5);
  const t5 = l5.json.data.access_token;

  resetAttempts();
  const st = (qs = `expected_user_id=${uid}`) => J("GET", `/api/users/me/mfa?${qs}`, undefined, A(t5));
  const act = (a, body) => J("POST", `/api/users/me/mfa/${a}`, body, A(t5));
  out.mfaStatusMismatch = sum(await st("expected_user_id="));
  out.mfaStatus0 = sum(await st());
  out.mfaUnknownAction = sum(await act("nope", { expected_user_id: uid }));
  out.mfaUnknownBadBody = sum(await raw("POST", "/api/users/me/mfa/nope", "{", A(t5)));
  out.mfaMismatch = sum(await act("setup", { expected_user_id: "x" }));
  out.mfaSetupWrongPw = sum(await act("setup", { expected_user_id: uid, password: "nope" }));
  out.mfaCancelEmpty = sum(await act("cancel", { expected_user_id: uid }));
  out.mfaCancelUnknown = sum(await act("cancel", { expected_user_id: uid, setup_id: "abc" }));
  const s1 = await act("setup", { expected_user_id: uid, password: "password789" });
  out.mfaSetup = sum(s1);
  out.mfaCancel = sum(await act("cancel", { expected_user_id: uid, setup_id: s1.json.data.setup_id }));
  resetAttempts();
  const s2 = await act("setup", { expected_user_id: uid, password: "password789" });
  const secret = s2.json.data.secret;
  out.mfaConfirmStale = sum(await act("confirm", { expected_user_id: uid, setup_id: s1.json.data.setup_id, code: "000000" }));
  out.mfaConfirmWrong = sum(await act("confirm", { expected_user_id: uid, setup_id: s2.json.data.setup_id, code: "abcdef" }));
  const S = Math.floor(Date.now() / 1000 / 30);
  const c = await act("confirm", { expected_user_id: uid, setup_id: s2.json.data.setup_id, code: totp(secret, S) });
  out.mfaConfirm = sum(c);
  out.mfaLastStep = Number(q(`SELECT last_step FROM account_mfa WHERE user_id='${uid}'`)) - S;
  resetAttempts();
  out.mfaSetupAgain = sum(await act("setup", { expected_user_id: uid, password: "password789" }));
  out.mfaStatus1 = sum(await st());
  out.mfaRegenNoCode = sum(await act("recovery", { expected_user_id: uid, password: "password789" }));
  const rg = await act("recovery", { expected_user_id: uid, password: "password789", code: totp(secret, S + 1) });
  out.mfaRegen = sum(rg);
  out.mfaOldRecovery = sum(await act("disable", { expected_user_id: uid, password: "password789", code: c.json.data.recovery_codes[0] }));
  resetAttempts();
  out.mfaStatus2 = sum(await st());
  out.mfaDisable = sum(await act("disable", { expected_user_id: uid, password: "password789", code: rg.json.data.recovery_codes[3].toUpperCase() }));
  out.mfaRow = q(`SELECT secret IS NULL, pending_secret IS NULL, pending_id IS NULL, pending_expires, last_step, recovery_hashes, recovery_version FROM account_mfa WHERE user_id='${uid}'`);
  out.mfaStatus3 = sum(await st());
  console.log(JSON.stringify(out, null, 1));
} finally { cleanup(); }
