// The graceful stop on Linux, through real signals: shutdown.mjs's
// scenarios as far as they carry over from Windows console events.
//
//   term     docker stop -t 60 (SIGTERM to the server as PID 1)
//   int      docker kill -s INT
//            For both, with: a paused music queue in the database, three
//            WebSocket clients (two in a voice channel on a fake LiveKit),
//            one client gone whose offline transition is still pending, and
//            a login whose body is still arriving when the signal comes
//            (finished a second later). Compared: the exit code, the time to
//            exit (in bands; the raw times go to stderr), the complete log
//            stream of the run in order (boot to exit), the stop's records,
//            the answer to the request in flight, how each socket ended,
//            the LiveKit calls, the presence rows, the music rows and every
//            table's row count.
//   second   a request in flight that holds the drain; SIGINT and a second
//            SIGTERM during it (both ignored, as in Go), then the body
//            completes and the server exits
//   deadline a request that never completes: the five second bound and its
//            warning record and app_logs row
//   sockets  tools/linux-stop-probe.mjs in the servers' network namespace,
//            where a refused connect, a FIN and an RST are the server's own
//            and not the port forwarder's: the connections of a drain, of
//            the five second bound, and of a stop with a connection that
//            never sent a byte
//   window   the voice activity write held on a locked servers row: the
//            server still serves between the signal and the drain; then the
//            same write held past its own five seconds
//   archive  a data export archive being built, and the next start
//   collector a metrics collection hanging on a proxy that never answers
// Run once per server and diff.
// Usage: node contract/parity/shutdown-linux.mjs <linux-server-binary> <port>
//   The fake LiveKit listens on this machine at <port>+20 and the proxy at
//   <port>+23 (outside the ports published on the PostgreSQL container); the
//   server reaches them as host.docker.internal. See linux-docker.mjs for the containers.
import http from "node:http";
import net from "node:net";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { open, PG } from "./linux-docker.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const P = Number(port);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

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
await new Promise((r) => fakeLk.listen(P + 20, "127.0.0.1", r));
// The proxy that takes a CONNECT and never answers it.
const proxied = [];
const fakeProxy = net.createServer((sock) => {
  const entry = { line: null, closedAt: null };
  proxied.push(entry);
  let buf = "";
  sock.on("data", (d) => { buf += d.toString("latin1"); if (entry.line === null && buf.includes("\r\n")) entry.line = buf.split("\r\n")[0]; });
  sock.on("error", () => {});
  sock.on("close", () => { entry.closedAt = Date.now(); });
});
await new Promise((r) => fakeProxy.listen(P + 23, "127.0.0.1", r));
// This machine as the containers see it (host.docker.internal; by address,
// since their resolver is a fake that answers nothing).
const HOST = process.env.LINUX_HOST_IP || "192.168.65.254";
const LKENV = { LIVEKIT_URL: `ws://${HOST}:${P + 20}`, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789", ALLOW_LIVEKIT_INSTANCE_CREATION: "true" };

const h = await open(exe, port, { env: LKENV });
const { q, call, users, as, anon } = h;

// ---- log records, as shutdown.mjs reads them: [level, component, message, attributes]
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
// Values that are clocks, not behaviour: durations, ports of this run.
const maskVals = (s) => s.replace(/\b\d+(\.\d+)?(ns|µs|us|ms|s|m|h)\b/g, "DUR").replace(new RegExp(`\\b${P}\\b`, "g"), "PORT")
  .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, "TIME").replace(/\b(w13_[0-9a-f]{12})\b/g, "DB");
const asText = ([level, component, msg, rest]) =>
  maskVals(`${level} ${component} ${msg} ${anon(JSON.stringify(rest).replace(/\b([0-9a-f]{16})_ss\b/g, (m, x) => `${anon(x)}_ss`))}`);
