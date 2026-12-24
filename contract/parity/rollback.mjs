// The cutover and the way back, on ONE database and ONE data directory: Go
// serves and writes, stops, Rust takes over and writes, stops, and Go takes
// over again. Before each stop every read below is recorded from the server
// that wrote the state; its successor must give the same answers, accept
// the sessions and refresh tokens of its predecessors, and go on writing.
// Each new server first runs with HICHAT_MAINTENANCE=1, as the cutover does.
//
// Exits 1 on any difference, on a write that is refused and on a schema that
// changed. Prints what was covered.
//
// Usage: node contract/parity/rollback.mjs <go-exe> <rust-exe> <port> [order=go,rust,go]
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs),
// and rustc on first use (ctrlrun.mjs).
import { spawnSync } from "node:child_process";
import { createHash, createHmac } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { deflateSync } from "node:zlib";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";

const [goExe, rsExe, port, orderArg] = process.argv.slice(2);
if (!goExe || !rsExe || !port) throw new Error("usage: rollback.mjs <go-exe> <rust-exe> <port> [order]");
const exes = { go: goExe, rust: rsExe };
const order = (orderArg ?? "go,rust,go").split(",");
const h = await open(exes[order[0]], port, { wrap: ctrlrun() });
const { q, call, users } = h;
const failures = [];
const check = (ok, text) => { if (!ok) failures.push(text); return ok; };

// ---- bodies
const crc = (b) => { let c = ~0; for (const x of b) { c ^= x; for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1; } return ~c >>> 0; };
const chunk = (type, data) => { const t = Buffer.concat([Buffer.from(type), data]); const len = Buffer.alloc(4), sum = Buffer.alloc(4); len.writeUInt32BE(data.length); sum.writeUInt32BE(crc(t)); return Buffer.concat([len, t, sum]); };
const png = (n, shade) => { const head = Buffer.alloc(13); head.writeUInt32BE(n, 0); head.writeUInt32BE(n, 4); head.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", head), chunk("IDAT", deflateSync(Buffer.alloc(n * (n * 3 + 1)).map((_, i) => (i % (n * 3 + 1) ? shade : 0)))), chunk("IEND", Buffer.alloc(0))]); };
const form = (fields, name, file, type) => { const f = new FormData(); for (const [k, v] of Object.entries(fields)) f.append(k, v); if (name) f.append(name, new Blob([file.data], { type }), file.name); return f; };
const b32 = (s) => { let bits = 0, value = 0; const out = []; for (const ch of s) { value = (value << 5) | "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(ch); bits += 5; if (bits >= 8) { out.push((value >>> (bits - 8)) & 255); bits -= 8; } } return Buffer.from(out); };
const totp = (secret) => { const c = Buffer.alloc(8); c.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000))); const d = createHmac("sha1", b32(secret)).update(c).digest(); const o = d[19] & 15; return String((d.readUInt32BE(o) & 0x7fffffff) % 1000000).padStart(6, "0"); };

// ---- sessions: every login of every phase, never logged out
const sessions = []; // { by, user, token, refresh }
let ip = 0;
const post = async (path, body, headers = {}) => {
  const r = await fetch(h.base + path, { method: "POST", headers: { "Content-Type": "application/json", "X-Forwarded-For": `198.51.100.${++ip % 250}`, ...headers }, body: JSON.stringify(body) });
  const cookie = r.headers.getSetCookie().find((x) => x.startsWith("hichat_refresh="));
  return { status: r.status, json: await r.json().catch(() => null), refresh: cookie?.split(";")[0].split("=")[1] };
};
const signedIn = (by, user, r) => { const s = { by, user, token: r.json.data.access_token, refresh: r.refresh }; sessions.push(s); users[user] = { id: r.json.data.user?.id ?? users[user].id, token: s.token }; };

let writes = 0, phase = "";
// A write that must succeed.
const w = async (user, method, path, body) => {
  const multipart = body instanceof FormData;
  const r = await fetch(h.base + path, { method, headers: { Authorization: `Bearer ${users[user].token}`, ...(multipart ? {} : { "Content-Type": "application/json" }) }, body: body === undefined ? undefined : multipart ? body : JSON.stringify(body) });
  const text = await r.text(); writes++;
  let json = null; try { json = JSON.parse(text); } catch {}
  check(r.ok, `${phase}: ${method} ${path} -> ${r.status} ${text.slice(0, 160)}`);
  return json?.data ?? {};
};

