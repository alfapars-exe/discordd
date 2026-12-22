// The graceful stop (main.go step 19 to the end), on Windows.
//
// The harness ends servers with taskkill /F, which is no stop at all. Here
// the server runs under tools/ctrlrun.rs, which gives it a console of its
// own and raises a console control event at that console only: CTRL_BREAK
// or CTRL_C. Go's runtime turns both into os.Interrupt, the signal main.go
// waits for; the unix signals (SIGINT, SIGTERM) cannot be raised here.
//
// Each scenario starts the server, sets a situation up, raises the event
// and records what the stop does:
//   idle        exit code, the stop's log lines in order, every table's row
//               count, the paused music queues (for both events)
//   ws          WebSocket clients, two of them in a voice channel on a fake
//               LiveKit: how each socket ends (close frame or not), the
//               LiveKit calls the stop makes, the presence rows it leaves
//   window      the server still serves between the signal and the drain:
//               a voice activity write is held on a locked servers row, so
//               the stop waits in stopHubCallbacks (up to its five seconds)
//               with the listener open; a new connection's link preview
//               answers 503 PREVIEW_STOPPING (LinkPreview.Stop ran) and
//               /api/health answers as usual; once the row is released the
//               stop goes on. A server that stops accepting at the signal
//               refuses both.
//   windowTimeout the same held write, held past the write's own five
//               seconds: the error record the write logs (with the
//               driver's text) and its app_logs row, the stop's length, and
//               whether the abandoned UPDATE still lands once the row is
//               released (pgx cancels the statement on the server)
//   hubCallback a presence callback (a first connect's status UPDATE, held
//               on a locked users row) running at the signal: the stop
//               waits for it before the sockets close and the database
//               closes, so another connection still gets its presence
//   drain       a request whose body is still arriving: more events during
//               the drain (ignored), the listener closed, an idle
//               keep-alive connection closed at once, the answer once the
//               body completes (status, Connection: close), then the exit
//   deadline    a request that never completes: the five second bound, its
//               warning in the log and as an app_logs row the stop flushed,
//               the connection dropped without an answer
//   newConn     a connection that never sent a byte: kept until it is five
//               seconds old (net/http's rule), then closed without a warning
//   archive     a data export archive being built: the job and reservation
//               rows after the stop, and after the next start
//   collector   a metrics collection hanging on its first Hetzner request
//               (through a proxy that never answers): the stop does not
//               wait for it, and the worker ends without its "stopped" line
// Run once per server and diff.
// Usage: node contract/parity/shutdown.mjs <server-exe> <port>
//   The fakes listen on <port>+2 (LiveKit) and <port>+3 (proxy).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs),
// and rustc to build the launcher (tools/ctrlrun.rs) on first use.
import http from "node:http";
import net from "node:net";
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const P = Number(port);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- the launcher
const launcher = ctrlrun();

// ---- the fake LiveKit: every Twirp call is recorded and answered empty.
const livekitCalls = [];
const fakeLk = http.createServer((req, res) => {
  req.on("data", () => {});
  req.on("end", () => {
    if (req.url === "/metrics") { res.writeHead(200, { "Content-Type": "text/plain" }); res.end("livekit_room_total 0\n"); return; }
    livekitCalls.push(`${req.method} ${req.url}`);
    res.writeHead(200, { "Content-Type": "application/protobuf" });
    res.end();
  });
});
await new Promise((r) => fakeLk.listen(P + 2, "127.0.0.1", r));
const LK = `ws://127.0.0.1:${P + 2}`;

// ---- the proxy that takes a CONNECT and never answers it.
const proxied = [];
const fakeProxy = net.createServer((sock) => {
  const entry = { line: null, closedAt: null };
  proxied.push(entry);
  let buf = "";
  sock.on("data", (d) => { buf += d.toString("latin1"); if (entry.line === null && buf.includes("\r\n")) entry.line = buf.split("\r\n")[0]; });
  sock.on("error", () => {});
  sock.on("close", () => { entry.closedAt = Date.now(); });
});
await new Promise((r) => fakeProxy.listen(P + 3, "127.0.0.1", r));

const h = await open(exe, port, { wrap: launcher });
const { q, call, users, as, anon } = h;

