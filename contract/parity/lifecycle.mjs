// Account status, deletion status, disable with reactivation on login, and
// account deletion (anonymization) on a fresh database. Run once per server
// and diff the output.
// Usage: node contract/parity/lifecycle.mjs <server-exe> <port>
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
    else if (k === "checked_at" || k === "last_seen_at") o[k] = v === null ? null : typeof v;
    else if (k === "server_id" || k === "server_name") o[k] = v.replace(/\d+$/, "N");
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
  const reg = (u, n) => J("POST", "/api/auth/register", { username: u, password: "password123", email: `${u}@x.io` }, { "X-Forwarded-For": `203.0.113.${n}` });
  const ru = await reg("life", 1), rv = await reg("owner", 2), rw = await reg("admin", 3), rb = await reg("botmaker", 4);
  const uid = ru.json.data.user.id, vid = rv.json.data.user.id, wid = rw.json.data.user.id, bid = rb.json.data.user.id;
  const A = (t) => ({ Authorization: `Bearer ${t}` });
  let tu = ru.json.data.access_token;
  // 55 servers owned by "owner"; "life" banned in 30, timed out in 25.
  q(`INSERT INTO servers(id,name,owner_id,created_at) SELECT 'srv'||g, 'Server <'||g||'>', '${vid}', now() - g * interval '1 minute' FROM generate_series(1,55) g`);
  q(`INSERT INTO bans(server_id,user_id,reason,created_at,expires_at) SELECT 'srv'||g, '${uid}', CASE WHEN g%3=0 THEN NULL ELSE 'r&'||g END, now() - g * interval '1 hour', CASE WHEN g%2=0 THEN NULL ELSE now() + interval '1 day' END FROM generate_series(1,30) g`);
  q(`INSERT INTO bans(server_id,user_id,reason,created_at,expires_at) VALUES ('srv31','${uid}','old',now()-interval '2 days',now()-interval '1 day')`);
  q(`INSERT INTO member_timeouts(server_id,user_id,expires_at,applied_by,reason,created_at) SELECT 'srv'||g, '${uid}', now() + interval '1 hour', '${vid}', 't'||g, now() - g * interval '90 minutes' FROM generate_series(31,55) g`);
  const st = (t, qs) => J("GET", `/api/users/me/account-status?${qs}`, undefined, A(t));
  out.statusMismatch = sum(await st(tu, "expected_user_id=x"));
  for (const off of ["abc", "-1", "100001", "+5", "%2B5", "05", "-0", "1.5", ""]) out[`statusOffset${off}`] = sum(await st(tu, `expected_user_id=${uid}&offset=${off}`));
  out.status = sum(await st(tu, `expected_user_id=${uid}`));
  out.statusPage2 = sum(await st(tu, `expected_user_id=${uid}&offset=50`));
  q(`UPDATE users SET is_platform_banned=1, platform_ban_reason='spam <x>' WHERE id='${wid}'`);
  out.statusBannedGate = sum(await st(rw.json.data.access_token, `expected_user_id=${wid}`));
  q(`UPDATE users SET is_platform_banned=0 WHERE id='${wid}'`);
  const ds = (t, qs) => J("GET", `/api/users/me/deletion-status?${qs}`, undefined, A(t));
  out.delStatusMismatch = sum(await ds(tu, "expected_user_id="));
  out.delStatusSelf = sum(await ds(tu, `expected_user_id=${uid}`));
  out.delStatusOwner = sum(await ds(rv.json.data.access_token, `expected_user_id=${vid}`));
  out.delStatusOwner2 = sum(await ds(rv.json.data.access_token, `expected_user_id=${vid}&offset=50`));
  out.delStatusBadOffset = sum(await ds(rv.json.data.access_token, `expected_user_id=${vid}&offset=x`));

  const post = (path, t, body) => raw("POST", path, body, A(t));
  const dis = (body) => post("/api/users/me/disable", tu, body);
  const good = (extra = {}) => ({ expected_user_id: uid, password: "password123", confirm: true, ...extra });
  out.disEmpty = sum(await dis(""));
  out.disTrailing = sum(await dis(JSON.stringify(good()) + " x"));
  out.disTwoValues = sum(await dis(JSON.stringify(good()) + "{}"));
  out.disOversize = sum(await dis(JSON.stringify(good({ password: "wrong" })) + " ".repeat(9000)));
  out.disTypeErr = sum(await dis(JSON.stringify(good({ confirm: "yes" }))));
  out.disNoConfirm = sum(await dis(JSON.stringify(good({ confirm: false }))));
  out.disNull = sum(await dis("null"));
  out.disMismatch = sum(await dis(JSON.stringify(good({ expected_user_id: "x" }))));
  out.disNoPw = sum(await dis(JSON.stringify(good({ password: "" }))));
  out.disWrongPw = sum(await dis(JSON.stringify(good({ password: "nope" })) + "\n\t "));
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.disUnknownFieldOk = sum(await dis(JSON.stringify(good({ extra: 1, CONFIRM: true }))));
  out.disMe = sum(await J("GET", "/api/users/me", undefined, A(tu)));
  out.disRows = q(`SELECT u.token_version, u.status, u.last_seen_at IS NOT NULL, l.disabled_at IS NOT NULL, l.version, (SELECT count(*) FROM sessions WHERE user_id=u.id), (SELECT count(*) FROM auth_sessions WHERE user_id=u.id AND revoked_at IS NULL) FROM users u JOIN account_lifecycle l ON l.user_id=u.id WHERE u.id='${uid}'`);
  const login = (u, p, extra = {}, n) => J("POST", "/api/auth/login", { username: u, password: p, ...extra }, { "X-Forwarded-For": `198.51.100.${n}` });
  out.loginDisabled = sum(await login("life", "password123", {}, 1));
  out.loginReactivateWrongPw = sum(await login("life", "nope", { reactivate: true }, 2));
  const re = await login("life", "password123", { reactivate: true }, 3);
  out.loginReactivate = sum(re);
  out.reactivatedTv = re.json?.data?.user?.token_version ?? null;
  tu = re.json.data.access_token;
  out.reMe = sum(await J("GET", "/api/users/me", undefined, A(tu)));
  out.reRows = q(`SELECT u.token_version, u.status, l.disabled_at IS NULL, l.version, (SELECT count(*) FROM sessions WHERE user_id=u.id), (SELECT count(*) FROM auth_sessions WHERE user_id=u.id AND revoked_at IS NULL) FROM users u JOIN account_lifecycle l ON l.user_id=u.id WHERE u.id='${uid}'`);

  const del = (t, body) => post("/api/users/me/delete", t, body);
  const dgood = (id, extra = {}) => ({ expected_user_id: id, password: "password123", confirm: true, confirm_text: "DELETE", ...extra });
  out.delUnknown = sum(await del(tu, JSON.stringify(dgood(uid, { extra: 1 }))));
  out.delFoldedKnown = sum(await del(tu, JSON.stringify({ Expected_User_ID: "x", PASSWORD: "p", confirm: true, Confirm_Text: "DELETE" })));
  out.delBadText = sum(await del(tu, JSON.stringify(dgood(uid, { confirm_text: "delete" }))));
  out.delNoConfirm = sum(await del(tu, JSON.stringify(dgood(uid, { confirm: false }))));
  out.delWrongPw = sum(await del(tu, JSON.stringify(dgood(uid, { password: "nope" }))));
  out.delOwner = sum(await del(rv.json.data.access_token, JSON.stringify(dgood(vid))));
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${wid}'`);
  out.delAdmin = sum(await del(rw.json.data.access_token, JSON.stringify(dgood(wid))));
  q(`UPDATE users SET owner_user_id='${bid}' WHERE id='${wid}'`);
  q(`UPDATE users SET is_platform_admin=0 WHERE id='${wid}'`);
  out.delBots = sum(await del(rb.json.data.access_token, JSON.stringify(dgood(bid))));
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  // personal data the deletion must clear or keep
  q(`UPDATE users SET avatar_url='/uploads/a.png', bio='hi', display_name='Life' WHERE id='${uid}'`);
  q(`INSERT INTO channels(id,name,type,server_id) VALUES ('ch1','music','voice','srv1')`);
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json) VALUES ('ch1','srv1','[ {"requested_by_user_id":"${uid}","requested_by_name":"Life","title":"<a&b>","d":1.50}, {"requested_by_user_id":"${vid}","requested_by_name":"Owner"} ]')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('srv2','${uid}')`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('fr1','${uid}','${vid}','accepted')`);
  out.delOk = sum(await del(tu, JSON.stringify(dgood(uid))));
  out.delRows = q(`SELECT username LIKE 'deleted_%', length(username), display_name, email IS NULL, password_hash, status, avatar_url IS NULL, bio IS NULL, deleted_at IS NOT NULL, token_version, created_at = '1970-01-01 00:00:00+00' FROM users WHERE id='${uid}'`);
  out.delOther = q(`SELECT (SELECT count(*) FROM auth_sessions WHERE user_id='${uid}'), (SELECT count(*) FROM sessions WHERE user_id='${uid}'), (SELECT count(*) FROM server_members WHERE user_id='${uid}'), (SELECT count(*) FROM friendships WHERE user_id='${uid}' OR friend_id='${uid}'), (SELECT count(*) FROM bans WHERE user_id='${uid}'), (SELECT string_agg(file_url, ',') FROM account_asset_cleanup), (SELECT disabled_at IS NOT NULL FROM account_lifecycle WHERE user_id='${uid}')`);
  out.queue = q(`SELECT queue_json FROM music_sessions WHERE channel_id='ch1'`).replaceAll(uid, "UID").replaceAll(vid, "VID");
  out.delMe = sum(await J("GET", "/api/users/me", undefined, A(tu)));
  out.delLogin = sum(await login("life", "password123", {}, 4));
  console.log(JSON.stringify(out, null, 1));
} finally { cleanup(); }
