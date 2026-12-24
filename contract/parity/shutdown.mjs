// The graceful stop (main.go step 19 to the end), on Windows.
//
// The harness ends servers with taskkill /F, which is no stop at all. Here
// the server runs under tools/ctrlrun.rs, which gives it a console of its
// own and raises a console control event at that console only: CTRL_BREAK,
// CTRL_C, or CTRL_CLOSE (by closing it). Go's runtime turns the first two
// into os.Interrupt and the third into SIGTERM, the signals main.go waits
// for; the unix signals themselves cannot be raised here.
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
//   collectorStatements  the first collection's insert, then its purge,
//               held on a lock when the stop comes: the record Go logs for
//               the cancelled statement and its app_logs row, and whether
//               the statement still lands once the lock is released
//   workerBatches  a message reminder's claim and a channel notification
//               batch's commit, held on locks: once until their own bounds
//               end (10 s and 15 s), and then again when the stop comes.
//               The records the workers log for the batch cut by each (the
//               driver's text, failBatch's "(also failed to schedule retry:
//               ...)"), their app_logs rows, and the rows once released
//   deliveries  the channel and the DM outbox workers, each cut between an
//               event's claim and its acknowledgement: once by the tick's
//               ten seconds, then by the stop. The records each logs, their
//               app_logs rows and the outbox rows
//   emailBatch  an e-mail batch of two jobs, cut by the stop inside the
//               first job's eligibility read: the "batch incomplete" record
//               with one joined text per job, and the job rows
//   maintenanceSweep  the hourly sweep, held in its expired-export purge.
//               "held": the stop comes and the process exits while the
//               purge still waits; the DELETE is not cancelled and lands
//               once the lock is released. "released": the lock goes during
//               the drain, and the sweep goes on to its next steps while the
//               server stops. "bound": the sweep's own minute ends first:
//               the records of the statement it cut and of every later step
//   close       CTRL_CLOSE_EVENT (the console closed), raised by closing
//               the server's own pseudoconsole (ctrlrun with CTRLRUN_PTY=1)
// CTRL_LOGOFF_EVENT and CTRL_SHUTDOWN_EVENT are not raised: Windows sends
// them only on a real logoff or shutdown, to every process of the session.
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
    const held = q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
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
    const held = q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
    alice.take();
    const r = await stopWith("break", async (t0) => {
      // The write started about a second before the event; its five
      // seconds end about four seconds into the stop.
      await sleep(8000);
      const waitingAt8s = q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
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

  // ================= the collector's statements cut off by the stop =================
  // The first collection's insert, then (in a second run) its purge, waits
  // for a lock another session holds; the stop cancels the collector. Go
  // logs the failed statement ("insert failed" / "purge failed", with the
  // driver's "context canceled"), and the statement is cancelled on the
  // server: once the lock is released it has not landed.
  {
    const LKENV = { LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" };
    q(`UPDATE livekit_instances SET hetzner_server_id=''`);
    const db = q(`SELECT current_database()`);
    const locker = (sql) => {
      const p = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At"], { stdio: ["pipe", "pipe", "ignore"] });
      const closed = new Promise((res) => p.on("close", res));
      let outText = "";
      p.stdout.on("data", (d) => { outText += d; });
      p.stdin.write(`${sql}\nSELECT 'locked';\n`);
      return { ready: async () => { for (let i = 0; i < 100 && !outText.includes("locked"); i++) await sleep(100); return outText.includes("locked"); },
        release: async () => { p.stdin.end("ROLLBACK;\n\\q\n"); await closed; } };
    };
    const waitingFor = (prefix) => q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND regexp_replace(query, '\\s+', ' ', 'g') ILIKE '%${prefix}%'`);
    const untilWaiting = async (prefix) => { let n = "0"; for (let i = 0; i < 100 && n === "0"; i++) { n = waitingFor(prefix); if (n === "0") await sleep(100); } return n; };
    const appRows = (msg) => JSON.parse(anon(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message = '${msg}') t`) || "[]"))
      .map((x) => ({ ...x, metadata: typeof x.metadata === "string" ? JSON.parse(x.metadata) : x.metadata }));
    out.collectorStatements = {};
    for (const step of ["insert", "purge"]) {
      // A plain start first, so the instance row exists; then the stop.
      await h.restart(LKENV);
      await stopWith("break");
      const inst = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
      q(`DELETE FROM livekit_metrics_history`);
      q(`DELETE FROM app_logs WHERE message IN ('insert failed', 'insert unavailable snapshot failed', 'purge failed')`);
      let lock;
      let prefix;
      if (step === "insert") {
        lock = locker("BEGIN;\nLOCK TABLE livekit_metrics_history IN SHARE MODE;");
        prefix = "INSERT INTO livekit_metrics_history";
      } else {
        q(`INSERT INTO livekit_metrics_history(instance_id, collected_at) VALUES ('${inst}', now() - interval '40 days')`);
        lock = locker("BEGIN;\nSELECT id FROM livekit_metrics_history FOR UPDATE;");
        prefix = "DELETE FROM livekit_metrics_history";
      }
      const locked = await lock.ready();
      await h.restart(LKENV);
      const waiting = await untilWaiting(prefix);
      const r = await stopWith("break");
      const waitingAfterStop = waitingFor(prefix);
      await lock.release();
      await sleep(1500);
      out.collectorStatements[step] = { locked, waiting, exit: r.exit, records: r.records, quick: r.end.ms < 4000, waitingAfterStop,
        appLogs: [...appRows("insert failed"), ...appRows("insert unavailable snapshot failed"), ...appRows("purge failed")],
        rows: q(`SELECT count(*)||' rows, '||count(*) FILTER (WHERE collected_at < now() - interval '30 days')||' old' FROM livekit_metrics_history`) };
    }
  }

  // ================= worker batches cut by their bound and by the stop =================
  // The reminder worker runs at once and every 15 s, each run within 10 s;
  // the notification worker polls (200 ms, doubling while idle), each batch
  // within 15 s. A due reminder is held FOR UPDATE, so its claim waits; the
  // server's fence CommitBatch takes (pg_advisory_xact_lock on the server
  // id) is held, so the commit of a due job waits. (The global write
  // barrier cannot be held instead: every ordinary write joins it.) At 17 s the reminder's
  // first run has ended on its bound and its second is waiting, and the
  // notification's first batch has ended on its bound and its next is
  // waiting; then the stop. Go: the driver's text for a statement in flight
  // ("timeout: context deadline exceeded" / "context canceled"), and
  // failBatch's retry under the ended context fails with ctx.Err().
  // Whether the statements cut by the stop still wait once the process has
  // exited is not compared: pgx cancels them from a goroutine the exit can
  // beat (Go's run showed them still waiting), and so can Rust's task. What
  // is compared is that neither lands once the locks are released.
  {
    const db = q(`SELECT current_database()`);
    q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('wb1','c0','${id("alice")}','x',${T})`);
    q(`INSERT INTO channel_message_notification_jobs(message_id,server_id,channel_id,actor_id) VALUES ('wb1','s0','c0','${id("alice")}')`);
    q(`INSERT INTO message_reminders(id,user_id,source_kind,server_id,channel_id,message_id,due_at,status) VALUES ('wbr1','${id("alice")}','channel','s0','c0','wb1',now() - interval '1 minute','scheduled')`);
    q(`DELETE FROM app_logs WHERE message IN ('reminder delivery failed', 'channel notification batch failed')`);
    const p = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At"], { stdio: ["pipe", "pipe", "ignore"] });
    const closed = new Promise((res) => p.on("close", res));
    let lockOut = "";
    p.stdout.on("data", (d) => { lockOut += d; });
    p.stdin.write("SELECT pg_advisory_lock(hashtextextended('s0',0));\nBEGIN;\nSELECT id FROM message_reminders WHERE id = 'wbr1' FOR UPDATE;\nSELECT 'locked';\n");
    for (let i = 0; i < 100 && !lockOut.includes("locked"); i++) await sleep(100);
    const waitingFor = (re) => q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND regexp_replace(query, '\\s+', ' ', 'g') ~* '${re}'`);
    const CLAIM = "UPDATE message_reminders SET status=.delivered.";
    const FENCE = "pg_advisory_xact_lock\\(hashtextextended";
    const mark = h.log().length;
    await h.restart();
    await sleep(3000);
    const waitingAt3s = { claim: waitingFor(CLAIM), commit: waitingFor(FENCE) };
    await sleep(14000);
    const waitingAt17s = { claim: waitingFor(CLAIM), commit: waitingFor(FENCE) };
    const beforeStop = stopRecords(h.log().slice(mark));
    const r = await stopWith("break");
    p.stdin.end("ROLLBACK;\n\\q\n");
    await closed;
    await sleep(1500);
    const mine = (recs) => recs.filter((x) => /reminder delivery failed|channel notification batch failed/.test(x)).sort();
    const appRows = JSON.parse(anon(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata::text), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message IN ('reminder delivery failed', 'channel notification batch failed')) t`) || "[]"))
      .map((x) => ({ ...x, metadata: typeof x.metadata === "string" ? JSON.parse(x.metadata) : x.metadata }));
    out.workerBatches = { locked: lockOut.includes("locked"), waitingAt3s, waitingAt17s, onTheirBound: mine(beforeStop), exit: r.exit, onTheStop: mine(r.records),
      quick: r.end.ms < 4000, appLogs: appRows,
      reminder: q(`SELECT status||'|'||(notification_id IS NULL) FROM message_reminders WHERE id='wbr1'`),
      job: q(`SELECT attempt_count||'|'||cursor_user_id FROM channel_message_notification_jobs WHERE message_id='wb1'`),
      notifications: q(`SELECT count(*) FROM notifications`) };
    q(`DELETE FROM message_reminders WHERE id='wbr1'`);
    q(`DELETE FROM channel_message_notification_jobs WHERE message_id='wb1'`);
    q(`DELETE FROM messages WHERE id='wb1'`);
  }

  // ================= outbox events cut between claim and acknowledgement =================
  // Publishing reads the event's channel row first (channel_delivery.go:
  // 292, dm_delivery.go:170): both tables are locked, so a claimed event
  // waits there. The first event of each outbox is cut by the tick's ten
  // seconds: the retry under the ended context fails and is logged, and so
  // is the tick's next claim. The second is cut by the stop: the retry's
  // failure is logged, the next claim is silent.
  const deliveryLocker = (sql) => {
    const p = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q(`SELECT current_database()`), "-At"], { stdio: ["pipe", "pipe", "ignore"] });
    const closed = new Promise((res) => p.on("close", res));
    let text = "";
    p.stdout.on("data", (d) => { text += d; });
    p.stdin.write(`BEGIN;\n${sql}\nSELECT 'locked';\n`);
    return { ready: async () => { for (let i = 0; i < 100 && !text.includes("locked"); i++) await sleep(100); return text.includes("locked"); },
      release: async () => { p.stdin.end("ROLLBACK;\n\\q\n"); await closed; } };
  };
  const logRows = (where) => JSON.parse(anon(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata::text), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE ${where}) t`) || "[]"))
    .map((x) => ({ ...x, metadata: typeof x.metadata === "string" ? JSON.parse(x.metadata) : x.metadata }));
  {
    await h.restart();
    q(`DELETE FROM app_logs WHERE message LIKE '%outbox%'`);
    q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('dl1','${id("alice")}','${id("bob")}',${T}), ('dl2','${id("alice")}','${id("carol")}',${T})`);
    q(`DELETE FROM dm_delivery_outbox`);
    q(`INSERT INTO channel_delivery_outbox(channel_id,channel_sequence,message_id,op,payload,available_at) VALUES
       ('dc1',1,'dm1','message_delete','{}',now() + interval '1 hour'), ('dc2',1,'dm2','message_delete','{}',now() + interval '1 hour')`);
    q(`INSERT INTO dm_delivery_outbox(dm_channel_id,dm_sequence,message_id,op,payload,available_at) VALUES
       ('dl1',1000,'dx1','dm_message_delete','{}',now() + interval '1 hour'), ('dl2',1000,'dx2','dm_message_delete','{}',now() + interval '1 hour')`);
    const lock = deliveryLocker("LOCK TABLE channels, dm_channels IN ACCESS EXCLUSIVE MODE;");
    const locked = await lock.ready();
    const due = (n) => q(`UPDATE channel_delivery_outbox SET available_at=now() WHERE channel_id='dc${n}'; UPDATE dm_delivery_outbox SET available_at=now() WHERE dm_channel_id='dl${n}'`);
    const claimed = () => [q(`SELECT string_agg(channel_id||' '||attempts||' '||(lease_until IS NOT NULL), ', ' ORDER BY channel_id) FROM channel_delivery_outbox WHERE channel_id LIKE 'dc%'`),
      q(`SELECT string_agg(dm_channel_id||' '||attempts||' '||(lease_until IS NOT NULL), ', ' ORDER BY dm_channel_id) FROM dm_delivery_outbox WHERE dm_channel_id LIKE 'dl%'`)];
    const mine = (recs) => recs.filter((x) => /outbox/.test(x)).sort();
    const mark = h.log().length;
    due(1);
    await sleep(4000);
    const first = claimed();
    await sleep(10000);
    const onTheTick = mine(stopRecords(h.log().slice(mark)));
    due(2);
    await sleep(4000);
    const second = claimed();
    const r = await stopWith("break");
    await lock.release();
    await sleep(1500);
    out.deliveries = { locked, first, onTheTick, second, exit: r.exit, onTheStop: mine(r.records), quick: r.end.ms < 4000, appLogs: logRows("message LIKE '%outbox%'"), after: claimed(),
      outcome: [q(`SELECT string_agg((published_at IS NULL)||' '||coalesce(last_error,'-'), ', ' ORDER BY channel_id) FROM channel_delivery_outbox WHERE channel_id LIKE 'dc%'`),
        q(`SELECT string_agg((published_at IS NULL)||' '||coalesce(last_error,'-'), ', ' ORDER BY dm_channel_id) FROM dm_delivery_outbox WHERE dm_channel_id LIKE 'dl%'`)] };
    q(`DELETE FROM channel_delivery_outbox WHERE channel_id LIKE 'dc%'`);
    q(`DELETE FROM dm_channels WHERE id IN ('dl1','dl2')`);
  }

  // ================= an e-mail batch cut by the stop =================
  // The batch runs at start. Its claim commits; CanDeliver then reads the
  // recipient's preferences, whose table is locked. The stop fails that
  // read and every later call: "email delivery retry persistence failed"
  // for each of the two jobs (email_delivery.go:113-119). Nothing is sent.
  {
    q(`UPDATE users SET email_verified_at=1700000000 WHERE id IN ('${id("alice")}','${id("bob")}')`);
    q(`INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html) VALUES
       ('ej1','${id("alice")}','announcements','ek1','One','<p>1</p>'), ('ej2','${id("bob")}','announcements','ek2','Two','<p>2</p>')`);
    q(`DELETE FROM app_logs WHERE message LIKE 'email delivery%'`);
    const lock = deliveryLocker("LOCK TABLE user_preferences IN ACCESS EXCLUSIVE MODE;");
    const locked = await lock.ready();
    proxied.length = 0;
    await h.restart({ RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test", RESEND_BASE_URL: `http://127.0.0.1:${P + 3}/` });
    const jobs = () => q(`SELECT string_agg(id||' '||status||' '||attempts||' '||coalesce(last_error,'-'), ', ' ORDER BY id) FROM email_delivery_jobs WHERE id LIKE 'ej%'`);
    for (let i = 0; i < 100 && !/ej1 delivering/.test(jobs()); i++) await sleep(100);
    await sleep(500);
    const claimed = jobs();
    const r = await stopWith("break");
    await lock.release();
    await sleep(1500);
    out.emailBatch = { locked, claimed, exit: r.exit, records: r.records.filter((x) => /email/.test(x)), quick: r.end.ms < 4000, appLogs: logRows("message LIKE 'email delivery%'"),
      after: jobs(), providerConnections: proxied.length };
    q(`DELETE FROM email_delivery_jobs WHERE id LIKE 'ej%'`);
  }

  // ================= the maintenance sweep and the stop =================
  // stopMaintenance only closes a channel the loop reads between sweeps
  // (maintenance.go:216-227), and a sweep runs under context.Background()
  // with a minute's timeout (:172). The boot sweep is caught in its export
  // purge like this: its first statement, the expired sessions' DELETE, is
  // held on a locked row; the expired export is inserted and locked only
  // then (the start purges exports too, without a bound, and would hang on
  // it); then the first lock is released. A login whose body is late holds
  // the drain open.
  {
    out.maintenanceSweep = {};
    const waitingFor = (prefix) => q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '${prefix}%'`);
    const untilWaiting = async (prefix) => { let n = "0"; for (let i = 0; i < 100 && n === "0"; i++) { n = waitingFor(prefix); if (n === "0") await sleep(100); } return n; };
    const PURGE = "DELETE FROM data_exports WHERE expires_at";
    const rows = () => ({ exports: q(`SELECT count(*) FROM data_exports WHERE id='mx1'`), oldPreviews: q(`SELECT count(*) FROM link_previews WHERE url='https://a.example/sweep'`) });
    const heldInPurge = async () => {
      q(`DELETE FROM data_exports WHERE user_id='${id("carol")}'; DELETE FROM sessions WHERE id='msx1'; DELETE FROM link_previews WHERE url='https://a.example/sweep'`);
      q(`INSERT INTO sessions(id,user_id,refresh_token,expires_at) VALUES ('msx1','${id("carol")}','rt-msx1',now() - interval '1 hour')`);
      q(`INSERT INTO link_previews(url,fetched_at) VALUES ('https://a.example/sweep', now() - interval '8 days')`);
      const gate = deliveryLocker("SELECT id FROM sessions WHERE id='msx1' FOR UPDATE;");
      const gated = await gate.ready();
      await h.restart();
      const atGate = await untilWaiting("DELETE FROM sessions WHERE expires_at");
      q(`INSERT INTO data_exports(id,user_id,status,payload,expires_at) VALUES ('mx1','${id("carol")}','ready','{}',now() - interval '1 hour')`);
      const lock = deliveryLocker("SELECT id FROM data_exports WHERE id='mx1' FOR UPDATE;");
      const locked = await lock.ready();
      await gate.release();
      return { lock, seen: { gated, atGate, locked, inPurge: await untilWaiting(PURGE) } };
    };
    for (const [step, n] of [["held", 11], ["released", 12]]) {
      const { lock, seen } = await heldInPurge();
      const slow = await rawConn(loginHead(n) + LOGIN_BODY.slice(0, 5));
      await sleep(500);
      const r = await stopWith("break", async (t0) => {
        await sleep(1000);
        if (step === "released") await lock.release();
        await sleep(Math.max(0, 2500 - (Date.now() - t0)));
        slow.sock.write(LOGIN_BODY.slice(5));
        return { sentAt: Date.now() - t0 };
      });
      const waitingAfterExit = waitingFor(PURGE);
      if (step === "held") { await lock.release(); await sleep(1500); }
      out.maintenanceSweep[step] = { ...seen, exit: r.exit, records: r.records, answer: answerOf(slow), exitedAfterAnswer: between(r.end.ms - r.sentAt, 0, 2500), waitingAfterExit, after: rows() };
    }
    {
      q(`DELETE FROM app_logs WHERE component='maintenance'`);
      const mark = h.log().length;
      const { lock, seen } = await heldInPurge();
      const mine = () => stopRecords(h.log().slice(mark)).filter((x) => / maintenance /.test(x));
      for (let i = 0; i < 160 && !mine().some((x) => /orphan census failed/.test(x)); i++) await sleep(500);
      await sleep(1000);
      const waitingAfterBound = waitingFor(PURGE);
      await lock.release();
      await sleep(1000);
      const records = mine();
      const r = await stopWith("break");
      out.maintenanceSweep.bound = { ...seen, records, waitingAfterBound, after: rows(), exit: r.exit, appLogs: logRows("component='maintenance'") };
    }
    q(`DELETE FROM data_exports WHERE id='mx1'; DELETE FROM link_previews WHERE url='https://a.example/sweep'`);
  }

  // ================= CTRL_CLOSE_EVENT (the console closed) =================
  // ctrlrun starts the server on a pseudoconsole of its own and closes it.
  // Go's runtime maps the event to SIGTERM and blocks the handler, so the
  // stop runs until Windows ends the process (about five seconds); an idle
  // stop finishes well before that and exits 0.
  {
    await h.restart({ CTRLRUN_PTY: "1" });
    const before = h.tables();
    const r = await stopWith("close");
    let health = "answered";
    try { await fetch(`${h.base}/api/health`); } catch { health = "refused"; }
    out.close = { exit: r.exit, records: r.records, quick: r.end.ms < 4000, tablesUnchanged: h.tables() === before, healthAfter: health };
  }
} catch (e) {
  out.error = String(e?.stack ?? e);
}
fakeLk.close();
fakeProxy.close();
h.done(out);