// ---- the process log, one record per line: [level, component, message,
// attributes]. Go prints slog text (or JSON) records, the Rust server
// "LEVEL component message key=value"; times are dropped.
const unquote = (v) => { if (!v.startsWith('"')) return v; try { return JSON.parse(v); } catch { return v; } };
const record = (line) => {
  line = line.trim();
  if (line.startsWith("{")) {
    try {
      const { time: _t, level, msg, component = null, ...rest } = JSON.parse(line);
      return [level, component, msg, Object.fromEntries(Object.entries(rest).map(([k, v]) => [k, String(v)]))];
    } catch { return null; }
  }
  if (/^time=\S+ level=/.test(line)) {
    const a = {};
    for (const m of line.matchAll(/([A-Za-z_][\w.]*)=("(?:[^"\\]|\\.)*"|\S*)/g)) a[m[1]] = unquote(m[2]);
    const { time: _t, level, msg, component = null, ...rest } = a;
    return [level, component, msg, rest];
  }
  const m = /^(DEBUG|INFO|WARN|ERROR) (?:([a-z][a-z0-9_.-]*) )?(.*?)((?: [A-Za-z_][\w.]*=(?:"(?:[^"\\]|\\.)*"|\S*))*)$/.exec(line);
  if (!m) return null;
  const rest = {};
  for (const x of m[4].matchAll(/ ([A-Za-z_][\w.]*)=("(?:[^"\\]|\\.)*"|\S*)/g)) rest[x[1]] = unquote(x[2]);
  return [m[1], m[2] ?? null, m[3], rest];
};
// The records of a stop, each as one line of text. Request access lines
// are left out: whether the last request's line lands before the process
// ends is a race in both. Ids are labelled (a screen-share identity is
// "<user id>_ss"), and a run of records with one message is sorted: voice
// sessions are evicted in map order.
const stopRecords = (text) => {
  const lines = text.split(/\r?\n/).map(record).filter(Boolean)
    .filter((r) => !("method" in r[3] && "status" in r[3]) && r[3].event_kind !== "http_access")
    .map(([level, component, msg, rest]) => ({ key: `${level} ${component} ${msg}`,
      text: `${level} ${component} ${msg} ${anon(JSON.stringify(rest).replace(/\b([0-9a-f]{16})_ss\b/g, (m, x) => `${anon(x)}_ss`))}` }));
  const out = [];
  for (let i = 0; i < lines.length;) {
    let j = i;
    while (j < lines.length && lines[j].key === lines[i].key) j++;
    out.push(...lines.slice(i, j).map((l) => l.text).sort());
    i = j;
  }
  return out;
};

// Raises `first` at the server, runs `during(t0)` while it stops, and waits
// for the exit. The launcher's exit code is the server's.
const stopWith = async (first = "break", during = async () => ({})) => {
  const proc = h.proc();
  const mark = h.log().length;
  const t0 = Date.now();
  const exited = new Promise((r) => proc.once("exit", (code) => r({ code, ms: Date.now() - t0 })));
  proc.stdin.write(`${first}\n`);
  const seen = await during(t0, proc);
  const end = await Promise.race([exited, sleep(120000).then(() => ({ code: "still running after 120 s", ms: -1 }))]);
  await sleep(300);
  return { end, exit: end.code, records: stopRecords(h.log().slice(mark)), ...seen };
};
const between = (ms, lo, hi) => (ms >= lo && ms <= hi ? `${lo}..${hi} ms` : `${ms} ms, outside ${lo}..${hi}`);

// A raw HTTP/1.1 connection: what arrived, and how it ended.
const rawConn = (firstBytes) => new Promise((resolve, reject) => {
  const sock = net.connect(P, "127.0.0.1");
  const c = { data: "", ended: null, endedAt: null, sock };
  sock.on("connect", () => { if (firstBytes) sock.write(firstBytes); resolve(c); });
  sock.on("data", (d) => { c.data += d.toString("latin1"); });
  sock.on("end", () => { c.ended ??= "fin"; c.endedAt ??= Date.now(); });
  sock.on("error", (e) => { if (c.ended === null) { c.ended = e.code; c.endedAt = Date.now(); } reject(e); });
  sock.on("close", () => { c.ended ??= "closed"; c.endedAt ??= Date.now(); });
});
const answerOf = (c) => {
  const head = c.data.split("\r\n\r\n")[0];
  if (!head) return null;
  const lines = head.split("\r\n");
  const header = (n) => lines.find((l) => l.toLowerCase().startsWith(`${n}:`))?.slice(n.length + 1).trim() ?? null;
  return { status: lines[0], connection: header("connection") };
};
const LOGIN_BODY = JSON.stringify({ username: "nobody-here", password: "wrong-password-1" });
const loginHead = (n) => `POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\nContent-Type: application/json\r\nX-Forwarded-For: 198.51.100.${n}\r\nContent-Length: ${LOGIN_BODY.length}\r\n\r\n`;

const out = {};
try {
  await h.register(["root", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s0','Zero','${id("root")}',${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c0','s0','general','text',0,${T}), ('vm','s0','Music','voice',1,${T})`);
  // A paused music queue: loaded at startup, and no stop may touch it.
  const queue = JSON.stringify([{ queue_item_id: "11111111-1111-4111-8111-111111111111", video_id: "aaaaaaaaaaa", title: "One", duration_seconds: 215,
    url: "https://www.youtube.com/watch?v=aaaaaaaaaaa", requested_by_user_id: id("alice"), requested_by_name: "alice" }]);
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES ('vm','s0','${queue}','off',3)`);
  const musicRows = () => anon(q(`SELECT channel_id,server_id,queue_json,repeat_mode,revision FROM music_sessions ORDER BY channel_id`));

  // ================= idle, both events =================
  out.idle = {};
  for (const event of ["break", "c"]) {
    await h.restart();
    const before = { tables: h.tables(), music: musicRows() };
    const r = await stopWith(event);
    let health = "answered";
    try { await fetch(`${h.base}/api/health`); } catch { health = "refused"; }
    out.idle[event] = { exit: r.exit, records: r.records, tablesUnchanged: h.tables() === before.tables, musicUnchanged: musicRows() === before.music,
      music: musicRows(), healthAfter: health, quick: r.end.ms < 4000 };
  }

  // ================= WebSocket clients and voice sessions =================
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" });
  {
    const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
    const BASE = (1 << 12) | (1 << 11) | 64 | 128 | 256;
    q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("root")}',NULL,${T},'${lk1}')`);
    q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["root", "alice", "bob", "carol", "dave"].map((u) => `('s1','${id(u)}',1)`).join(",")}`);
    q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
       ('every','s1','@everyone','#99AAB5',0,${BASE},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
    q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("root")}','owner1','s1'), ${["alice", "bob", "carol", "dave"].map((u) => `('${id(u)}','every','s1')`).join(",")}`);
    q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
    const ws = wsClients(h, port);
    const c = {};
    for (const u of ["alice", "bob", "carol", "dave"]) { c[u] = await ws.open(u); await sleep(500); }
    c.alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(800);
    c.bob.send({ op: "voice_join", d: { channel_id: "v1", is_muted: true, is_deafened: false } });
    await sleep(1500);
    const voiceBefore = (await call("GET", "/api/servers/s1/voice/states", undefined, as("alice"))).json?.data?.length ?? null;
    // dave leaves: his offline transition is still waiting when the stop comes.
    c.dave.end();
    await sleep(1000);
    const statusBefore = q(`SELECT username, status FROM users ORDER BY username`);
    const ends = {};
    for (const u of ["alice", "bob", "carol"]) {
      ends[u] = { socket: null };
      c[u].socket.on("end", () => { ends[u].socket ??= "fin"; });
      c[u].socket.on("error", (e) => { ends[u].socket ??= e.code; });
      c[u].take();
    }
    livekitCalls.length = 0;
    const r = await stopWith("break");
    await sleep(500);
    out.ws = { exit: r.exit, records: r.records, voiceStatesBefore: voiceBefore, statusBefore, statusAfter: q(`SELECT username, status FROM users ORDER BY username`),
      sockets: Object.fromEntries(Object.entries(ends).map(([u, e]) => [u, { closeFrame: c[u].closed, socket: e.socket, frames: c[u].take().map((f) => f.op).sort() }])),
      livekit: [...livekitCalls].sort(), tables: h.tables() };
  }

  // ================= serving between the signal and the drain =================
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" });
  {
    const ws = wsClients(h, port);
    const alice = await ws.open("alice");
    await sleep(500);
    // The servers row the activity write updates last is held by another
    // session; reads of it are not blocked.
    const locker = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q(`SELECT current_database()`), "-At"],
      { stdio: ["pipe", "pipe", "ignore"] });
    const lockerClosed = new Promise((res) => locker.on("close", res));
    let lockOut = "";
    locker.stdout.on("data", (d) => { lockOut += d; });
    locker.stdin.write("BEGIN;\nSELECT id FROM servers WHERE id = 's1' FOR UPDATE;\nSELECT 'locked';\n");
    for (let i = 0; i < 100 && !lockOut.includes("locked"); i++) await sleep(100);
    alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(1000);
    const held = q(`SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
    alice.take();
    const fresh = async (path, headers = {}) => {
      const extra = Object.entries(headers).map(([k, v]) => `${k}: ${v}\r\n`).join("");
      let c;
      try { c = await rawConn(`GET ${path} HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\n${extra}\r\n`); } catch (e) { return `no connection: ${e.code}`; }
      for (let i = 0; i < 60 && !c.data.includes("\r\n\r\n"); i++) await sleep(50);
      const a = answerOf(c);
      const body = c.data.split("\r\n\r\n").slice(1).join("\r\n\r\n");
      let code = null;
      try { code = JSON.parse(body.slice(body.indexOf("{"), body.lastIndexOf("}") + 1)).code ?? null; } catch {}
      c.sock.destroy();
      return a ? { status: a.status, connection: a.connection, code } : `no answer (${c.ended ?? "open"})`;
    };
    const previewPath = `/api/link-preview?url=${encodeURIComponent("https://example.com/window")}`;
    const r = await stopWith("break", async (t0, proc) => {
      await sleep(1000);
      const during = { preview: await fresh(previewPath, as("carol")), health: await fresh("/api/health"), alive: proc.exitCode === null };
      const releasedAt = Date.now() - t0;
      locker.stdin.end("ROLLBACK;\n\\q\n");
      return { during, releasedAt };
    });
    await lockerClosed;
    out.window = { writeHeld: held, exit: r.exit, records: r.records, during: r.during, exitedAfterRelease: r.end.ms >= r.releasedAt,
      quickAfterRelease: r.end.ms - r.releasedAt < 3000, lastVoiceActivitySet: q(`SELECT last_voice_activity IS NOT NULL FROM servers WHERE id='s1'`) };
  }

  // ================= a held write past its own deadline =================
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" });
  {
    q(`UPDATE servers SET last_voice_activity = NULL WHERE id = 's1'`);
    const ws = wsClients(h, port);
    const alice = await ws.open("alice");
    await sleep(500);
    const locker = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q(`SELECT current_database()`), "-At"],
      { stdio: ["pipe", "pipe", "ignore"] });
    const lockerClosed = new Promise((res) => locker.on("close", res));
    let lockOut = "";
    locker.stdout.on("data", (d) => { lockOut += d; });
    locker.stdin.write("BEGIN;\nSELECT id FROM servers WHERE id = 's1' FOR UPDATE;\nSELECT 'locked';\n");
    for (let i = 0; i < 100 && !lockOut.includes("locked"); i++) await sleep(100);
    alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(1000);
    const held = q(`SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
    alice.take();
    const r = await stopWith("break", async (t0) => {
      // The write started about a second before the event; its five
      // seconds end about four seconds into the stop.
      await sleep(8000);
      const waitingAt8s = q(`SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
      return { waitingAt8s, releasedAt: Date.now() - t0 };
    });
    locker.stdin.end("ROLLBACK;\n\\q\n");
    await lockerClosed;
    await sleep(1500);
    const rows = JSON.parse(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message LIKE '%voice activity%' ORDER BY message) t`) || "[]");
    out.windowTimeout = { writeHeld: held, exit: r.exit, records: r.records, stopWithin: between(r.end.ms, 3000, 7500),
      waitingAt8s: r.waitingAt8s, appLogs: rows.map((x) => ({ ...x, metadata: typeof x.metadata === "string" ? JSON.parse(x.metadata) : x.metadata })),
      lastVoiceActivitySet: q(`SELECT last_voice_activity IS NOT NULL FROM servers WHERE id='s1'`) };
  }

  // ================= a hub callback in flight at the signal =================
  // Hub.Shutdown joins the presence callbacks before it closes the sockets,
  // and main closes the database after it (hub.go:261-298,
  // hub_presence_callbacks.go:279-305, main.go). alice's first-connect
  // callback reads her row, then waits on its UPDATE (her row is held by
  // another session) when the stop comes; it is released 1.5 s into the
  // stop, inside the callback's own five seconds. bob, connected before,
  // gets her presence only if the hub waited for the callback before it
  // closed his socket.
  await h.restart();
  {
    q(`UPDATE users SET status = 'offline' WHERE id = '${id("alice")}'`);
    const ws = wsClients(h, port);
    // carol's account is invisible: her first connect broadcasts offline
    // and logs the invisible line (init_callbacks.go:166-176). She connects
    // before bob, so her broadcast is not among his frames.
    const carolPref = q(`SELECT pref_status FROM users WHERE id = '${id("carol")}'`);
    q(`UPDATE users SET pref_status = 'offline' WHERE id = '${id("carol")}'`);
    const carol = await ws.open("carol");
    await sleep(800);
    const invisibleLine = h.log().includes("user connected as invisible (pref_status=offline)");
    carol.take();
    const bob = await ws.open("bob");
    await sleep(800);
    bob.take();
    const bobEnd = { socket: null };
    bob.socket.on("end", () => { bobEnd.socket ??= "fin"; });
    bob.socket.on("error", (e) => { bobEnd.socket ??= e.code; });
    const locker = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q(`SELECT current_database()`), "-At"],
      { stdio: ["pipe", "pipe", "ignore"] });
    const lockerClosed = new Promise((res) => locker.on("close", res));
    let lockOut = "";
    locker.stdout.on("data", (d) => { lockOut += d; });
    // NO KEY UPDATE: the status UPDATE waits, reads and key-share locks
    // (foreign keys) do not.
    locker.stdin.write(`BEGIN;\nSELECT id FROM users WHERE id = '${id("alice")}' FOR NO KEY UPDATE;\nSELECT 'locked';\n`);
    for (let i = 0; i < 100 && !lockOut.includes("locked"); i++) await sleep(100);
    const alice = await ws.open("alice");
    await sleep(500);
    const held = q(`SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'UPDATE users SET status%'`);
    alice.take();
    const mark = h.log().length;
    const presenceOf = (frames) => frames.filter((f) => f.op === "presence_update").map((f) => anon(JSON.stringify(f.d)));
    const r = await stopWith("break", async (t0, proc) => {
      await sleep(1500);
      const atRelease = { alive: proc.exitCode === null, hubShutDownLogged: h.log().slice(mark).includes("hub shut down"),
        bobSocket: bobEnd.socket ?? "open", bobPresence: presenceOf(bob.frames) };
      const releasedAt = Date.now() - t0;
      locker.stdin.end("COMMIT;\n\\q\n");
      return { atRelease, releasedAt };
    });
    await lockerClosed;
    await sleep(300);
    q(`UPDATE users SET pref_status = '${carolPref}' WHERE id = '${id("carol")}'`);
    out.hubCallback = { invisibleLine, updateHeld: held, exit: r.exit, records: r.records, atRelease: r.atRelease, exitedAfterRelease: r.end.ms >= r.releasedAt,
      bob: { presence: presenceOf(bob.take()), closeFrame: bob.closed, socket: bobEnd.socket },
      aliceStatus: q(`SELECT status FROM users WHERE id = '${id("alice")}'`) };
  }

  // ================= the drain: a request in flight that completes =================
  await h.restart();
  {
    const idle = await rawConn(`GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\n\r\n`);
    const slow = await rawConn(loginHead(1) + LOGIN_BODY.slice(0, 5));
    await sleep(700);
    const idleAnswered = answerOf(idle)?.status ?? null;
    const r = await stopWith("break", async (t0, proc) => {
      // Later events while it stops: nothing changes.
      await sleep(400);
      proc.stdin.write("c\n");
      await sleep(300);
      proc.stdin.write("break\n");
      // The listener is closed for the whole drain.
      const refused = new Promise((res) => { const s = net.connect(P, "127.0.0.1"); s.on("connect", () => { s.destroy(); res("connected"); }); s.on("error", (e) => res(e.code)); });
      await sleep(Math.max(0, 2000 - (Date.now() - t0)));
      const idleClosedAfter = idle.endedAt === null ? null : idle.endedAt - t0;
      const aliveAt2s = proc.exitCode === null;
      slow.sock.write(LOGIN_BODY.slice(5));
      const sentAt = Date.now() - t0;
      for (let i = 0; i < 100 && slow.ended === null; i++) await sleep(50);
      return { newConnection: await refused, idleKeepAlive: { answeredBefore: idleAnswered, ended: idle.ended, early: idleClosedAfter !== null && idleClosedAfter < 1500 },
        aliveAt2s, sentAt, answer: answerOf(slow), slowEnded: slow.ended };
    });
    out.drain = { exit: r.exit, records: r.records, newConnection: r.newConnection, idleKeepAlive: r.idleKeepAlive, aliveWhileWaiting: r.aliveAt2s,
      answer: r.answer, connectionEnded: r.slowEnded, exitedAfterAnswer: r.end.ms >= r.sentAt && r.end.ms < r.sentAt + 2500 };
  }

  // ================= the drain's bound =================
  await h.restart();
  {
    const stuck = await rawConn(loginHead(2) + LOGIN_BODY.slice(0, 5));
    await sleep(700);
    const r = await stopWith("c", async (t0, proc) => {
      await sleep(1000);
      proc.stdin.write("c\n");
      await sleep(2500);
      return { aliveAt3s: proc.exitCode === null };
    });
    await sleep(300);
    const rows = JSON.parse(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message LIKE 'HTTP shutdown%') t`) || "[]");
    out.deadline = { exit: r.exit, records: r.records, aliveAt3s: r.aliveAt3s, took: between(r.end.ms, 4500, 8000), answer: answerOf(stuck),
      connectionEnded: stuck.ended === null ? "open" : "ended", appLogRows: rows };
  }

  // ================= a connection that never sent a request =================
  await h.restart();
  {
    const silent = await rawConn(null);
    await sleep(3800);
    const r = await stopWith("break");
    out.newConn = { exit: r.exit, records: r.records, took: between(r.end.ms, 500, 4800), connectionEnded: silent.ended === null ? "open" : "ended" };
  }

  // ================= a data export archive being built =================
  await h.restart();
  {
    q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','c0','${id("alice")}','hi',${T})`);
    const uploads = join(h.runDir, "data", "uploads");
    mkdirSync(uploads, { recursive: true });
    // Big enough that the build is still running when the stop comes.
    const SIZE = 480 * 1024 * 1024;
    const chunk = Buffer.alloc(8 * 1024 * 1024, 0x5a);
    writeFileSync(join(uploads, "big.bin"), "");
    for (let n = 0; n < SIZE; n += chunk.length) writeFileSync(join(uploads, "big.bin"), chunk, { flag: "a" });
    q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a1','m1','big.bin','/api/uploads/big.bin',${SIZE},NULL,${T})`);
    const made = await call("POST", "/api/users/me/data-exports", undefined, as("alice"));
    const jobRow = () => q(`SELECT attachment_status, coalesce(attachment_error,'') FROM data_exports WHERE user_id='${id("alice")}'`);
    const ledger = () => q(`SELECT state, reserved_bytes > 0, lease_owner IS NULL, lease_until IS NULL FROM data_export_archive_reservations ORDER BY state`);
    let atSignal = null;
    for (let i = 0; i < 100; i++) { atSignal = jobRow(); if (!atSignal.startsWith("pending")) break; await sleep(20); }
    const r = await stopWith("break");
    const after = { job: jobRow(), ledger: ledger(), budgetConsistent: q(`SELECT reserved_bytes = COALESCE((SELECT SUM(reserved_bytes) FROM data_export_archive_reservations),0) FROM data_export_archive_budget`) };
    // The next start picks the job up again.
    await h.restart();
    let final = null;
    for (let i = 0; i < 120; i++) { final = jobRow(); if (/^(ready|failed|unavailable)/.test(final)) break; await sleep(500); }
    out.archive = { created: made.status, atSignal, exit: r.exit, records: r.records, afterStop: after, afterNextStart: { job: final, ledger: ledger() } };
    await stopWith("break");
  }

  // ================= a collection hanging on Hetzner =================
  {
    await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" });
    q(`UPDATE livekit_instances SET hetzner_server_id='4242'`);
    await stopWith("break");
    proxied.length = 0;
    await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true",
      HETZNER_API_TOKEN: "parity-token", HTTPS_PROXY: `http://127.0.0.1:${P + 3}`, NO_PROXY: "" });
    for (let i = 0; i < 100 && !proxied.some((p) => p.line); i++) await sleep(100);
    const inFlight = proxied.filter((p) => p.line).map((p) => p.line);
    const r = await stopWith("break");
    await sleep(500);
    // The cancelled request's error is a record like any other: the stop
    // flushes it to app_logs.
    const rows = JSON.parse(anon(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message = 'hetzner API error') t`) || "[]"));
    out.collector = { exit: r.exit, records: r.records, connectInFlight: inFlight, quick: r.end.ms < 4000,
      proxyConnectionsClosed: proxied.filter((p) => p.line).every((p) => p.closedAt !== null), appLogRows: rows };
  }
} catch (e) {
  out.error = String(e?.stack ?? e);
}
fakeLk.close();
fakeProxy.close();
h.done(out);
