// The cutover and the way back with the images themselves, as an operator
// does it: the live Go image, the Rust image, the PostgreSQL configuration
// and role of deploy/infra, TLS material through HICHAT_PG_*_PEM and one
// /data volume. rollback.mjs compares far more answers, but on Windows
// binaries, a superuser and a shared directory; this covers what it cannot:
//   planned   Go > Rust > Go, each stopped by `docker stop`, each new server
//             first in maintenance; answers, files, sessions, MFA; files
//             written by one server deleted by the other; a preference only
//             the newer server can remove
//   crash     Rust is killed while clients write; Go takes over and every
//             message Rust acknowledged is there exactly once
//   overlap   the next server is started before the old one is stopped
//   restore   the dump taken before the cutover (deploy/infra/backup.sh's
//             flags) replaces the database and the Go image serves it
//
// Exits 1 on any failure. Creates its own network, volumes and containers
// (hichat-rehearsal-<id>-*) and removes them.
//
// Usage: node contract/parity/rollback-images.mjs <go-image> <rust-image> [owner=root|1000]
//   owner  whose /data is when Rust takes over: root (as on a bucket that
//          only root can write) or 1000 (the volume chowned while Go is down)
import { spawn, spawnSync } from "node:child_process";
import { createHash, createHmac, randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";

const [goImage, rustImage, owner = "root"] = process.argv.slice(2);
if (!goImage || !rustImage) throw new Error("usage: rollback-images.mjs <go-image> <rust-image> [root|1000]");
const images = { go: goImage, rust: rustImage };
const PG_IMAGE = "postgres:18.6-bookworm";
const infra = fileURLToPath(new URL("../../deploy/infra", import.meta.url)).replaceAll("\\", "/");
const id = `hichat-rehearsal-${randomBytes(4).toString("hex")}`;
const net = id, pg = `${id}-pg`, vol = { data: `${id}-data`, tls: `${id}-tls`, pg: `${id}-pgdata` };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const run = (args, { input, env, ok = false } = {}) => {
  const r = spawnSync("docker", args, { input, encoding: "utf8", maxBuffer: 1 << 28, env: { ...process.env, MSYS_NO_PATHCONV: "1", ...env } });
  if (r.status !== 0 && !ok) throw new Error(`docker ${args.slice(0, 4).join(" ")}: ${r.stderr.trim().slice(0, 800)}`);
  return r;
};
const failures = [], report = [];
const check = (ok, text) => { if (!ok) failures.push(text); return ok; };
let n = 0, server = null;
process.on("exit", () => {
  const names = run(["ps", "-aq", "--filter", `name=^${id}-`], { ok: true }).stdout.split("\n").filter(Boolean);
  if (names.length) run(["rm", "-f", ...names], { ok: true });
  for (const v of Object.values(vol)) run(["volume", "rm", v], { ok: true });
  run(["network", "rm", net], { ok: true });
});

// ---- PostgreSQL, as deploy/infra sets it up
run(["network", "create", net]);
for (const v of Object.values(vol)) run(["volume", "create", v]);
run(["run", "--rm", "-v", `${vol.tls}:/tls`, "-w", "/tls", PG_IMAGE, "bash", "-ec", `
openssl req -x509 -newkey rsa:3072 -nodes -sha256 -days 2 -subj /CN=rehearsal-ca -keyout ca.key -out ca.crt
openssl req -newkey rsa:3072 -nodes -subj /CN=hichat-infra -keyout server.key -out server.csr
printf 'subjectAltName=DNS:${pg}\\nextendedKeyUsage=serverAuth\\n' > server.ext
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 2 -sha256 -extfile server.ext -out server.crt
openssl req -newkey rsa:3072 -nodes -subj /CN=hichat_app -keyout client.key -out client.csr
printf 'extendedKeyUsage=clientAuth\\n' > client.ext
openssl x509 -req -in client.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 2 -sha256 -extfile client.ext -out client.crt
chown -R 999:999 .; chmod 700 .; chmod 600 server.key`]);
const pem = (f) => run(["run", "--rm", "-v", `${vol.tls}:/tls:ro`, PG_IMAGE, "cat", `/tls/${f}`]).stdout;
const appPassword = randomBytes(32).toString("hex");
run(["run", "-d", "--name", pg, "--network", net, "-e", "POSTGRES_PASSWORD", "-e", "POSTGRES_DB=hichat", "-v", `${vol.pg}:/var/lib/postgresql`, "-v", `${vol.tls}:/etc/postgresql/tls:ro`,
  "-v", `${infra}/postgresql.conf:/etc/postgresql/postgresql.conf:ro`, "-v", `${infra}/pg_hba.conf:/etc/postgresql/pg_hba.conf:ro`, PG_IMAGE, "postgres", "-c", "config_file=/etc/postgresql/postgresql.conf"], { env: { POSTGRES_PASSWORD: randomBytes(16).toString("hex") } });
const psql = (sql, db = "hichat") => run(["exec", "-i", "-u", "postgres", pg, "psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-d", db], { input: sql }).stdout.trim();
for (let i = 0, good = 0; good < 3; i++) { if (i > 90) throw new Error(run(["logs", "--tail", "30", pg]).stderr); await sleep(1000); good = run(["exec", "-u", "postgres", pg, "psql", "-d", "hichat", "-c", "select 1"], { ok: true }).status === 0 ? good + 1 : 0; }
// configure-role.sh
psql(`CREATE ROLE hichat_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE; ALTER ROLE hichat_app PASSWORD '${appPassword}'; ALTER DATABASE hichat OWNER TO hichat_app; CREATE EXTENSION IF NOT EXISTS pg_trgm;`);

// ---- the servers
const appEnv = { DATABASE_URL: `postgres://hichat_app:${appPassword}@${pg}:5432/hichat?sslmode=verify-full`, HICHAT_PG_CA_PEM: pem("ca.crt"), HICHAT_PG_CERT_PEM: pem("client.crt"), HICHAT_PG_KEY_PEM: pem("client.key"),
  JWT_SECRET: randomBytes(32).toString("hex"), ENCRYPTION_KEY: randomBytes(32).toString("hex"), LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", TRUSTED_PROXIES: "0.0.0.0/0" };
const start = (by, extra = {}) => {
  const name = `${id}-${++n}-${by}`, env = { ...appEnv, ...extra };
  run(["run", "-d", "--name", name, "--network", net, "-p", "127.0.0.1::7860", "-v", `${vol.data}:/data`, ...Object.keys(env).flatMap((k) => ["-e", k]), images[by]], { env });
  // No port when it has already exited; ready() then shows its log.
  const port = run(["port", name, "7860/tcp"], { ok: true }).stdout.split("\n")[0].split(":").pop().trim();
  return { by, name, base: `http://127.0.0.1:${port}` };
};
const isReady = async (s, path = "/api/ready") => { try { return (await fetch(`${s.base}${path}`, { signal: AbortSignal.timeout(2000) })).ok; } catch { return false; } };
const logs = (s) => { const r = run(["logs", s.name], { ok: true }); return r.stdout + r.stderr; };
// In maintenance only /api/health answers 200.
const ready = async (s, path, limit = 60000) => {
  for (const t = Date.now(); !(await isReady(s, path)); await sleep(100)) if (Date.now() - t > limit) throw new Error(`${s.name} not ready\n${logs(s).slice(-2500)}`);
  return s;
};
const stop = (s, maintenance = false) => { run(["stop", "-t", "60", s.name]); const code = run(["inspect", "-f", "{{.State.ExitCode}}", s.name]).stdout.trim(); check(code === "0" || maintenance, `${s.name} stopped with ${code}`); return code; };
const seconds = (t) => Math.round((Date.now() - t) / 100) / 10;

// ---- clients
let ip = 0;
const users = {}, mfa = {}, S = { channels: [], files: {}, last: {} };
const req = async (method, path, { user, body, base = server.base } = {}) => {
  const multipart = body instanceof FormData;
  const r = await fetch(base + path, { method, headers: { ...(user ? { Authorization: `Bearer ${users[user].token}` } : { "X-Forwarded-For": `198.51.100.${++ip % 250}` }), ...(multipart ? {} : { "Content-Type": "application/json" }) }, body: body === undefined ? undefined : multipart ? body : JSON.stringify(body) });
  const text = await r.text(); let json = null; try { json = JSON.parse(text); } catch {}
  return { ok: r.ok, status: r.status, text, data: json?.data, refresh: r.headers.getSetCookie().find((c) => c.startsWith("hichat_refresh="))?.split(";")[0].split("=")[1] };
};
const w = async (user, method, path, body) => {
  const r = await req(method, path, { user, body });
  check(r.ok, `${server.by}: ${method} ${path} -> ${r.status} ${r.text.slice(0, 160)}`);
  return r.data ?? {};
};
const register = async (name) => { const r = await req("POST", "/api/auth/register", { body: { username: name, password: "password123", email: `${name}@x.io` } }); if (!r.ok) throw new Error(`register: ${r.status} ${r.text}`); users[name] = { id: r.data.user.id, token: r.data.access_token, refresh: r.refresh }; };
const b32 = (s) => { let bits = 0, v = 0; const out = []; for (const c of s) { v = (v << 5) | "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(c); bits += 5; if (bits >= 8) { out.push((v >>> (bits - 8)) & 255); bits -= 8; } } return Buffer.from(out); };
const totp = (secret) => { const c = Buffer.alloc(8); c.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000))); const d = createHmac("sha1", b32(secret)).update(c).digest(), o = d[19] & 15; return String((d.readUInt32BE(o) & 0x7fffffff) % 1000000).padStart(6, "0"); };
const file = (content, name) => { const f = new FormData(); f.append("content", content); f.append("files", new Blob([Buffer.from(`${content} ${"x".repeat(5000)}`)], { type: "text/plain" }), name); return f; };
const volumeFiles = () => run(["exec", "-u", "0", server.name, "sh", "-c", "find /data/uploads -type f | wc -l"]).stdout.trim();

async function writes(by) {
  const t = `${by}${n}`;
  await register(`new${t}`);
  const u = `new${t}`, setup = await w(u, "POST", "/api/users/me/mfa/setup", { expected_user_id: users[u].id, password: "password123" });
  mfa[u] = (await w(u, "POST", "/api/users/me/mfa/confirm", { expected_user_id: users[u].id, setup_id: setup.setup_id, code: totp(setup.secret) })).recovery_codes;
  if (!S.main) {
    S.main = (await w("ann", "POST", "/api/servers", { name: "Srv", host_type: "self_hosted", livekit_url: "wss://lk.example", livekit_key: "key", livekit_secret: "secret" })).id;
    const inv = await w("ann", "POST", `/api/servers/${S.main}/invites`, { max_uses: 0, expires_in: 0 });
    await w("bob", "POST", "/api/servers/join", { invite_code: S.invite = inv.code });
    const fr = await w("ann", "POST", "/api/friends/requests", { username: "bob" });
    await w("bob", "POST", `/api/friends/requests/${fr.id}/accept`);
    S.dm = (await w("ann", "POST", "/api/dms", { user_id: users.bob.id })).id;
  }
  const M = `/api/servers/${S.main}`;
  const cat = await w("ann", "POST", `${M}/categories`, { name: `Cat ${t}` });
  const ch = await w("ann", "POST", `${M}/channels`, { name: `text-${t}`, type: "text", category_id: cat.id });
  S.channels.push(ch.id);
  const m = await w("ann", "POST", `${M}/channels/${ch.id}/messages`, { content: `hello <${t}> ğü` });
  await w("bob", "POST", `${M}/channels/${S.channels[0]}/messages`, { content: `answer ${t}` });
  await w("bob", "POST", `${M}/messages/${m.id}/reactions`, { emoji: "👍" });
  await w("ann", "POST", `${M}/channels/${ch.id}/messages`, file(`kept ${t}`, "kept.txt"));
  const gone = await w("ann", "POST", `${M}/channels/${ch.id}/messages`, file(`to be deleted by the next server ${t}`, "gone.txt"));
  await w("ann", "POST", `/api/dms/${S.dm}/messages`, { content: `dm ${t}` });
  // the message with a file that the server before this one wrote
  if (S.gone) {
    const before = Number(volumeFiles());
    await w("ann", "DELETE", `${M}/messages/${S.gone.id}`);
    let left = before; for (let i = 0; i < 50 && left >= before; i++) { await sleep(200); left = Number(volumeFiles()); }
    check(left === before - 1, `${by}: deleting ${S.gone.by}'s message left ${left} of ${before} files`);
    report.push({ [`${by} deletes a file of ${S.gone.by}`]: left === before - 1 });
  }
  S.gone = { id: gone.id, by };
}
const settle = (text) => text.replace(/"(status|user_status)":"(online|offline)"/g, '"$1":"<presence>"').replace(/"last_seen_at":(null|"[^"]*"),?/g, "");
async function snapshot(missing = 0) {
  const out = {}, M = `/api/servers/${S.main}`, links = new Set();
  const paths = [...["ann", "bob"].flatMap((u) => ["/api/users/me", "/api/users/me/preferences", "/api/servers", "/api/dms", "/api/friends", M, `${M}/channels`, `${M}/categories`, `${M}/members`, `${M}/roles`, `${M}/channels/unread`, ...S.channels.map((c) => `${M}/channels/${c}/messages`), `/api/dms/${S.dm}/messages`].map((p) => [u, p])), ["ann", `${M}/audit`], ["ann", `${M}/livekit`], ["ann", `${M}/invites`]];
  for (const [user, p] of paths) {
    const r = await req("GET", p, { user });
    check(r.status === 200, `${server.by}: GET ${p} -> ${r.status}`);
    out[`${user} ${p}`] = settle(r.text);
    for (const [link] of r.text.matchAll(/\/api\/uploads\/[^"\\?]+/g)) links.add(`${user} ${link}`);
  }
  let good = 0;
  for (const l of links) { const [user, url] = l.split(" "); const r = await fetch(server.base + url, { headers: { Authorization: `Bearer ${users[user].token}` } }); if (r.ok) good++; else if (--missing < 0) check(false, `${server.by}: ${url} -> ${r.status}`); out[`file ${user} ${url.split("?")[0]}`] = `${r.status} ${createHash("sha256").update(Buffer.from(await r.arrayBuffer())).digest("hex")}`; }
  check(good > 0, `${server.by} served no file`);
  out.filesServed = String(good);
  return out;
}
const same = (what, a, b) => {
  const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])], differ = keys.filter((k) => a[k] !== b[k]);
  for (const k of differ) { const [x, y] = [a[k] ?? "<none>", b[k] ?? "<none>"]; let d = 0; while (d < x.length && x[d] === y[d]) d++; failures.push(`${what}: ${k}\n  before …${x.slice(Math.max(0, d - 60), d + 160)}\n  after  …${y.slice(Math.max(0, d - 60), d + 160)}`); }
  return { answersCompared: keys.length, different: differ.length, filesServed: Number(b.filesServed) };
};
const signIns = async (what) => {
  let sessions = 0, mfaLogins = 0;
  for (const [name, u] of Object.entries(users)) {
    const me = await req("GET", "/api/users/me", { user: name }), r = await req("POST", "/api/auth/refresh", { body: { refresh_token: u.refresh } });
    if (check(me.ok && r.ok, `${what}: session of ${name}: ${me.status}, refresh ${r.status}`)) { sessions++; u.token = r.data.access_token; u.refresh = r.refresh; }
  }
  // The newest two: an account has five attempts in five minutes, and the count is in the database.
  for (const [name, codes] of Object.entries(mfa).slice(-2)) {
    const none = await req("POST", "/api/auth/login", { body: { username: name, password: "password123" } }), r = await req("POST", "/api/auth/login", { body: { username: name, password: "password123", mfa_code: codes.pop() } });
    if (check(!none.ok && r.ok, `${what}: MFA of ${name}: ${none.status}, ${r.status}`)) mfaLogins++;
  }
  return { sessions, mfaLogins };
};
const uid = () => run(["exec", server.name, "sh", "-c", "awk '/^Uid/{print $2}' /proc/1/status"]).stdout.trim();
const takeOver = async (by, between = () => {}) => {
  const before = await snapshot(), from = server, t = Date.now();
  stop(from); const stopped = seconds(t);
  between();
  const closed = await ready(start(by, { HICHAT_MAINTENANCE: "1" }), "/api/health"); const inMaintenance = seconds(t);
  const r = await req("GET", "/api/servers", { user: "ann", base: closed.base });
  check(r.status === 503, `${by} in maintenance answers ${r.status}`);
  const maintenanceExit = stop(closed, true), maintenanceStopped = seconds(t);
  server = await ready(start(by)); const open = seconds(t);
  const result = same(`${from.by} > ${by}`, before, await snapshot());
  report.push({ takeover: `${from.by} > ${by}`, seconds: { stopped, inMaintenance, maintenanceStopped, open }, maintenanceExit, uid: uid(), startLine: logs(server).match(/hichat-start: .*/)?.[0], ...result, ...(await signIns(`${from.by} > ${by}`)) });
};

// ---- planned
const M = () => `/api/servers/${S.main}`;
server = await ready(start("go"));
for (const u of ["ann", "bob"]) await register(u);
await writes("go");
await w("ann", "PATCH", "/api/users/me/preferences", { data: { privacy: { serverDMDefault: false, serverDMOverrides: { [S.main]: true, other: true } } } });
const atBackup = await snapshot(), backupUsers = structuredClone(users), backupChannels = [...S.channels];
const t0 = Date.now();
run(["exec", "-u", "postgres", pg, "sh", "-c", "pg_dump --format=custom --no-owner --no-acl hichat > /tmp/before.dump && test -s /tmp/before.dump"]);
report.push({ backupSeconds: seconds(t0) });
const chown = () => { if (owner === "1000") run(["run", "--rm", "--user", "0", "-v", `${vol.data}:/data`, "--entrypoint", "chown", images.rust, "-R", "1000:1000", "/data"]); };
await takeOver("rust", chown);
await writes("rust");
await w("ann", "PATCH", "/api/users/me/preferences", { data: { privacy: { serverDMOverrides: { [S.main]: null } } } });
const deletedByGo = S.gone.id, livingOfRust = psql(`SELECT id FROM messages WHERE content LIKE 'hello <rust%'`).split("\n");
await takeOver("go");
await writes("go");
await w("ann", "PATCH", "/api/users/me/preferences", { data: { privacy: { serverDMOverrides: { third: false } } } });
const privacy = (await req("GET", "/api/users/me/preferences", { user: "ann" })).data?.data?.privacy;
check(JSON.stringify(Object.entries(privacy?.serverDMOverrides ?? {}).sort()) === '[["other",true],["third",false]]', `Go after a removed preference: ${JSON.stringify(privacy)}`);
// Clients drop their stored text of every message named here. A Go older than
// this lookup must refuse it; a newer one must name the deleted message and
// none that Rust wrote and that still lives.
const lookup = async (ids) => { const r = await req("POST", "/api/messages/deleted", { user: "ann", body: { message_ids: ids } }); return { status: r.status, deleted: r.data?.deleted_message_ids }; };
const asked = await lookup([deletedByGo, ...livingOfRust]);
check(livingOfRust.length > 0 && livingOfRust[0] !== "" && (asked.status === 404 || JSON.stringify(asked.deleted) === JSON.stringify([deletedByGo])), `Go answers the deleted-message lookup with ${JSON.stringify(asked)}`);
report.push({ deletedMessageLookup: { status: asked.status, asked: 1 + livingOfRust.length, namedDeleted: asked.deleted?.length ?? null } });

// ---- crash: Rust killed under load, Go straight after it
await takeOver("rust");
// Many writers, because one account may send only so much; the kill runs
// beside them (spawnSync would stop them first).
const writers = Array.from({ length: 24 }, (_, i) => `writer${i}`);
for (const u of writers) { await register(u); await w(u, "POST", "/api/servers/join", { invite_code: S.invite }); }
const acked = [], failed = []; let writing = true, attempts = 0, refused = 0, lastAck = 0;
const clients = Promise.all(writers.map(async (user, k) => {
  for (let i = 0; writing; i++) {
    const content = `crash ${user}-${i}`, began = performance.now(); attempts++;
    try {
      const r = await req("POST", `${M()}/channels/${S.channels[k % S.channels.length]}/messages`, { user, body: { content } });
      if (r.ok) { acked.push([r.data.id, content]); lastAck = performance.now(); } else refused++;
    } catch { failed.push([began, content]); return; }
    await sleep(30);
  }
}));
await sleep(300);
const tk = Date.now(), killing = performance.now(), victim = server.name;
const killed = await new Promise((r) => spawn("docker", ["kill", victim], { stdio: "ignore" }).on("exit", r)), killMs = performance.now() - killing;
writing = false; await clients;
check(killed === 0 && run(["inspect", "-f", "{{.State.ExitCode}}", victim]).stdout.trim() === "137", "crash: Rust was not killed");
server = await ready(start("go")); const goReadySeconds = seconds(tk);
const stored = new Map(psql("SELECT id || '|' || content FROM messages WHERE content LIKE 'crash %'").split("\n").map((l) => l.split("|")));
// Sent before the last acknowledgement and never answered: with the server when it died.
const cutOff = failed.filter(([began]) => began < lastAck).map(([, c]) => c), contents = new Set(stored.values());
check(cutOff.length > 0, "crash: no request was cut off, so the kill met an idle server");
report.push({ crash: { attempts, acknowledged: acked.length, refused, cutOff: cutOff.length, cutOffButStored: cutOff.filter((c) => contents.has(c)).length, lastAckAfterKillStartedMs: Math.round(lastAck - killing), killMs: Math.round(killMs), goReadySeconds } });
check(acked.length > 0 && acked.every(([i, c]) => stored.get(i) === c), `crash: ${acked.filter(([i]) => !stored.has(i)).length} acknowledged messages lost`);
check(new Set(stored.values()).size === stored.size, "crash: a message is stored twice");
for (const u of writers) delete users[u];
await signIns("after the crash");
await writes("go");

// ---- overlap: started before the old one is stopped
for (const by of ["rust", "go"]) {
  const old = server, next = start(by);
  await sleep(8000);
  check(!(await isReady(next)) && (await isReady(old)), `overlap: ${by} did not wait for ${old.by}`);
  const t = Date.now(); stop(old); const stopped = seconds(t);
  server = await ready(next);
  report.push({ overlap: `${old.by} > ${by}`, stoppedSeconds: stopped, readySeconds: seconds(t) });
  await w("ann", "POST", `${M()}/channels/${S.channels[0]}/messages`, { content: `after overlap ${by}` });
}

// ---- restore: the database of before the cutover, the files of now
stop(server);
const dbs = async (restoreFlags, createFlags) => {
  const t = Date.now();
  run(["exec", "-u", "postgres", pg, "createdb", ...createFlags, "hichat_restored"]);
  run(["exec", "-u", "postgres", pg, "pg_restore", "--exit-on-error", "--single-transaction", "--no-owner", "--no-acl", ...restoreFlags, "-d", "hichat_restored", "/tmp/before.dump"]);
  // pg_hba.conf lets the application into the database named hichat only.
  psql("ALTER DATABASE hichat RENAME TO hichat_set_aside; ALTER DATABASE hichat_restored RENAME TO hichat;", "postgres");
  return seconds(t);
};
// as restore-test.sh does it: everything belongs to postgres
await dbs([], []);
const wrong = start("go"); let served = false;
for (let i = 0; i < 100 && !(served = await isReady(wrong)); i++) await sleep(200);
report.push({ restoredAsPostgres: { goServes: served, says: served ? "" : (logs(wrong).match(/permission denied[^"\n]*/)?.[0] ?? logs(wrong).slice(-300)) } });
run(["rm", "-f", wrong.name]);
psql("DROP DATABASE hichat WITH (FORCE); ALTER DATABASE hichat_set_aside RENAME TO hichat;", "postgres");
const restoreSeconds = await dbs(["--role=hichat_app"], ["-O", "hichat_app"]);
Object.assign(users, backupUsers); for (const k of Object.keys(users)) if (!(k in backupUsers)) delete users[k];
S.channels = backupChannels;
server = await ready(start("go"));
const restored = await snapshot(2);
const lostFiles = Object.keys(atBackup).filter((k) => k.startsWith("file ") && atBackup[k] !== restored[k]);
for (const o of [atBackup, restored]) for (const k of [...lostFiles, "filesServed"]) delete o[k];
const { answersCompared, different } = same("restore", atBackup, restored);
check(lostFiles.length === 2, `restore: ${lostFiles.length} file links differ, expected the one deleted file for two readers`);
const oldRefresh = await req("POST", "/api/auth/refresh", { body: { refresh_token: users.ann.refresh } });
S.gone = null; for (const k of Object.keys(mfa)) delete mfa[k];
// Written after the backup, so the restored database does not know it.
const unknown = await lookup(livingOfRust);
report.push({ lookupOnRestoredDatabase: { status: unknown.status, asked: livingOfRust.length, namedDeleted: unknown.deleted?.length ?? null } });
await register("afterrestore");
await w("ann", "POST", `${M()}/channels/${S.channels[0]}/messages`, { content: "after the restore" });
report.push({ restore: { seconds: restoreSeconds, answersCompared, different, messagesWhoseFileIsGone: lostFiles.length / 2, refreshTokenOfTheBackup: oldRefresh.status } });
stop(server);
console.log(JSON.stringify({ goImage, rustImage, owner, report, failures }, null, 1));
process.exit(failures.length ? 1 : 0);
