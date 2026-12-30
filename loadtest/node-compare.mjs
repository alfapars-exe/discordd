// Go vs Rust server load comparison without k6: one server binary on a fresh
// database of the shared test PostgreSQL (harness.mjs's e2e fixture), then
//   1. HTTP reads: CONCURRENCY workers, each as its own user, alternate
//      GET .../channels/t1/messages?limit=50 (300 seeded messages) and
//      GET /api/servers for HTTP_SECONDS;
//   2. WebSocket fan-out: RECEIVERS users connected over /ws (real ws-ticket
//      path), SENDERS of them POST a message every SEND_INTERVAL_MS (below the
//      10-per-5 s send limiter) for FANOUT_SECONDS; every receiver must get
//      every message_create. Latency = POST start to frame arrival.
// The server process is sampled every second (working set, CPU time).
// Prints one JSON object. Run once per binary on the same machine.
// Usage: node loadtest/node-compare.mjs <server-exe> <port> [label]
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER, Node >= 22 (global WebSocket).
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [exe, port, label = "server"] = process.argv.slice(2);
if (!exe || !port) throw new Error("usage: node-compare.mjs <server-exe> <port> [label]");
const cfg = {
  CONCURRENCY: Number(process.env.CONCURRENCY ?? 32),
  HTTP_SECONDS: Number(process.env.HTTP_SECONDS ?? 60),
  RECEIVERS: Number(process.env.RECEIVERS ?? 100),
  SENDERS: Number(process.env.SENDERS ?? 20),
  SEND_INTERVAL_MS: Number(process.env.SEND_INTERVAL_MS ?? 600),
  FANOUT_SECONDS: Number(process.env.FANOUT_SECONDS ?? 60),
  // Delivered events already in the outbox, as on a server that keeps seven
  // days of them.
  OUTBOX_ROWS: Number(process.env.OUTBOX_ROWS ?? 0),
};
const container = process.env.HICHAT_E2E_PG_CONTAINER;
if (!container) throw new Error("set HICHAT_E2E_PG_CONTAINER");
const root = fileURLToPath(new URL("..", import.meta.url));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const hr = () => Number(process.hrtime.bigint()) / 1e6;