// The whole stream: every line; one that is not a record is kept as text.
const stream = (text) => text.split(/\r?\n/).filter((l) => l.trim() !== "").map((l) => { const r = record(l); return r ? asText(r) : `RAW ${maskVals(anon(l.trim()))}`; });
// The stop's records, as shutdown.mjs compares them: access lines left out,
// a run of one message sorted (voice sessions are evicted in map order).
const stopRecords = (text) => {
  const lines = text.split(/\r?\n/).map(record).filter(Boolean)
    .filter((r) => !("method" in r[3] && "status" in r[3]) && r[3].event_kind !== "http_access")
    .map((r) => ({ key: `${r[0]} ${r[1]} ${r[2]}`, text: asText(r) }));
  const out = [];
  for (let i = 0; i < lines.length;) {
    let j = i;
    while (j < lines.length && lines[j].key === lines[i].key) j++;
    out.push(...lines.slice(i, j).map((l) => l.text).sort());
    i = j;
  }
  return out;
};
// The time from the end of the request that held the drain to the exit.
const after = (r) => { const d = r.end.ms - r.sentAt; return d < 0 ? `exited ${-d} ms before the body` : d < 1000 ? "<1 s after the body" : d < 2500 ? "1-2.5 s after the body" : ">=2.5 s after the body"; };
const band = (ms) => (ms < 1500 ? "<1.5 s" : ms < 3000 ? "1.5-3 s" : ms < 4500 ? "3-4.5 s" : ms < 8000 ? "4.5-8 s" : ">=8 s");
const times = {};

// Sends `sig`, runs `during(t0)` while the server stops, waits for the exit.
const stopWith = async (label, sig, during = async () => ({})) => {
  const proc = h.proc();
  const mark = h.log().length;
  const t0 = Date.now();
  const exited = new Promise((r) => proc.once("exit", (code) => r({ code, ms: Date.now() - t0 })));
  h.signal(sig);
  const seen = await during(t0);
  const end = await Promise.race([exited, sleep(120000).then(() => ({ code: "still running after 120 s", ms: -1 }))]);
  await sleep(300);
  times[label] = end.ms;
  const all = h.log();
  return { end, exit: end.code, took: band(end.ms), records: stopRecords(all.slice(mark)), ...seen };
};

