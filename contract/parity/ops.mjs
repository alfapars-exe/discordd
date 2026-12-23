// The three operational background services on a fresh database: the
// runtime stats logger and its runtime_telemetry rows, the backup service
// as it behaves on PostgreSQL, and the Hetzner Cloud metrics source.
//
// Nothing here leaves the machine. LiveKit is a local HTTP server that only
// serves /metrics. `hf` is a stub first on PATH that records its arguments
// and environment. The Hetzner API endpoint is a constant in hcloud-go, so
// neither server can be pointed at a fake API; instead HTTPS_PROXY names a
// local proxy that records every CONNECT and refuses it, which shows what
// each server tries to reach and how it reports the failure.
//
// Scenarios (third argument, default "main"); run each once per server and
// diff. The backup service waits five minutes before its first cycle and
// the telemetry purge runs on the 24th tick, so these take a while:
//   main      no HF_TOKEN / HETZNER_API_TOKEN first (what the stats logger
//             samples in its first minute, the disabled lines, no outbound
//             attempt), then with both: the Hetzner attempts of the
//             collector and of the admin live-metrics route, the telemetry
//             upsert, a failed telemetry insert, and one successful backup
//             cycle (about 7 minutes)
//   hf-fail   `hf` exits 3: the "backup step failed" row (about 6 minutes)
//   no-source the uploads directory is gone: `hf` is not run
//   workdir   BACKUP_WORKDIR cannot be made: the cycle ends there
//   no-hf     no `hf` on PATH
//   purge     TELEMETRY_RETENTION_DAYS=2 and seeded old rows, read after
//             the 24th tick (about 26 minutes)
// Usage: node contract/parity/ops.mjs <server-exe> <port> [scenario]
// Uses <port>, <port>+1 (fake LiveKit) and <port>+2 (fake proxy).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import net from "node:net";
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, scenario = "main"] = process.argv.slice(2);
const P = Number(port);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- the fake LiveKit: /metrics only.
const METRICS = ["go_goroutines 42", "process_resident_memory_bytes 1.5e+06", "livekit_room_total 2", "livekit_participant_total 5",
  "livekit_packet_bytes{direction=\"incoming\"} 1000", "livekit_packet_bytes{direction=\"outgoing\"} 2000", "process_cpu_seconds_total 12.5", ""].join("\n");