const LATER = new Date(Date.now() + 30 * 86400000).toISOString().replace(/\.\d+/, "");
const SEND = 32; // send messages (server/models/role.go)
const S = {}; // ids the reads need
const NAMES = ["ann", "bob", "cat"];
const mfa = {};
async function writeAll(by, n) {
  phase = `${n}-${by} writes`;
  const t = `${n}${by}`, B = "/api/servers";
  // identity: a new account, a password change, MFA set up on it
  const fresh = `new${t}`;
  signedIn(by, fresh, await post("/api/auth/register", { username: fresh, password: "password123", email: `${fresh}@x.io` }));
  await w(fresh, "POST", "/api/users/me/password", { current_password: "password123", new_password: "password456" });
  signedIn(by, fresh, await post("/api/auth/login", { username: fresh, password: "password456" }));
  const setup = await w(fresh, "POST", "/api/users/me/mfa/setup", { expected_user_id: users[fresh].id, password: "password456" });
  const confirm = await w(fresh, "POST", "/api/users/me/mfa/confirm", { expected_user_id: users[fresh].id, setup_id: setup.setup_id, code: totp(setup.secret) });
  mfa[fresh] = { by, secret: setup.secret, codes: confirm.recovery_codes };
  // profile, settings, files
  await w("ann", "PATCH", "/api/users/me/profile", { display_name: `Ann <${t}> ğü` });
  await w("ann", "PATCH", "/api/users/me/preferences", { data: { privacy: { shareGameActivity: n % 2 === 0 } } });
  await w("ann", "PUT", "/api/users/me/profile-showcase", { expected_version: n - 1, showcase: { theme: { primary: "#AABBCC", secondary: "" }, watching: `<b>${t}</b>`, widgets: [], links: [] } });
  await w("ann", "PUT", `/api/users/${users.bob.id}/note`, { note: `note ${t}` });
  await w("ann", "POST", "/api/users/me/avatar", form({}, "file", { name: "a.png", data: png(64, 40 + n) }, "image/png"));
  await w("bob", "PUT", "/api/e2ee/key-backup", { version: n, algorithm: "aes", encrypted_data: `<${t}>`, nonce: "n", salt: "s" });
  await w("bob", "POST", "/api/devices", { device_id: `d${t}`, identity_key: "ik", signed_prekey: "sp", signed_prekey_signature: "sg", one_time_prekeys: [{ prekey_id: 1, public_key: "p1" }, { prekey_id: 2, public_key: "p2" }] });
  // friends
  signedIn(by, `pal${t}`, await post("/api/auth/register", { username: `pal${t}`, password: "password123", email: `pal${t}@x.io` }));
  const fr = await w(`pal${t}`, "POST", "/api/friends/requests", { username: "ann" });
  await w("ann", "POST", `/api/friends/requests/${fr.id}/accept`);
  // a server of its own (its LiveKit keys are stored encrypted) and writes to the first one
  const own = await w("ann", "POST", B, { name: `Srv ${t}`, host_type: "self_hosted", livekit_url: "wss://lk.example", livekit_key: "key", livekit_secret: `secret-${t}` });
  S.servers.push(own.id);
  if (!S.main) {
    S.main = own.id;
    const inv = await w("ann", "POST", `${B}/${S.main}/invites`, { max_uses: 0, expires_in: 0 });
    for (const u of ["bob", "cat"]) await w(u, "POST", `${B}/join`, { invite_code: inv.code });
  }
  const M = `${B}/${S.main}`;
  await w("ann", "POST", `${M}/invites`, { max_uses: 5, expires_in: 3600 });
  const cat = await w("ann", "POST", `${M}/categories`, { name: `Cat ${t}` });
  const ch = await w("ann", "POST", `${M}/channels`, { name: `text-${t}`, type: "text", category_id: cat.id });
  S.channels.push(ch.id);
  const role = await w("ann", "POST", `${M}/roles`, { name: `Role ${t}`, color: "#aabbcc", permissions: 1 });
  await w("ann", "PATCH", `${M}/members/${users.bob.id}/roles`, { role_ids: [role.id] });
  await w("ann", "PUT", `${M}/channels/${ch.id}/permissions/${role.id}`, { allow: SEND, deny: 0 });
  await w("ann", "PATCH", `${M}/members/${users.bob.id}/nickname`, { nickname: `nick ${t}` });
  await w("ann", "POST", `${M}/emojis`, form({ display_name: `emo${n}` }, "file", { name: "e.png", data: png(32, 90 + n) }, "image/png"));
  const event = await w("ann", "POST", `${M}/events`, { name: `Event ${t}`, description: "d", starts_at: LATER });
  // messages: in the new channel and in the first one, whose earlier ones another server wrote
  const first = S.channels[0];
  for (const c of new Set([first, ch.id])) {
    const m1 = await w("ann", "POST", `${M}/channels/${c}/messages`, { content: `hello <${t}> & ğ <@${users.bob.id}> <@&${role.id}>` });
    const m2 = await w("bob", "POST", `${M}/channels/${c}/messages`, { content: `answer ${t}`, reply_to_id: m1.id });
    await w("bob", "PATCH", `${M}/messages/${m2.id}`, { content: `answer ${t} edited` });
    await w("cat", "POST", `${M}/messages/${m1.id}/reactions`, { emoji: "👍" });
    await w("ann", "POST", `${M}/channels/${c}/messages/${m1.id}/pin`);
    await w("cat", "POST", "/api/users/me/saved", { message_id: m1.id, note: t });
    await w("cat", "POST", "/api/users/me/reminders", { source_kind: "channel", server_id: S.main, channel_id: c, message_id: m2.id, due_at: LATER });
    const gone = await w("ann", "POST", `${M}/channels/${c}/messages`, { content: "to delete" });
    await w("ann", "DELETE", `${M}/messages/${gone.id}`);
    if (S.last) await w("cat", "POST", `${M}/messages/${S.last}/reactions`, { emoji: "🎉" });
    S.last = m1.id;
    if (c === first) S.lastInFirst = m1.id;
    if (c === ch.id) { const th = await w("ann", "POST", `${M}/channels/${c}/threads`, { name: `Thread ${t}`, message_id: m1.id }); S.threads.push(th.id); }
  }
  await w("ann", "POST", `${M}/channels/${ch.id}/messages`, form({ content: `file ${t}` }, "files", { name: "notes.txt", data: Buffer.from(`text ${t}`) }, "text/plain"));
  await w("bob", "POST", `${M}/channels/${first}/read`, { message_id: S.lastInFirst });
  // direct and group messages
  if (!S.dm) {
    S.dm = (await w("ann", "POST", "/api/dms", { user_id: users.bob.id })).id;
    for (const u of ["bob", "cat"]) { const r = await w("ann", "POST", "/api/friends/requests", { username: u }); await w(u, "POST", `/api/friends/requests/${r.id}/accept`); }
    S.group = (await w("ann", "POST", "/api/group-dms", { name: "Team & co", user_ids: [users.bob.id, users.cat.id] })).id;
  }
  const d1 = await w("ann", "POST", `/api/dms/${S.dm}/messages`, { content: `dm ${t}` });
  const d2 = await w("bob", "POST", `/api/dms/${S.dm}/messages`, { content: `dm answer ${t}`, reply_to_id: d1.id });
  await w("ann", "POST", `/api/dms/messages/${d2.id}/reactions`, { emoji: "❤️" });
  await w("ann", "POST", `/api/dms/messages/${d1.id}/pin`);
  await w("ann", "PATCH", `/api/group-dms/${S.group}`, { name: `Team ${t}` });
  // group messages are always encrypted; the server only keeps them
  const epoch = (await call("GET", `/api/group-dms/${S.group}`, undefined, h.as("bob"))).json?.data?.key_epoch;
  const g1 = await w("bob", "POST", `/api/group-dms/${S.group}/messages`, { ciphertext: `<c ${t}>`, sender_device_id: `d${t}`, e2ee_metadata: "{}", key_epoch: epoch });
  await w("cat", "POST", `/api/group-dms/${S.group}/messages/${g1.id}/reactions`, { emoji: "👍" });
  await w("ann", "POST", `/api/group-dms/${S.group}/messages/${g1.id}/pin`);
  // moderation and personal settings
  const pal = `pal${t}`, inv = await w("ann", "POST", `${M}/invites`, { max_uses: 1, expires_in: 0 });
  await w(pal, "POST", `${B}/join`, { invite_code: inv.code });
  await w(pal, "POST", `${M}/mute`, { duration: "forever" });
  await w(pal, "POST", `${M}/channels/${ch.id}/mute`, { duration: "forever" });
  await w("cat", "PUT", `${M}/events/${event.id}/rsvp`, { interested: true });
  await w("ann", "POST", `${M}/members/${users[pal].id}/ban`, { reason: `ban ${t}`, duration_seconds: 86400 });
  await w("cat", "POST", `/api/users/${users[pal].id}/block`);
  await w("cat", "POST", `/api/users/${users[pal].id}/report`, { reason: "spam", description: `a report of phase ${t}` });
  await w("ann", "POST", `${M}/stickers`, form({ display_name: `Sticker ${n}`, tags: "a,b" }, "file", { name: "s.png", data: png(320, 60 + n) }, "image/png"));
  await w("ann", "POST", "/api/feedback", { type: "bug", subject: `subject ${t}`, content: "content of the report" });
  const bot = await w("ann", "POST", "/api/bots", { username: `bot${n}x`, display_name: `Bot ${t}` });
  check(!!(bot.token ?? bot.bot), `${phase}: bot without a token`);
  // an export: a job that a worker of this server finishes
  const job = await w(fresh, "POST", "/api/users/me/data-exports");
  S.exports.push({ user: fresh, id: job.id });
  for (let i = 0; ; i++) {
    const st = (await call("GET", `/api/users/me/data-exports/${job.id}`, undefined, h.as(fresh))).json?.data?.status;
    if (st === "ready") break;
    if (i > 80 || st === "failed") { check(false, `${phase}: export ${st}`); break; }
    await new Promise((r) => setTimeout(r, 500));
  }
}