// ---- database and server ----
const runId = `run-${Math.floor(Date.now() / 1000)}-${process.pid}-${randomBytes(8).toString("hex")}`;
const runDir = join(root, "e2e", ".tmp", runId);
mkdirSync(join(runDir, "bin"), { recursive: true });
writeFileSync(join(runDir, "owner.json"), JSON.stringify({ pid: process.pid }));
const fixture = join(runDir, "bin", "fx.exe");
const fxEnv = { ...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
let server = null, sampler = null, created = false;
process.on("exit", () => {
  if (sampler) try { sampler.kill(); } catch {}
  if (server) spawnSync("taskkill", ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" });
  if (created) spawnSync(fixture, ["drop", runDir, runId], { env: fxEnv, stdio: "ignore" });
  rmSync(runDir, { recursive: true, force: true });
});
process.on("SIGINT", () => process.exit(130));
if (spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
if (c.status !== 0) throw new Error(c.stderr);
created = true;
const url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
const q = (sql) => {
  const r = spawnSync("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1"], { input: sql, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
  return r.stdout.trim();
};
const base = `http://127.0.0.1:${port}`;
const fd = openSync(join(runDir, "server.log"), "a");
server = spawn(resolve(exe), [], { cwd: runDir, env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: String(port), DATABASE_URL: url,
  JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
  LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development",
  LOG_LEVEL: "warn", LOG_FORMAT: "text" }, stdio: ["ignore", fd, fd] });
closeSync(fd);
for (let i = 0; ; i++) {
  try { if ((await fetch(`${base}/api/health`)).ok) break; } catch {}
  if (i > 400) throw new Error("not healthy");
  await sleep(250);
}

// ---- process sampling (working set bytes, CPU ms) every second ----
const samples = [];
sampler = spawn("powershell", ["-NoProfile", "-Command",
  `while ($true) { $p = Get-Process -Id ${server.pid} -ErrorAction SilentlyContinue; if (-not $p) { break }; "$([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()) $($p.WorkingSet64) $($p.PeakWorkingSet64) $([int64]$p.TotalProcessorTime.TotalMilliseconds) $($p.Threads.Count) $($p.HandleCount)"; Start-Sleep -Milliseconds 1000 }`], { stdio: ["ignore", "pipe", "ignore"] });
let sbuf = "";
sampler.stdout.on("data", (d) => {
  sbuf += d;
  const lines = sbuf.split(/\r?\n/); sbuf = lines.pop();
  for (const l of lines) { const [t, ws, peak, cpu, threads, handles] = l.trim().split(" ").map(Number); if (t) samples.push({ t, ws, peak, cpu, threads, handles }); }
});
const phase = (from, to) => {
  const s = samples.filter((x) => x.t >= from && x.t <= to);
  if (s.length < 2) return null;
  let peakCpu = 0;
  for (let i = 1; i < s.length; i++) peakCpu = Math.max(peakCpu, (s[i].cpu - s[i - 1].cpu) / (s[i].t - s[i - 1].t) * 100);
  return { samples: s.length, peakWorkingSetMB: +(Math.max(...s.map((x) => x.ws)) / 2 ** 20).toFixed(1), endWorkingSetMB: +(s.at(-1).ws / 2 ** 20).toFixed(1),
    cpuSeconds: +((s.at(-1).cpu - s[0].cpu) / 1000).toFixed(2), avgCpuPercentOfOneCore: +((s.at(-1).cpu - s[0].cpu) / (s.at(-1).t - s[0].t) * 100).toFixed(1),
    peakCpuPercentOfOneCore: +peakCpu.toFixed(1), peakThreads: Math.max(...s.map((x) => x.threads)), peakHandles: Math.max(...s.map((x) => x.handles)) };
};
// Averages of each full minute, for a long run: what grows and what stays.
const perMinute = () => {
  const out = [];
  for (const x of samples) (out[Math.floor((x.t - samples[0].t) / 60000)] ??= []).push(x);
  const avg = (s, f) => s.reduce((a, x) => a + f(x), 0) / s.length;
  return out.slice(0, -1).map((s) => ({ workingSetMB: +(avg(s, (x) => x.ws) / 2 ** 20).toFixed(1), handles: Math.round(avg(s, (x) => x.handles)), threads: Math.round(avg(s, (x) => x.threads)) }));
};
// p50 and p95 of each quarter of a phase; the values are in time order.
const quarters = (a) => [0, 1, 2, 3].map((i) => { const s = a.slice(Math.floor(a.length * i / 4), Math.floor(a.length * (i + 1) / 4)); return [pct(s, 50), pct(s, 95)]; });
const pct = (arr, p) => { if (!arr.length) return null; const s = [...arr].sort((a, b) => a - b); return +s[Math.min(s.length - 1, Math.ceil(p / 100 * s.length) - 1)].toFixed(2); };
// No spread over the samples: a fan-out phase records 100k+ of them.
const dist = (arr) => ({ n: arr.length, p50: pct(arr, 50), p95: pct(arr, 95), p99: pct(arr, 99), max: arr.length ? +arr.reduce((a, b) => (b > a ? b : a), -Infinity).toFixed(2) : null, mean: arr.length ? +(arr.reduce((a, b) => a + b, 0) / arr.length).toFixed(2) : null });

// ---- seed: users (real register), server, channel, history ----
const call = async (method, path, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { "Content-Type": "application/json", ...headers }, body });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json };
};
const nUsers = Math.max(cfg.RECEIVERS, cfg.CONCURRENCY);
const users = [];
const tSeed = Date.now();
for (let i = 0; i < nUsers; i += 10) {
  await Promise.all(Array.from({ length: Math.min(10, nUsers - i) }, async (_, k) => {
    const n = i + k;
    const ip = `198.18.${Math.floor(n / 250)}.${(n % 250) + 1}`;
    const r = await call("POST", "/api/auth/register", JSON.stringify({ username: `load${n}`, password: "password123", email: `load${n}@x.io` }), { "X-Forwarded-For": ip });
    if (!r.json?.data?.access_token) throw new Error(`register ${n}: ${r.status}`);
    users[n] = { id: r.json.data.user.id, token: r.json.data.access_token, ip };
  }));
}
const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5;
q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Load','${users[0].id}');
INSERT INTO server_members(server_id,user_id) VALUES ${users.map((u) => `('s1','${u.id}')`).join(",")};
INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0),('own','s1','Owner','#FF0000',9,512,0,1,1);
INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${users[0].id}','own','s1'),${users.map((u) => `('${u.id}','every','s1')`).join(",")};
INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0);
INSERT INTO messages(id,channel_id,user_id,content,created_at) SELECT 'h'||g,'t1','${users[1].id}','history message number '||g||' with some text to serialise', now() - make_interval(secs => 400-g) FROM generate_series(1,300) g;`);
const auth = (u) => ({ Authorization: `Bearer ${u.token}` });
// The seeded history goes through the delivery outbox too: let it publish
// before anything connects, so the fan-out phase measures only its own sends.
for (let i = 0; i < 600 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(200);
if (cfg.OUTBOX_ROWS) q(`INSERT INTO channel_delivery_outbox(channel_id,channel_sequence,message_id,op,payload,published_at)
 SELECT 't1',last_event_sequence+g,'old'||g,'message_create',jsonb_build_object('id','old'||g,'content',repeat('x',200)),now() FROM channels,generate_series(1,${cfg.OUTBOX_ROWS}) g WHERE id='t1';