const lkCalls = [];
// The scrape's request head as it came (Host's port masked): Go writes
// Host, User-Agent and Accept-Encoding: gzip, nothing else.
const lkHeads = [];
const fakeLk = http.createServer((req, res) => {
  lkCalls.push(`${req.method} ${req.url}`);
  const raw = [];
  for (let i = 0; i < req.rawHeaders.length; i += 2) raw.push(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}`.replace(/^(Host: 127\.0\.0\.1):\d+$/, "$1:LK"));
  lkHeads.push(`${req.method} ${req.url} HTTP/${req.httpVersion} | ${raw.join(" | ")}`);
  if (req.url === "/metrics") { res.writeHead(200, { "Content-Type": "text/plain" }); res.end(METRICS); return; }
  res.writeHead(404); res.end();
});
await new Promise((r) => fakeLk.listen(P + 1, "127.0.0.1", r));
const LK = `ws://127.0.0.1:${P + 1}`;
// A port in this script's range with nothing listening.
const DEAD_LK = `ws://127.0.0.1:${P + 3}`;

// ---- the fake proxy: records the request line and refuses.
const proxied = [];
const fakeProxy = net.createServer((sock) => {
  let buf = "";
  sock.on("error", () => {});
  sock.on("data", (d) => {
    buf += d.toString("latin1");
    if (!buf.includes("\r\n\r\n")) return;
    const lines = buf.split("\r\n");
    proxied.push({ line: lines[0], host: lines.find((l) => /^host:/i.test(l)) ?? null, head: lines.slice(1).filter((l) => l !== "") });
    sock.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
  });
});
await new Promise((r) => fakeProxy.listen(P + 2, "127.0.0.1", r));
const PROXY = `http://127.0.0.1:${P + 2}`;

const h = await open(exe, port);
const { q, call, users, as } = h;
const ws = wsClients(h, port);

// ---- the `hf` stub.
const stubs = join(h.runDir, "stubs");
mkdirSync(stubs, { recursive: true });
const hfRecord = join(h.runDir, "hf-record.jsonl");
writeFileSync(join(stubs, "hf-stub.mjs"), [
  "import { appendFileSync, writeSync } from 'node:fs';",
  "appendFileSync(process.env.HF_STUB_RECORD, JSON.stringify({ argv: process.argv.slice(2), token: process.env.HF_TOKEN ?? null, xet: process.env.HF_XET_HIGH_PERFORMANCE ?? null }) + '\\n');",
  "writeSync(1, 'stub out\\n'); writeSync(2, 'stub err token=abc123\\n');",
  "process.exit(Number(process.env.HF_STUB_EXIT ?? '0'));", ""].join("\n"));
writeFileSync(join(stubs, "hf.cmd"), "@echo off\r\nnode \"%~dp0hf-stub.mjs\" %*\r\nexit /b %ERRORLEVEL%\r\n");
const nodeDir = dirname(process.execPath);
const windir = process.env.SystemRoot ?? "C:\\Windows";
// The stub directory first. Whatever `hf` the machine has is never reached:
// the PATH given to the server holds the stub, node and the system only.
const PATH_WITH_HF = [stubs, nodeDir, join(windir, "System32"), windir].join(";");
const PATH_WITHOUT_HF = [nodeDir, join(windir, "System32"), windir].join(";");
for (const dir of PATH_WITHOUT_HF.split(";")) {
  for (const ext of ["", ".exe", ".cmd", ".bat", ".com"]) if (existsSync(join(dir, `hf${ext}`))) throw new Error(`an hf program in ${dir}: refusing to run`);
}
const hfCalls = () => (existsSync(hfRecord) ? readFileSync(hfRecord, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
const BACKUP_ENV = { HF_TOKEN: "hf_parity_token", HF_BUCKET: "parity/bucket", HF_STUB_RECORD: hfRecord, PATH: PATH_WITH_HF, Path: PATH_WITH_HF,
  BACKUP_WORKDIR: join(h.runDir, "backup-work", "deep") };

// ---- helpers
const waitFor = async (what, fn, ms, step = 2000) => {
  for (const end = Date.now() + ms; ;) {
    const v = fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(step);
  }
};
const telemetry = () => JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.bucket_at), '[]') FROM runtime_telemetry t`) || "[]");
// The run directory first: its name holds an id that anon would relabel.
// (Backslashes are doubled once per JSON layer the text sits in.)
const mask = (s) => h.anon([4, 2, 1].reduce((t, n) => t.split(h.runDir.replaceAll("\\", "\\".repeat(n))).join("RUN"), s).split(h.runDir.replaceAll("\\", "/")).join("RUN"))
  .split(`127.0.0.1:${P + 1}`).join("FAKE_LK").split(`127.0.0.1:${P + 3}`).join("DEAD_LK");
// app_logs rows of the given messages, in message order then metadata.
const appRows = (messages) => JSON.parse(mask(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata), '[]') FROM (
  SELECT level, category, user_id, server_id, message, metadata, request_id, event_code, component, error_kind, occurrence_count
  FROM app_logs WHERE message IN (${messages.map((m) => `'${m}'`).join(",")})) t`) || "[]"));