// ---- the reads
const files = () => { const out = []; const walk = (d) => { for (const e of readdirSync(d, { withFileTypes: true })) { const p = join(d, e.name); if (e.isDirectory()) walk(p); else out.push(p); } }; walk(join(h.runDir, "data")); return out.sort(); };
const sha = (b) => createHash("sha256").update(b).digest("hex").slice(0, 16);
const reads = () => {
  const M = `/api/servers/${S.main}`, out = [];
  const add = (u, ...paths) => { for (const p of paths) out.push([u, p]); };
  for (const u of NAMES) add(u, "/api/users/me", `/api/users/me/account-status?expected_user_id=${users[u].id}`, `/api/users/me/deletion-status?expected_user_id=${users[u].id}`, `/api/users/me/mfa?expected_user_id=${users[u].id}`, "/api/users/me/preferences", "/api/users/me/profile-showcase", "/api/users/me/notifications", "/api/users/me/notifications/count",
    "/api/users/me/reminders", "/api/users/me/saved", "/api/users/me/saved/ids", "/api/users/me/spam", "/api/users/me/emojis", "/api/users/me/cosmetics", "/api/servers", "/api/servers/mutes", "/api/channels/mutes", "/api/dms", "/api/dms/settings", "/api/group-dms", "/api/users/blocked",
    "/api/friends", "/api/friends/requests", "/api/devices", "/api/e2ee/key-backup", "/api/feedback", "/api/bots", "/api/application-manifests", `/api/users/${users.ann.id}/profile`, `/api/users/${users.ann.id}/profile-showcase`, `/api/users/${users.bob.id}/note`, `/api/users/${users.bob.id}/devices`, `/api/users/${users.bob.id}/badges`,
    M, `${M}/livekit`, `${M}/audit`, `${M}/events`, `${M}/channels`, `${M}/categories`, `${M}/channels/unread`, `${M}/members`, `${M}/members/${users.bob.id}`, `${M}/bans`, `${M}/roles`, `${M}/invites`, `${M}/search?q=hello`, `${M}/emojis`, `${M}/stickers`, `${M}/entrance-settings`, `${M}/soundboard/sounds`);
  for (const c of S.channels) for (const u of NAMES) add(u, `${M}/channels/${c}/messages`, `${M}/channels/${c}/pins`, `${M}/channels/${c}/threads`, `${M}/channels/${c}/permissions`, `${M}/channels/${c}/message-events?after_sequence=0`);
  for (const s of S.servers) add("ann", `/api/servers/${s}`, `/api/servers/${s}/channels`, `/api/servers/${s}/livekit`, `/api/servers/${s}/audit`);
  for (const t of S.threads) add("bob", `${M}/threads/${t}`);
  add("ann", `/api/dms/${S.dm}/messages`, `/api/dms/${S.dm}/pinned`, `/api/dms/${S.dm}/events?after=0`, `/api/dms/${S.dm}/search?q=dm`, `/api/group-dms/${S.group}`, `/api/group-dms/${S.group}/messages`);
  for (const e of S.exports) add(e.user, `/api/users/me/data-exports/${e.id}`);
  return out;
};
// Signed links (?exp=…&sig=…) carry the time they were made. They are
// fetched below instead.
const links = new Map();
// Presence starts over with each server, an error's correlation id is new,
// and `checked_at` is the clock.
const settle = (user, text) => text.replace(/"(status|user_status)":"(online|offline)"/g, '"$1":"<presence>"').replace(/"last_seen_at":(null|"[^"]*"),?/g, "")
  .replace(/"checked_at":\d+/g, '"checked_at":<now>').replace(/"correlation_id":"[^"]*"/g, '"correlation_id":"<id>"').replace(/\/api\/uploads\/[^"\\?]+\?[^"\\]*/g, (m) => { const url = m.replaceAll("\\u0026", "&"); links.set(url.split("?")[0], { user, url }); return `${m.split("?")[0]}?<signed>`; });
async function snapshot() {
  const out = {};
  for (const [user, path] of reads()) {
    const r = await call("GET", path, undefined, h.as(user));
    out[`${user} ${path}`] = `${r.status} ${settle(user, r.text)}`;
  }
  for (const [path, { user, url }] of [...links].sort()) {
    const r = await fetch(h.base + url, { headers: h.as(user) });
    out[`file ${path}`] = `${r.status} ${r.headers.get("content-type")} ${sha(Buffer.from(await r.arrayBuffer()))}`;
  }
  for (const e of S.exports) {
    const r = await fetch(`${h.base}/api/users/me/data-exports/${e.id}/download`, { headers: h.as(e.user) });
    out[`export ${e.id}`] = `${r.status} ${r.headers.get("content-type")} ${sha(Buffer.from(await r.arrayBuffer()))}`;
  }
  out.dataFiles = files().map((f) => `${relative(h.runDir, f).replaceAll("\\", "/")} ${sha(readFileSync(f))}`).join("\n");
  return out;
}
// (without the samples a server takes of its LiveKit instances by itself)
const rows = () => h.tables().replace(/livekit_metrics_history=\d+,?/, "");
const schema = () => {
  const r = spawnSync("docker", ["exec", process.env.HICHAT_E2E_PG_CONTAINER, "pg_dump", "-U", "hichat_e2e", "--schema-only", q("SELECT current_database()")], { encoding: "utf8", maxBuffer: 1 << 26 });
  if (r.status !== 0) throw new Error(r.stderr);
  return r.stdout.replace(/^\\(un)?restrict .*$/gm, "");
};
const stopGracefully = async () => {
  const p = h.proc();
  const exited = new Promise((r) => p.on("exit", (code) => r(code)));
  p.stdin.write("break\n");
  return Promise.race([exited, new Promise((r) => setTimeout(() => r("still running after 40 s"), 40000))]);
};

// ---- the run
Object.assign(S, { servers: [], channels: [], threads: [], exports: [] });
phase = "setup";
for (const u of NAMES) signedIn(order[0], u, await post("/api/auth/register", { username: u, password: "password123", email: `${u}@x.io` }));
const report = [];
let shape = schema();
for (let i = 0; i < order.length; i++) {
  const by = order[i];
  if (i > 0) {
    const before = await snapshot(), rowsBefore = rows();
    const exit = await stopGracefully();
    check(exit === 0, `${order[i - 1]} stopped with ${exit}`);
    const at = Date.now();
    phase = `${i + 1}-${by} takes over`;
    await h.restart({ HICHAT_MAINTENANCE: "1" }, exes[by]);
    const up = Date.now() - at;
    const closed = await call("GET", "/api/servers", undefined, h.as("ann"));
    check(closed.status === 503, `${phase}: ${closed.status} during maintenance`);
    await h.restart(); // ends the maintenance run
    const after = await snapshot(), rowsAfter = rows();
    const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])];
    const differ = keys.filter((k) => before[k] !== after[k]);
    for (const k of differ) {
      const [a, b] = [before[k] ?? "<none>", after[k] ?? "<none>"];
      let d = 0; while (d < a.length && a[d] === b[d]) d++;
      failures.push(`${phase}: ${k}\n   before …${a.slice(Math.max(0, d - 80), d + 200)}\n   after  …${b.slice(Math.max(0, d - 80), d + 200)}`);
    }
    const refused = Object.entries(after).filter(([, v]) => !/^(2|403)/.test(v)).map(([k, v]) => `${k} ${v.slice(0, 3)}`).filter((x) => !x.startsWith("dataFiles"));
    const [ra, rb] = [rowsBefore, rowsAfter].map((x) => x.split(","));
    check(rowsBefore === rowsAfter, `${phase}: rows ${ra.filter((x) => !rb.includes(x))} became ${rb.filter((x) => !ra.includes(x))}`);
    const now = schema();
    check(now === shape, `${phase}: the schema changed`);
    shape = now;
    // every earlier session, its refresh token, and MFA set up by either server
    let accepted = 0;
    const newest = new Map(sessions.map((s) => [s.user, s]));
    for (const s of newest.values()) {
      const me = await call("GET", "/api/users/me", undefined, { Authorization: `Bearer ${s.token}` });
      const r = await post("/api/auth/refresh", { refresh_token: s.refresh });
      if (check(me.status === 200 && r.status === 200, `${phase}: ${s.user}'s session of ${s.by}: ${me.status}, refresh ${r.status}`)) {
        accepted++;
        s.token = r.json.data.access_token; s.refresh = r.refresh; s.by = by; users[s.user].token = s.token;
      }
    }
    for (const [user, m] of Object.entries(mfa)) {
      const wrong = await post("/api/auth/login", { username: user, password: "password456" });
      const r = await post("/api/auth/login", { username: user, password: "password456", mfa_code: m.codes.pop() });
      check(wrong.status !== 200 && r.status === 200, `${phase}: MFA of ${user} (set up by ${m.by}): ${wrong.status}, ${r.status}`);
    }
    report.push({ takeover: `${order[i - 1]} > ${by}`, startMs: up, answersCompared: keys.length, different: differ.length, notOk: refused, sessionsAccepted: accepted, mfaLogins: Object.keys(mfa).length });
  }
  const w0 = writes;
  await writeAll(by, i + 1);
  report.push({ writes: `${i + 1}-${by}`, count: writes - w0 });
}
// The last server's own state reads back too.
const last = await snapshot();
report.push({ tablesWithRows: rows().split(",").filter((x) => !x.endsWith("=0")).length, tablesEmpty: rows().split(",").filter((x) => x.endsWith("=0")).map((x) => x.split("=")[0]).join(" "), finalReads: Object.keys(last).length, exit: await stopGracefully(), errorsLogged: [...new Set(h.log().split(/\r?\n/).filter((l) => /^ERROR |level=ERROR|panic/.test(l)).map((l) => l.replace(/^time=\S+ /, "").slice(0, 500)))] });
console.log(JSON.stringify({ order: order.join(" > "), report, failures }, null, 1));
process.exit(failures.length ? 1 : 0);