const rawConn = (firstBytes) => new Promise((resolve, reject) => {
  const sock = net.connect(P, "127.0.0.1");
  const c = { data: "", ended: null, sock };
  sock.on("connect", () => { if (firstBytes) sock.write(firstBytes); resolve(c); });
  sock.on("data", (d) => { c.data += d.toString("latin1"); });
  sock.on("end", () => { c.ended ??= "fin"; });
  sock.on("error", (e) => { c.ended ??= e.code; reject(e); });
  sock.on("close", () => { c.ended ??= "closed"; });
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
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  // Labelled now: its number must not depend on what the boot log names.
  h.label(lk1);
  const BASE = (1 << 12) | (1 << 11) | 64 | 128 | 256;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("root")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["root", "alice", "bob", "carol", "dave"].map((u) => `('s1','${id(u)}',1)`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${BASE},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("root")}','owner1','s1'), ${["alice", "bob", "carol", "dave"].map((u) => `('${id(u)}','every','s1')`).join(",")}`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T}), ('vm','s1','Music','voice',1,${T})`);
  const queue = JSON.stringify([{ queue_item_id: "11111111-1111-4111-8111-111111111111", video_id: "aaaaaaaaaaa", title: "One", duration_seconds: 215,
    url: "https://www.youtube.com/watch?v=aaaaaaaaaaa", requested_by_user_id: id("alice"), requested_by_name: "alice" }]);
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES ('vm','s1','${queue}','off',3)`);
  const musicRows = () => anon(q(`SELECT channel_id,server_id,queue_json,repeat_mode,revision FROM music_sessions ORDER BY channel_id`));
  const presence = () => q(`SELECT username, status FROM users ORDER BY username`);

  // ================= SIGTERM and SIGINT with clients and a request in flight =================
  for (const [label, sig] of [["term", "STOP"], ["int", "INT"]]) {
    // The stream from this run's first line (boot) to its last.
    const mark = h.log().length;
    await h.restart();
    q(`UPDATE users SET status = 'offline'`);
    const ws = wsClients(h, port);
    const c = {};
    for (const u of ["alice", "bob", "carol", "dave"]) { c[u] = await ws.open(u); await sleep(400); }
    c.alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(800);
    c.bob.send({ op: "voice_join", d: { channel_id: "v1", is_muted: true, is_deafened: false } });
    await sleep(1500);
    const voiceBefore = (await call("GET", "/api/servers/s1/voice/states", undefined, as("alice"))).json?.data?.length ?? null;
    c.dave.end();
    await sleep(1000);
    const before = { presence: presence(), music: musicRows(), tables: h.tables() };
    const ends = {};
    for (const u of ["alice", "bob", "carol"]) {
      ends[u] = { socket: null };
      c[u].socket.on("end", () => { ends[u].socket ??= "fin"; });
      c[u].socket.on("error", (e) => { ends[u].socket ??= e.code; });
      c[u].take();
    }
    const slow = await rawConn(loginHead(label === "term" ? 1 : 2) + LOGIN_BODY.slice(0, 5));
    await sleep(500);
    livekitCalls.length = 0;
    const r = await stopWith(label, sig, async (t0) => {
      await sleep(1000);
      slow.sock.write(LOGIN_BODY.slice(5));
      const sentAt = Date.now() - t0;
      for (let i = 0; i < 60 && slow.ended === null; i++) await sleep(50);
      return { answer: answerOf(slow), sentAt };
    });
    await sleep(500);
    out[label] = { exit: r.exit, took: after(r), voiceStatesBefore: voiceBefore, inFlightAnswer: r.answer, records: r.records,
      stream: stream(h.log().slice(mark)),
      sockets: Object.fromEntries(Object.entries(ends).map(([u, e]) => [u, { closeFrame: c[u].closed, frames: c[u].take().map((f) => f.op).sort() }])),
      livekit: [...livekitCalls].sort(), presenceBefore: before.presence, presenceAfter: presence(),
      musicUnchanged: musicRows() === before.music, music: musicRows(), tablesBefore: before.tables, tablesAfter: h.tables() };
  }

  // ================= a second signal during the drain =================
  {
    const mark = h.log().length;
    await h.restart();
    const slow = await rawConn(loginHead(3) + LOGIN_BODY.slice(0, 5));
    await sleep(700);
    const r = await stopWith("second", "STOP", async (t0) => {
      await sleep(400);
      await h.signal("INT");
      await sleep(300);
      // docker stop is already waiting; a plain kill sends the second SIGTERM.
      await h.signal("TERM");
      await sleep(Math.max(0, 2000 - (Date.now() - t0)));
      const aliveAt2s = h.proc().exitCode === null;
      slow.sock.write(LOGIN_BODY.slice(5));
      const sentAt = Date.now() - t0;
      for (let i = 0; i < 100 && slow.ended === null; i++) await sleep(50);
      return { aliveAt2s, answer: answerOf(slow), sentAt };
    });
    out.second = { exit: r.exit, took: after(r), aliveWhileWaiting: r.aliveAt2s, answer: r.answer, records: r.records, stream: stream(h.log().slice(mark)) };
  }

  // ================= the drain's bound =================
  {
    const mark = h.log().length;
    await h.restart();
    const stuck = await rawConn(loginHead(4) + LOGIN_BODY.slice(0, 5));
    await sleep(700);
    const r = await stopWith("deadline", "STOP", async () => {
      await sleep(3000);
      return { aliveAt3s: h.proc().exitCode === null };
    });
    const rows = JSON.parse(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message LIKE 'HTTP shutdown%') t`) || "[]");
    out.deadline = { exit: r.exit, took: r.took, aliveAt3s: r.aliveAt3s, answer: answerOf(stuck), records: r.records, stream: stream(h.log().slice(mark)), appLogRows: rows };
  }

  // ================= the connections, seen inside the namespace =================
  out.sockets = {};
  for (const scenario of ["drain", "deadline", "fresh"]) {
    await h.restart();
    const probe = spawn("docker", ["run", "--rm", "-i", "--name", `hichat-w13-linux-probe${P}`, "--network", `container:${PG}`,
      "-v", `${fileURLToPath(new URL(".", import.meta.url))}:/parity:ro`, "node:22-bookworm-slim", "node", "/parity/tools/linux-stop-probe.mjs", String(P), scenario,
      JSON.stringify({ alice: users.alice.token, bob: users.bob.token })], { stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, MSYS_NO_PATHCONV: "1" } });
    let said = "";
    probe.stdout.on("data", (d) => { said += d; });
    const probeEnded = new Promise((r) => probe.once("exit", r));
    for (let i = 0; i < 300 && !said.includes("ready") && probe.exitCode === null; i++) await sleep(100);
    if (!said.includes("ready")) throw new Error(`probe ${scenario} not ready: ${said}`);
    const r = await stopWith(`sockets ${scenario}`, "STOP", async () => { probe.stdin.write("signalled\n"); return {}; });
    await probeEnded;
    const { rawMs, ...seen } = JSON.parse(said.trim().split("\n").pop());
    console.error(`sockets ${scenario} (ms): ${JSON.stringify(rawMs)}`);
    out.sockets[scenario] = { exit: r.exit, records: r.records, ...seen };
  }

  // ================= serving between the signal and the drain =================
  const lockServer = async () => {
    const locker = spawn("docker", ["exec", "-i", PG, "psql", "-U", "hichat_e2e", "-d", h.db, "-At"], { stdio: ["pipe", "pipe", "ignore"] });
    const closed = new Promise((res) => locker.on("close", res));
    let said = "";
    locker.stdout.on("data", (d) => { said += d; });
    locker.stdin.write("BEGIN;\nSELECT id FROM servers WHERE id = 's1' FOR UPDATE;\nSELECT 'locked';\n");
    for (let i = 0; i < 100 && !said.includes("locked"); i++) await sleep(100);
    return { release: () => locker.stdin.end("ROLLBACK;\n\\q\n"), closed };
  };
  const waiting = () => q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE 'UPDATE servers SET last_voice_activity%'`);
  const activitySet = () => q(`SELECT last_voice_activity IS NOT NULL FROM servers WHERE id='s1'`);
  const joinHeld = async () => {
    await h.restart();
    q(`UPDATE servers SET last_voice_activity = NULL WHERE id = 's1'`);
    const alice = await wsClients(h, port).open("alice");
    await sleep(500);
    const lock = await lockServer();
    alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(1000);
    return { lock, held: waiting() };
  };
  {
    const { lock, held } = await joinHeld();
    const fresh = async (path, headers = {}) => {
      let c;
      try { c = await rawConn(`GET ${path} HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\n${Object.entries(headers).map(([k, v]) => `${k}: ${v}\r\n`).join("")}\r\n`); } catch (e) { return `no connection: ${e.code}`; }
      for (let i = 0; i < 60 && !c.data.includes("\r\n\r\n"); i++) await sleep(50);
      const a = answerOf(c);
      c.sock.destroy();
      return a ? { ...a, code: /"code":"([^"]*)"/.exec(c.data)?.[1] ?? null } : `no answer (${c.ended ?? "open"})`;
    };
    const r = await stopWith("window", "STOP", async (t0) => {
      await sleep(1200);
      const during = { preview: await fresh(`/api/link-preview?url=${encodeURIComponent("https://example.com/window")}`, as("carol")), health: await fresh("/api/health"), alive: h.proc().exitCode === null };
      const releasedAt = Date.now() - t0;
      lock.release();
      return { during, releasedAt };
    });
    await lock.closed;
    out.window = { writeHeld: held, exit: r.exit, records: r.records, during: r.during, exitedAfterRelease: r.end.ms >= r.releasedAt, quickAfterRelease: r.end.ms - r.releasedAt < 3000, lastVoiceActivitySet: activitySet() };
  }
  {
    const { lock, held } = await joinHeld();
    const r = await stopWith("windowTimeout", "STOP", async () => { await sleep(8000); return { waitingAt8s: waiting() }; });
    lock.release();
    await lock.closed;
    await sleep(1500);
    const rows = JSON.parse(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message LIKE '%voice activity%' ORDER BY message) t`) || "[]");
    out.windowTimeout = { writeHeld: held, exit: r.exit, records: r.records, stopWithin: r.end.ms >= 3000 && r.end.ms <= 7500 ? "3-7.5 s" : `${r.end.ms} ms`,
      waitingAt8s: r.waitingAt8s, appLogs: rows, lastVoiceActivitySet: activitySet() };
  }

  // ================= a data export archive being built =================
  {
    // Kept across the restart: the files are on a volume of this run.
    const volume = `hichat-w13-linux-data${P}`;
    const docker = (args) => spawnSync("docker", args, { encoding: "utf8" });
    docker(["volume", "rm", "-f", volume]);
    const env = { UPLOAD_DIR: "/data/uploads", DATA_EXPORT_DIR: "/data/exports" }, extra = { dockerArgs: ["-v", `${volume}:/data`] };
    await h.restart(env, extra);
    q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c0','s1','general','text',2,${T})`);
    q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','c0','${id("alice")}','hi',${T})`);
    // Big enough that the build is still running when the stop comes.
    const SIZE = 480 * 1024 * 1024;
    const made0 = h.exec(`mkdir -p /data/uploads && head -c ${SIZE} /dev/zero | tr '\\0' Z > /data/uploads/big.bin && stat -c %s /data/uploads/big.bin`);
    if (made0.stdout.trim() !== String(SIZE)) throw new Error(`big.bin: ${made0.stdout} ${made0.stderr}`);
    q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a1','m1','big.bin','/api/uploads/big.bin',${SIZE},NULL,${T})`);
    const made = await call("POST", "/api/users/me/data-exports", undefined, as("alice"));
    const jobRow = () => q(`SELECT attachment_status, coalesce(attachment_error,'') FROM data_exports WHERE user_id='${id("alice")}'`);
    const ledger = () => q(`SELECT state, reserved_bytes > 0, lease_owner IS NULL, lease_until IS NULL FROM data_export_archive_reservations ORDER BY state`);
    let atSignal = null;
    for (let i = 0; i < 100; i++) { atSignal = jobRow(); if (!atSignal.startsWith("pending")) break; await sleep(20); }
    const r = await stopWith("archive", "STOP");
    const after = { job: jobRow(), ledger: ledger(), budgetConsistent: q(`SELECT reserved_bytes = COALESCE((SELECT SUM(reserved_bytes) FROM data_export_archive_reservations),0) FROM data_export_archive_budget`) };
    // The next start picks the job up again.
    await h.restart(env, extra);
    let final = null;
    for (let i = 0; i < 240; i++) { final = jobRow(); if (/^(ready|failed|unavailable)/.test(final)) break; await sleep(500); }
    out.archive = { created: made.status, atSignal, exit: r.exit, records: r.records, afterStop: after, afterNextStart: { job: final, ledger: ledger() } };
    await stopWith("archive, second", "STOP");
    for (let i = 0; i < 20 && docker(["volume", "rm", "-f", volume]).status !== 0; i++) await sleep(500);
  }

  // ================= a collection hanging on Hetzner =================
  {
    await h.restart();
    q(`UPDATE livekit_instances SET hetzner_server_id='4242'`);
    await stopWith("collector, before", "STOP");
    proxied.length = 0;
    await h.restart({ HETZNER_API_TOKEN: "parity-token", HTTPS_PROXY: `http://${HOST}:${P + 23}`, NO_PROXY: "" });
    for (let i = 0; i < 100 && !proxied.some((p) => p.line); i++) await sleep(100);
    const inFlight = proxied.filter((p) => p.line).map((p) => p.line);
    const r = await stopWith("collector", "STOP");
    await sleep(500);
    const rows = JSON.parse(anon(q(`SELECT coalesce(json_agg(t), '[]') FROM (SELECT level, category, message, component, metadata FROM app_logs WHERE message = 'hetzner API error') t`) || "[]"));
    out.collector = { exit: r.exit, records: r.records, connectInFlight: inFlight, quick: r.end.ms < 4000,
      proxyConnectionsClosed: proxied.filter((p) => p.line).every((p) => p.closedAt !== null), appLogRows: rows };
  }
} catch (e) {
  out.error = String(e?.stack ?? e);
}
console.error(`times (ms): ${JSON.stringify(times)}`);
fakeLk.close();
fakeProxy.close();
h.done(out);