// Which of the given texts the process log holds. (The two servers lay
// their process log lines out differently; the messages and attribute
// values are what is compared.)
const logHas = (texts) => Object.fromEntries(texts.map((t) => [t, h.log().includes(t)]));
// The backup service's process log: its messages, and the DSN it printed
// (the run's database name masked).
const backupLog = () => ({
  ...logHas(["disabled (HF_TOKEN not set)", "bucket=parity/bucket", "interval=1h0m0s", "cycle start", "db_only=false",
    "db snapshot skipped: remote DSN, upstream is already persistent", "source dir missing, skipping", "uploads sync ok", "cycle complete",
    "hf_parity_token"]),
  dsn: [...new Set([...h.log().matchAll(/dsn="?([^"\s]+)"?/g)].map((m) => m[1].replace(/\/hichat_e2e_[^?]*\?/, "/DB?")))],
});

const out = {};
try {
  await h.register(["root", "alice"]);
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${users.root.id}'`);
  const adm = async (method, path, body) => {
    const r = await call(method, `/api/admin${path}`, body === undefined ? undefined : JSON.stringify(body), as("root"));
    return { status: r.status, json: r.json };
  };

  if (scenario === "main") {
    // ================= without HF_TOKEN and HETZNER_API_TOKEN =================
    await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789",
      ALLOW_LIVEKIT_INSTANCE_CREATION: "true", HTTPS_PROXY: PROXY, NO_PROXY: "", TELEMETRY_RETENTION_DAYS: "soon", BACKUP_DAILY_KEEP: "0" });
    // A fixed set of requests, all inside the logger's first minute.
    const lkA = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
    const made = [];
    made.push(await adm("PATCH", `/livekit-instances/${lkA}`, { hetzner_server_id: "4242" }));
    q(`UPDATE livekit_instances SET hetzner_server_id='4242' WHERE id='${lkA}'`);
    for (const hid of ["4243", "abc", ""]) made.push(await adm("POST", "/livekit-instances", { url: LK, api_key: "k2", api_secret: "s2", max_servers: 3, is_platform_managed: true, hetzner_server_id: hid }));
    out.instancesMade = made.map((r) => [r.status, r.json?.data?.hetzner_server_id ?? null]);
    const byHetzner = (hid) => q(`SELECT id FROM livekit_instances WHERE hetzner_server_id='${hid}' ORDER BY created_at LIMIT 1`);
    const [lkB, lkC, lkD] = [byHetzner("4243"), byHetzner("abc"), q(`SELECT id FROM livekit_instances WHERE hetzner_server_id='' AND id <> '${lkA}' LIMIT 1`)];
    // B's LiveKit is down: with Hetzner unreachable too, nothing answers.
    q(`UPDATE livekit_instances SET url='${DEAD_LK}' WHERE id='${lkB}'`);
    const instances = { A: lkA, B: lkB, C: lkC, D: lkD };
    const liveMetrics = async () => {
      const r = {};
      for (const [name, id] of Object.entries(instances)) {
        const m = await adm("GET", `/livekit-instances/${id}/metrics`);
        r[name] = { status: m.status, body: m.json?.data ? { ...m.json.data, fetched_at: typeof m.json.data.fetched_at } : m.json };
      }
      return r;
    };
    out.noToken = { metrics: await liveMetrics() };
    out.noToken.statuses = [
      (await call("GET", "/api/version")).status,
      (await call("GET", "/api/ready")).status,
      (await call("GET", "/api/nope")).status,
      (await call("GET", "/not-an-api-path")).status,
      (await call("GET", "/api/gifs/trending", undefined, as("alice"))).status, // 503: no GIF key
      (await call("GET", "/api/users/me", undefined, as("alice"))).status,
      (await call("GET", "/api/users/me")).status,
      (await call("POST", "/api/auth/login", "{")).status,
    ];
    // WebSocket ops: 4 heartbeats (dispatched), 2 unknown ops (not
    // counted), 8 game_join_offer in a burst (3 pass the limiter, 5 drop).
    const sock = await ws.open("alice");
    for (let i = 0; i < 4; i++) sock.send({ op: "heartbeat" });
    for (let i = 0; i < 2; i++) sock.send({ op: "parity_unknown" });
    for (let i = 0; i < 8; i++) sock.send({ op: "game_join_offer", d: {} });
    await sleep(1500);

    const rows = await waitFor("the first runtime_telemetry row", () => { const t = telemetry(); return t.length ? t : null; }, 90000);
    const row = rows[0];
    const diag = JSON.parse(row.diagnostics);
    const nowUtc = Date.now();
    const bucketMs = Date.parse(`${row.bucket_at.replace(" ", "T")}Z`);
    const routes = Object.fromEntries(Object.entries(diag.http_routes).filter(([k]) => k !== "GET /api/health").map(([k, v]) => [k, {
      requests: v.requests, http_5xx: v.http_5xx, keys: Object.keys(v).join(","),
      quantiles: [v.p50_ms_upper, v.p95_ms_upper, v.p99_ms_upper].every((n) => [25, 50, 100, 250, 500, 1000, 2000, 5000, 10000, 30000, 60000, -1].includes(n)) && v.p50_ms_upper !== 0 }]));
    const health = diag.http_routes["GET /api/health"]?.requests ?? 0;
    out.firstRow = {
      columns: Object.keys(row).join(","),
      bucketShape: /^\d{4}-\d\d-\d\d \d\d:\d\d:00$/.test(row.bucket_at),
      bucketRecent: Math.abs(nowUtc - bucketMs) < 180000,
      goroutines: row.goroutines > 0 ? "positive" : row.goroutines,
      heap_alloc_bytes: row.heap_alloc_bytes > 100000 ? "positive" : row.heap_alloc_bytes,
      online_users: row.online_users,
      db_open_conns: row.db_open_conns > 0 ? "positive" : row.db_open_conns,
      poolAddsUp: row.db_open_conns === row.db_in_use + row.db_idle,
      db_wait_count: row.db_wait_count >= 0 ? "non-negative" : row.db_wait_count,
      ws_dispatch_total: row.ws_dispatch_total,
      ws_rate_limit_drops_total: row.ws_rate_limit_drops_total,
      httpRequestsWithoutHealth: row.http_requests - health,
      healthCounted: health > 0,
      http_5xx: row.http_5xx,
      latencies: row.http_max_latency_ms >= 0 && row.http_avg_latency_ms > 0 && row.http_avg_latency_ms <= row.http_max_latency_ms + 1,
      diagnosticsKeys: Object.keys(diag).join(","),
      appLogKeys: Object.keys(diag.app_log).join(","),
      appLogFixed: [diag.app_log.error_capacity, diag.app_log.normal_capacity, diag.app_log.retention_days],
      db_max_open: diag.db_max_open,
      waitDeltas: [diag.db_wait_count_delta, diag.db_wait_duration_ms_delta].every((n) => Number.isInteger(n) && n >= 0),
      routes,
    };
    out.noToken.proxied = proxied.splice(0);
    out.noToken.log = logHas(["disabled (HF_TOKEN not set)", "Hetzner Cloud API enabled", "ignoring invalid TELEMETRY_RETENTION_DAYS", "ignoring invalid BACKUP_DAILY_KEEP"]);
    out.noToken.hetznerRows = appRows(["hetzner API error"]);
    out.noToken.hfCalls = hfCalls();
    ws.closeAll();

    // ================= with both tokens =================
    q(`DELETE FROM livekit_metrics_history`);
    // Rows already in the buckets the next minutes will write: an insert
    // replaces the minute's row.
    q(`INSERT INTO runtime_telemetry (bucket_at, goroutines, heap_alloc_bytes, online_users, db_open_conns, db_in_use, db_idle, db_wait_count,
        ws_dispatch_total, ws_rate_limit_drops_total, http_requests, http_5xx, http_max_latency_ms, http_avg_latency_ms, diagnostics)
       SELECT to_char(date_trunc('minute', now() AT TIME ZONE 'UTC') + make_interval(mins => g), 'YYYY-MM-DD HH24:MI:SS'), -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 'seeded'
       FROM generate_series(1, 30) g ON CONFLICT (bucket_at) DO NOTHING`);
    const seeded = Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines = -1`));
    const total = Number(q(`SELECT count(*) FROM runtime_telemetry`));
    const started = Date.now();
    await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789",
      ALLOW_LIVEKIT_INSTANCE_CREATION: "true", HTTPS_PROXY: PROXY, NO_PROXY: "", HETZNER_API_TOKEN: "parity-token", ...BACKUP_ENV });
    // The collector's first pass, at startup.
    await waitFor("the collector's first pass", () => Number(q(`SELECT count(*) FROM livekit_metrics_history`)) >= 4, 30000, 500);
    await sleep(1000);
    const name = (id) => Object.entries(instances).find(([, v]) => v === id)?.[0] ?? id;
    out.collector = {
      rows: q(`SELECT instance_id, room_count, participant_count, memory_bytes, goroutines, bytes_in, bytes_out, cpu_pct, bandwidth_in_bps, bandwidth_out_bps, available
               FROM livekit_metrics_history ORDER BY instance_id`).split("\n").map((l) => { const [id, ...rest] = l.split("|"); return `${name(id)}|${rest.join("|")}`; }).sort(),
      proxied: proxied.splice(0).sort((a, b) => a.line.localeCompare(b.line)),
    };
    out.withToken = { metrics: await liveMetrics(), proxied: proxied.splice(0) };
    await waitFor("the collector's error rows", () => appRows(["hetzner API error"]).length >= 3, 20000, 500);
    const hetznerRows = appRows(["hetzner API error"]);
    // The text after the request is the transport's own (the proxy's
    // refusal: net/http's "Forbidden"), compared as it is since w13.
    out.withToken.hetznerRows = hetznerRows.map((r) => {
      const m = JSON.parse(r.metadata);
      for (const [k, v] of Object.entries(instances)) if (m.instance_id === v) m.instance_id = k;
      return { ...r, metadata: m };
    }).sort((a, b) => JSON.stringify(a.metadata).localeCompare(JSON.stringify(b.metadata)));

    // The first tick replaces one seeded row and adds none.
    await waitFor("the first tick", () => Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines = -1`)) < seeded, 100000);
    out.upsert = { replaced: seeded - Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines = -1`)), added: Number(q(`SELECT count(*) FROM runtime_telemetry`)) - total,
      diagnosticsRewritten: q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines <> -1 AND diagnostics = 'seeded'`) };
    // A tick that cannot write: for one minute the table refuses the row.
    q(`ALTER TABLE runtime_telemetry ADD CONSTRAINT parity_block CHECK (goroutines < 0) NOT VALID`);
    await waitFor("the failed insert", () => appRows(["runtime telemetry insert failed"]).length > 0, 100000);
    q(`ALTER TABLE runtime_telemetry DROP CONSTRAINT parity_block`);
    out.insertFailed = appRows(["runtime telemetry insert failed", "runtime telemetry purge failed"]);
    const before = Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines = -1`));
    await waitFor("a tick after the failure", () => Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines = -1`)) < before, 100000);
    out.recovered = true;

    // The backup cycle, five minutes after start.
    await waitFor("the backup cycle", () => appRows(["backup cycle complete"]).length > 0, 420000, 3000);
    out.backup = {
      afterMinutes: Math.round((Date.now() - started) / 60000),
      rows: appRows(["backup cycle started", "backup cycle complete", "backup step failed"]),
      hfCalls: hfCalls().map((c) => JSON.parse(mask(JSON.stringify(c)))),
      workDir: existsSync(BACKUP_ENV.BACKUP_WORKDIR) && statSync(BACKUP_ENV.BACKUP_WORKDIR).isDirectory(),
      log: backupLog(),
    };
    out.withToken.log = logHas(["Hetzner Cloud API enabled", "disabled (HF_TOKEN not set)"]);
    out.lkCalls = [...new Set(lkCalls)];
    out.lkHeads = [...new Set(lkHeads)];
  } else if (scenario === "purge") {
    // Seeded rows around the two-day cutoff; the purge runs on tick 24.
    const at = (hours) => `to_char((now() AT TIME ZONE 'UTC') - interval '${hours} hours', 'YYYY-MM-DD HH24:MI:SS')`;
    q(`DELETE FROM runtime_telemetry`);
    for (const [hours, tag] of [[72, "3d"], [49, "49h"], [47, "47h"], [24, "1d"]]) {
      q(`INSERT INTO runtime_telemetry (bucket_at, goroutines, heap_alloc_bytes, online_users, db_open_conns, db_in_use, db_idle, db_wait_count,
          ws_dispatch_total, ws_rate_limit_drops_total, http_requests, http_5xx, http_max_latency_ms, http_avg_latency_ms, diagnostics)
         VALUES (${at(hours)}, -1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, '${tag}')`);
    }
    const kept = () => q(`SELECT string_agg(diagnostics, ',' ORDER BY bucket_at) FROM runtime_telemetry WHERE goroutines = -1`);
    const ticks = () => Number(q(`SELECT count(*) FROM runtime_telemetry WHERE goroutines <> -1`));
    await h.restart({ TELEMETRY_RETENTION_DAYS: "2" });
    // Not on every tick: after several minutes everything is still there.
    await waitFor("tick 5", () => ticks() >= 5, 400000, 5000);
    out.afterFiveTicks = kept();
    await waitFor("tick 23", () => ticks() >= 23, 1500000, 10000);
    out.afterTick23 = kept();
    await waitFor("the purge", () => kept() !== out.afterTick23, 200000, 5000);
    out.afterPurge = { kept: kept(), ticks: ticks() };
    out.log = logHas(["runtime telemetry purged"]);
    // The line's attributes (the two servers lay the line itself out
    // differently).
    out.purgeLine = h.log().split(/\r?\n/).filter((l) => l.includes("runtime telemetry purged"))
      .map((l) => [/\bcount=(\d+)/.exec(l)?.[1] ?? null, /\bretention_days=(\d+)/.exec(l)?.[1] ?? null]);
  } else {
    // ================= one backup cycle, one way it can go =================
    const env = { ...BACKUP_ENV };
    const uploads = join(h.runDir, "uploads-here");
    env.UPLOAD_DIR = uploads;
    if (scenario === "hf-fail") env.HF_STUB_EXIT = "3";
    else if (scenario === "workdir") {
      writeFileSync(join(h.runDir, "blocker"), "a file where the work directory should go");
      env.BACKUP_WORKDIR = join(h.runDir, "blocker", "under", "it");
    } else if (scenario === "no-hf") { env.PATH = PATH_WITHOUT_HF; env.Path = PATH_WITHOUT_HF; }
    else if (scenario !== "no-source") throw new Error(`unknown scenario ${scenario}`);
    const started = Date.now();
    await h.restart(env);
    out.uploadDirMade = existsSync(uploads);
    if (scenario === "no-source") {
      // The server makes the directory at startup; it disappears later.
      await sleep(120000);
      rmSync(uploads, { recursive: true, force: true });
    }
    await waitFor("the backup cycle", () => appRows(["backup cycle complete", "backup step failed"]).length > 0, 420000, 3000);
    await sleep(3000);
    out.afterMinutes = Math.round((Date.now() - started) / 60000);
    out.rows = appRows(["backup cycle started", "backup cycle complete", "backup step failed"]);
    out.hfCalls = hfCalls().map((c) => JSON.parse(mask(JSON.stringify(c))));
    out.workDir = existsSync(env.BACKUP_WORKDIR);
    out.log = backupLog();
  }
} catch (e) {
  out.failed = String(e?.stack ?? e);
}
fakeLk.close();
fakeProxy.close();
h.done(out);