UPDATE channels SET last_event_sequence=last_event_sequence+${cfg.OUTBOX_ROWS} WHERE id='t1'; ANALYZE channel_delivery_outbox;`);
const seedMs = Date.now() - tSeed;
// One warm-up request per endpoint.
await call("GET", "/api/servers/s1/channels/t1/messages?limit=50", undefined, auth(users[0]));
await call("GET", "/api/servers", undefined, auth(users[0]));

// ---- 1. HTTP reads ----
const http = { latMs: { messages: [], servers: [] }, status: {}, errors: 0 };
const tHttp0 = Date.now();
const httpEnd = hr() + cfg.HTTP_SECONDS * 1000;
await Promise.all(Array.from({ length: cfg.CONCURRENCY }, async (_, w) => {
  const u = users[w];
  for (let i = 0; hr() < httpEnd; i++) {
    const kind = (i + w) % 2 === 0 ? "messages" : "servers";
    const path = kind === "messages" ? "/api/servers/s1/channels/t1/messages?limit=50" : "/api/servers";
    const t0 = hr();
    try {
      const r = await fetch(base + path, { headers: auth(u) });
      await r.arrayBuffer();
      http.latMs[kind].push(hr() - t0);
      http.status[r.status] = (http.status[r.status] ?? 0) + 1;
      if (r.status !== 200) http.errors++;
    } catch { http.errors++; }
  }
}));
const tHttp1 = Date.now();
const httpTotal = http.latMs.messages.length + http.latMs.servers.length;
const httpResult = {
  seconds: (tHttp1 - tHttp0) / 1000, requests: httpTotal, throughputRps: +(httpTotal / ((tHttp1 - tHttp0) / 1000)).toFixed(1),
  errors: http.errors, status: http.status, latencyMs: { all: dist([...http.latMs.messages, ...http.latMs.servers]), messagesList: dist(http.latMs.messages), serversList: dist(http.latMs.servers) },
  process: null,
};
await sleep(2000);
httpResult.process = phase(tHttp0, tHttp1 + 1500);

// ---- 2. WebSocket fan-out ----
const tWs0 = Date.now();
const receivers = users.slice(0, cfg.RECEIVERS);
const connectMs = [];
const pending = new Map(); // nonce -> send start (hr)
const deliveryMs = [];
let deliveries = 0, unexpected = 0, wsErrors = 0, wsClosed = 0;
const perReceiver = new Map();
const sockets = [];
for (let i = 0; i < receivers.length; i += 20) {
  await Promise.all(receivers.slice(i, i + 20).map(async (u) => {
    const t0 = hr();
    const t = await call("POST", "/api/auth/ws-ticket", "", { ...auth(u), "X-Forwarded-For": u.ip });
    const ticket = t.json?.data?.ticket;
    if (!ticket) throw new Error(`ticket ${t.status}`);
    await new Promise((res, rej) => {
      const ws = new WebSocket(`ws://127.0.0.1:${port}/ws?ticket=${encodeURIComponent(ticket)}`);
      ws.onopen = () => { connectMs.push(hr() - t0); sockets.push(ws); res(); };
      ws.onerror = () => { wsErrors++; rej(new Error("ws error")); };
      ws.onclose = () => { wsClosed++; };
      perReceiver.set(u.id, 0);
      ws.onmessage = (ev) => {
        const now = hr();
        let f; try { f = JSON.parse(ev.data); } catch { return; }
        if (f.op !== "message_create") return;
        const nonce = f.d?.content;
        const start = pending.get(nonce);
        if (start === undefined) { unexpected++; if (process.env.DEBUG_FRAMES && unexpected < 3) console.error(String(ev.data).slice(0, 600)); return; }
        deliveries++; deliveryMs.push(now - start);
        perReceiver.set(u.id, perReceiver.get(u.id) + 1);
      };
    });
  }));
}
const heartbeat = setInterval(() => { for (const s of sockets) try { s.send(JSON.stringify({ op: "heartbeat" })); } catch {} }, 20000);
await sleep(1000);
const tFan0 = Date.now();
const sendMs = [], sendStatus = {};
let sent = 0, sendErrors = 0;
const fanEnd = hr() + cfg.FANOUT_SECONDS * 1000;
await Promise.all(Array.from({ length: cfg.SENDERS }, async (_, s) => {
  const u = receivers[s];
  await sleep(s * cfg.SEND_INTERVAL_MS / cfg.SENDERS);
  for (let i = 0; hr() < fanEnd; i++) {
    const next = hr() + cfg.SEND_INTERVAL_MS;
    const nonce = `n-${s}-${i}-${randomBytes(4).toString("hex")}`;
    const t0 = hr();
    pending.set(nonce, t0);
    try {
      const r = await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: nonce }), auth(u));
      sendMs.push(hr() - t0);
      sendStatus[r.status] = (sendStatus[r.status] ?? 0) + 1;
      if (r.status === 201 || r.status === 200) sent++; else { sendErrors++; pending.delete(nonce); }
    } catch { sendErrors++; pending.delete(nonce); }
    const wait = next - hr();
    if (wait > 0) await sleep(wait);
  }
}));
const tFan1 = Date.now();
// Let the outbox drain.
const expected = () => sent * receivers.length;
for (let i = 0; i < 100 && deliveries < expected(); i++) await sleep(100);
const drainMs = Date.now() - tFan1;
clearInterval(heartbeat);
const closedEarly = wsClosed;
for (const s of sockets) try { s.close(); } catch {}
await sleep(1500);
const counts = [...perReceiver.values()];
const fanResult = {
  receivers: receivers.length, senders: cfg.SENDERS, seconds: (tFan1 - tFan0) / 1000, connectLatencyMs: dist(connectMs),
  messagesSent: sent, sendErrors, sendStatus, sendThroughputPerSec: +(sent / ((tFan1 - tFan0) / 1000)).toFixed(1), sendLatencyMs: dist(sendMs),
  deliveriesExpected: expected(), deliveries, missing: expected() - deliveries, unexpectedFrames: unexpected, deliveryThroughputPerSec: +(deliveries / ((tFan1 - tFan0 + drainMs) / 1000)).toFixed(1),
  fanoutLatencyMs: dist(deliveryMs), receiverMin: counts.reduce((a, b) => Math.min(a, b), Infinity), receiverMax: counts.reduce((a, b) => Math.max(a, b), 0), wsErrors, wsClosedEarly: closedEarly, drainMs,
  process: phase(tWs0, Date.now()),
};
const all = phase(0, Date.now());
const out = { label, exe: resolve(exe), config: cfg, seedMs, http: httpResult, fanout: fanResult,
  process: all && { peakWorkingSetMB: all.peakWorkingSetMB, peakWorkingSetReportedMB: +(Math.max(...samples.map((x) => x.peak)) / 2 ** 20).toFixed(1), cpuSecondsTotal: all.cpuSeconds, peakThreads: all.peakThreads, peakHandles: all.peakHandles },
  trend: { perMinute: perMinute(), fanoutP50P95ByQuarter: quarters(deliveryMs), sendP50P95ByQuarter: quarters(sendMs) } };
console.log(JSON.stringify(out, null, 1));
process.exit(0);
