// The process's own log stream: what the server writes to stdout and to
// stderr from start to exit, line by line, per stream (main.go, pkg/logx,
// database/singleton.go, config.Load). Go writes slog records: before
// logx.Init through the standard log package's default handler on stderr,
// after it through slog's TextHandler (LOG_FORMAT=text, the development
// default) or JSONHandler (json, the production default) on stdout.
//
// Scenarios, each a fresh process on one database:
//   normal       start, /api/health, CTRL_BREAK (os.Interrupt), exit
//   json         the same with LOG_FORMAT=json and LOG_LEVEL=debug
//   warnLevel    the same with LOG_LEVEL=warn (info records dropped)
//   waitTake     a psql session holds the ownership lock; the server waits,
//                the session lets go, the server takes the lock and serves
//   refused      the lock stays held past HICHAT_BACKEND_OWNER_WAIT=6s
//   lost         the owner session is terminated while serving
//   appLogs      the app_logs rows of a boot that finds an orphaned row, at
//                LOG_LEVEL=warn and LOG_LEVEL=error
//   reclaim      an idle `hichat` session holds the lock for over 60 s and is
//                terminated by the booting server (only with "reclaim")
//   config.*     one bad configuration value each (config.Load, the pool
//                limits, TRUSTED_PROXIES, the owner wait)
//   migration    a migration that fails: the ledger row of the first
//                migration is removed, so it runs again on existing tables
//   portBusy     another listener holds SERVER_PORT: the bind fails after
//                the boot (main.go:476 `server error`)
//   providers    RESEND_* and HETZNER_API_TOKEN set (to values never used):
//                the two "enabled" records
//   families     SERVER_HOST=0.0.0.0: which loopback addresses answer, and
//                the client address the access log names for each
//   maintenance  HICHAT_MAINTENANCE=1: the maintenance listener's answers,
//                raw, its families, and its listen failures
//   livekit      the platform LiveKit instance seeded, then rotated
//   minute       one minute of uptime: the "runtime stats" record
//   sweep        orphaned and expired rows: the boot sweep's records
// Only the time, process ids, the port and the run directory are masked.
// Usage: node contract/parity/process-log.mjs <server-exe> <port> [scenarios,comma,separated]
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and
// rustc for the launcher (tools/ctrlrun.rs).
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { connect, createServer as createTcp } from "node:net";
import { dirname, join, resolve } from "node:path";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";

const [exe, port, onlyArg] = process.argv.slice(2);
const all = ["normal", "json", "warnLevel", "request", "waitTake", "refused", "lost", "config", "migration", "portBusy", "providers", "livekit", "families", "maintenance", "minute", "sweep", "appLogs"];
const only = new Set((onlyArg ?? all.join(",")).split(","));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const container = process.env.HICHAT_E2E_PG_CONTAINER;
const launcher = ctrlrun();
const h = await open(exe, port);
const { q } = h;
// The harness's first boot migrated the database; its output is not part of
// any scenario.
spawnSync("taskkill", ["/PID", String(h.proc().pid), "/T", "/F"], { stdio: "ignore" });
await sleep(1500);
const url = JSON.parse(readFileSync(join(h.runDir, "hichat-e2e-postgres.json"), "utf8")).url;
const dbName = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
const base = `http://127.0.0.1:${port}`;

// Times are masked by shape, so a wrong format stays visible: the standard
// log prefix (Ldate|Ltime), the text handler's RFC 3339 with milliseconds
// and the JSON handler's RFC3339Nano (trailing zeros trimmed). The holder a
// busy record names is whoever holds the lock on the cluster (singleton.go's
// lookup is not scoped to the database), so only its keys are compared.
const mask = (line) => line
  .replace(/^\d{4}\/\d\d\/\d\d \d\d:\d\d:\d\d /, "<D> ")
  .replace(/time=\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}(Z|[+-]\d\d:\d\d) /g, "time=<T> ")
  .replace(/"time":"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{0,8}[1-9])?(Z|[+-]\d\d:\d\d)"/g, '"time":"<T>"')
  .replace(/livekit_instance_id=[0-9a-f]{16}\b/g, "livekit_instance_id=<ID>")
  .replace(/\b(holder_(?:pid|app|client|state|since|last_change))=("(?:[^"\\]|\\.)*"|\S*)/g, "$1=<H>")
  .replace(/"(holder_(?:pid|app|client|state|since|last_change))":("(?:[^"\\]|\\.)*"|[^,}]*)/g, '"$1":"<H>"')
  .replace(/held by pid \d+ \(application \\?"(?:[^"\\]|\\.)*?\\?", client \\?"(?:[^"\\]|\\.)*?\\?", state \\?"(?:[^"\\]|\\.)*?\\?", since \S+, last change \S+\)/g, "held by <HOLDER>")
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<UUID>")
  .replace(/\b(duration_ms[=":]+)\d+/g, "$1<MS>")
  // The health answer holds a time, whose trailing zeros Go leaves out.
  .replace(/(\/api\/health"?,?"? ?"?status[=":]+\d+,?"? ?"?bytes[=":]+)\d+/g, "$1<N>")
  .replace(/run-\d+-\d+-[0-9a-f]+/g, "<RUN>")
  .replace(new RegExp(dbName, "g"), "<DB>")
  .replace(new RegExp(`\\b${port}\\b`, "g"), "<PORT>");

// One process under the launcher with stdout and stderr kept apart.
const run = (env, { until, stopAfterHealthy = true, timeoutMs = 60000, during } = {}) => new Promise((done) => {
  const proc = spawn(resolve(launcher), [resolve(exe)], {
    cwd: h.runDir,
    env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: port, DATABASE_URL: url,
      JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
      LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development",
      HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "", ...env },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const streams = { stdout: "", stderr: "" };
  proc.stdout.on("data", (d) => { streams.stdout += d; });
  proc.stderr.on("data", (d) => { streams.stderr += d; });
  let healthy = false;
  const timer = setTimeout(() => { proc.stdin.write("kill\n"); }, timeoutMs);
  proc.on("exit", (code) => {
    clearTimeout(timer);
    setTimeout(() => {
      const lines = (s) => s.split(/\r?\n/).filter((l) => l !== "").map(mask);
      done({ exit: code, healthy, stdout: lines(streams.stdout), stderr: lines(streams.stderr) });
    }, 300);
  });
  (async () => {
    // `during` runs beside the health wait (a waiting server is not healthy
    // until the lock is free).
    const side = during ? during(proc, () => streams.stdout + streams.stderr, () => healthy) : Promise.resolve();
    for (let i = 0; i < 600 && proc.exitCode === null; i++) {
      try { if ((await fetch(`${base}/api/health`)).ok) { healthy = true; break; } } catch {}
      await sleep(100);
    }
    await side;
    if (healthy && stopAfterHealthy && proc.exitCode === null) {
      await sleep(1500);
      proc.stdin.write("break\n");
    }
    if (until) await until(proc);
  })();
});

// A psql session in the fixture container that takes the ownership lock and
// keeps it until `release()`.
const holdLock = (appName = "psql") => {
  const p = spawn("docker", ["exec", "-i", "-e", `PGAPPNAME=${appName}`, container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-q"], { stdio: ["pipe", "pipe", "pipe"] });
  let outText = "";
  p.stdout.on("data", (d) => { outText += d; });
  p.stdin.write("SELECT pg_advisory_lock(7341982,30);\nSELECT 'held';\n");
  return {
    ready: async () => { for (let i = 0; i < 100 && !outText.includes("held"); i++) await sleep(100); },
    release: () => new Promise((r) => { p.on("exit", r); p.stdin.end("SELECT pg_advisory_unlock(7341982,30);\n\\q\n"); }),
  };
};
const waitFor = async (text, get, ms = 30000) => { for (let i = 0; i < ms / 100 && !text.test(get()); i++) await sleep(100); };

const out = {};
try {
  if (only.has("normal")) out.normal = await run({});
  if (only.has("json")) out.json = await run({ LOG_FORMAT: "json", LOG_LEVEL: "debug" });
  if (only.has("warnLevel")) out.warnLevel = await run({ LOG_LEVEL: "warn" });
  // Ordinary requests: RequestLogger's access record (Info, Debug for a
  // health check that succeeded).
  if (only.has("request")) {
    out.request = await run({}, {
      during: async (_p, _text, healthy) => {
        for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
        await fetch(`${base}/api/users/me`, { headers: { "X-Request-Id": "req-users-me" } });
        await fetch(`${base}/api/version`);
        await fetch(`${base}/api/invites/abc%20def`, { headers: { "X-Forwarded-For": "203.0.113.9" } });
        // statusRecorder.bytes for files: whole, a range, several ranges, a
        // HEAD (http.ServeContent writes nothing), and a HEAD of a handler
        // that writes its body all the same.
        const dir = join(h.runDir, "data", "uploads", "badges");
        mkdirSync(dir, { recursive: true });
        writeFileSync(join(dir, "b.png"), Buffer.alloc(100000, 7));
        const file = async (init) => (await fetch(`${base}/api/uploads/badges/b.png`, init)).arrayBuffer();
        await file();
        await file({ headers: { Range: "bytes=0-99" } });
        await file({ headers: { Range: "bytes=0-9,50-79" } });
        await file({ method: "HEAD" });
        await fetch(`${base}/api/version`, { method: "HEAD" });
        await fetch(`${base}/api/users/me`, { method: "HEAD" });
        await (await fetch(`${base}/api/uploads/badges/none.png`)).arrayBuffer();
      },
    });
  }
  if (only.has("waitTake")) {
    const lock = holdLock();
    await lock.ready();
    out.waitTake = await run({ HICHAT_BACKEND_OWNER_WAIT: "40s" }, {
      during: async (_p, text) => { await waitFor(/ownership busy/, text); await sleep(6000); await lock.release(); },
    });
  }
  if (only.has("refused")) {
    const lock = holdLock();
    await lock.ready();
    out.refused = await run({ HICHAT_BACKEND_OWNER_WAIT: "6s" }, { stopAfterHealthy: false });
    await lock.release();
  }
  if (only.has("lost")) {
    out.lost = await run({}, {
      stopAfterHealthy: false,
      during: async (_p, _text, healthy) => {
        for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
        await sleep(1500);
        // This database's owner only: every other server in the cluster holds
        // the same key in its own database.
        q(`SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype='advisory' AND classid=7341982 AND objid=30 AND objsubid=2 AND granted
          AND database=(SELECT oid FROM pg_database WHERE datname=current_database())`);
      },
    });
  }
  if (only.has("reclaim")) {
    const lock = holdLock("hichat");
    await lock.ready();
    await sleep(62000);
    out.reclaim = await run({});
    await lock.release().catch(() => {});
  }
  if (only.has("config")) {
    const param = (name) => decodeURIComponent(url.match(new RegExp(`[?&]${name}=([^&]*)`))[1]);
    const withParam = (...pairs) => {
      let u = url;
      for (let i = 0; i < pairs.length; i += 2) u = u.replace(new RegExp(`([?&]${pairs[i]}=)[^&]*`), (_, k) => k + encodeURIComponent(pairs[i + 1]));
      return u;
    };
    const tcp = async (serve) => { const s = createTcp((c) => { c.on("error", () => {}); serve(c); }); await new Promise((r) => s.listen(0, "127.0.0.1", r)); return s; };
    const refuser = await tcp((c) => c.on("data", () => c.write("N")));
    const hangUp = await tcp((c) => c.once("data", () => c.end()));
    const bad = {
      logLevel: { LOG_LEVEL: "infos" },
      logFormat: { LOG_FORMAT: "xml" },
      port: { SERVER_PORT: "x9" },
      jwt: { JWT_SECRET: "short" },
      encryption: { ENCRYPTION_KEY: "abc" },
      maxOpen: { POSTGRES_MAX_OPEN_CONNS: "1" },
      maxIdleTime: { POSTGRES_CONN_MAX_IDLE_SECONDS: "0" },
      trustedProxies: { TRUSTED_PROXIES: "10.0.0.0/33" },
      notPostgres: { DATABASE_URL: "data/hichat.db" },
      noTls: { DATABASE_URL: url.replace(/sslmode=verify-full/, "sslmode=require") },
      ownerWait: { HICHAT_BACKEND_OWNER_WAIT: "forever" },
      backupKeep: { BACKUP_DAILY_KEEP: "-3", TELEMETRY_RETENTION_DAYS: "x" },
      liveKitBool: { ALLOW_LIVEKIT_INSTANCE_CREATION: "maybe" },
      // Nothing listens on port 1: the startup ping's two retries, then the
      // category-only failure.
      deadDb: { DATABASE_URL: url.replace(/@([^/:]+):\d+\//, "@$1:1/") },
      // The server's certificate: from an authority that is not in
      // sslrootcert, and (it names 127.0.0.1 only) for another host.
      wrongCa: { DATABASE_URL: withParam("sslrootcert", param("sslcert")) },
      wrongHost: { DATABASE_URL: url.replace("@127.0.0.1:", "@localhost:") },
      // The server refuses the client's certificate (a serverAuth one).
      wrongClient: { DATABASE_URL: withParam("sslcert", join(dirname(param("sslcert")), "server.crt").replaceAll("\\", "/"), "sslkey", join(dirname(param("sslkey")), "server.key").replaceAll("\\", "/")) },
      // Servers that answer the SSLRequest with "N", or hang up.
      noTlsServer: { DATABASE_URL: url.replace(/@([^/:]+):\d+\//, `@$1:${refuser.address().port}/`) },
      hangUp: { DATABASE_URL: url.replace(/@([^/:]+):\d+\//, `@$1:${hangUp.address().port}/`) },
      // No host name (a label over 63 bytes), so no query leaves the machine.
      noSuchHost: { DATABASE_URL: url.replace("@127.0.0.1:", `@${"x".repeat(70)}:`) },
      uploadDirIsFile: { UPLOAD_DIR: "server.log" },
      uploadDirUnderFile: { UPLOAD_DIR: "server.log/a/b" },
      uploadDirEmpty: { UPLOAD_DIR: "" },
      exportDirIsFile: { DATA_EXPORT_DIR: "server.log" },
      exportDirEmpty: { DATA_EXPORT_DIR: "" },
      exportDirInUploads: { UPLOAD_DIR: "data/uploads", DATA_EXPORT_DIR: "data/uploads/exports" },
      proxyName: { TRUSTED_PROXIES: "localhost" },
      proxyShort: { TRUSTED_PROXIES: "10.0.0.1, 1.2.3" },
      proxyV6: { TRUSTED_PROXIES: "1::2::3/64" },
      proxyZone: { TRUSTED_PROXIES: "fe80::1%eth0/64" },
      portTooBig: { SERVER_PORT: "70000" },
      portNegative: { SERVER_PORT: "-1" },
      hostV6Bare: { SERVER_HOST: "::1" },
      // TEST-NET-3: no local interface has it.
      hostNotLocal: { SERVER_HOST: "203.0.113.9" },
    };
    out.config = {};
    for (const [name, env] of Object.entries(bad)) out.config[name] = await run(env, { timeoutMs: 30000 });
    refuser.close();
    hangUp.close();
  }
  if (only.has("providers")) {
    out.providers = await run({ RESEND_API_KEY: "re_parity", RESEND_FROM: "no-reply@parity.test",
      RESEND_BASE_URL: "http://127.0.0.1:1/", HETZNER_API_TOKEN: "parity-token" });
  }
  if (only.has("livekit")) {
    // The platform instance is seeded, then its credentials rotate. Nothing
    // listens on the port. The stop waits for the metrics collector's first
    // collection (a stop during it ends without the "stopped" record).
    const opts = { during: async (_p, _text, healthy) => {
      for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
      await sleep(5000);
    } };
    const lk = { LIVEKIT_URL: "ws://127.0.0.1:1", LIVEKIT_API_KEY: "parity-key" };
    out.livekit = {
      seed: await run({ ...lk, LIVEKIT_API_SECRET: "parity-secret-parity-secret-1234" }, opts),
      rotate: await run({ ...lk, LIVEKIT_API_SECRET: "parity-secret-parity-secret-5678" }, opts),
    };
    q(`DELETE FROM livekit_instances`);
  }
  const families = async (path) => {
    const got = {};
    for (const host of ["127.0.0.1", "[::1]"]) {
      got[host] = await fetch(`http://${host}:${port}${path}`).then((r) => r.status, (e) => e.cause?.code ?? e.message);
    }
    return got;
  };
  if (only.has("families")) {
    out.families = {};
    for (const host of ["0.0.0.0", "", "localhost"]) {
      let answers;
      const r = await run({ SERVER_HOST: host }, {
        during: async (_p, _text, healthy) => {
          for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
          answers = await families("/api/version?x=1");
          answers.refused = await families("/api/users/me");
        },
      });
      out.families[host || "empty"] = { answers, ...r };
    }
  }
  if (only.has("minute")) {
    // Counters of the runtime itself (goroutines, heap, pool, latencies)
    // differ from run to run; the names, their order and the rest do not.
    const numbers = /"(goroutines|heap_alloc_bytes|db_open_conns|db_in_use|db_idle|db_wait_count|db_\w+_delta|p\d\d_ms_upper|http_(?:max|avg)_latency_ms|uptime_seconds)":[\d.]+/g;
    const r = await run({ LOG_FORMAT: "json" }, {
      timeoutMs: 120000,
      during: async (_p, text, healthy) => {
        for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
        for (const path of ["/api/version", "/api/version", "/api/users/me"]) await fetch(`${base}${path}`);
        await waitFor(/runtime stats/, text, 80000);
      },
    });
    out.minute = r.stdout.filter((l) => l.includes("runtime stats")).map((l) => l.replace(numbers, '"$1":<N>'));
  }
  if (only.has("sweep")) {
    q(`INSERT INTO link_previews(url, fetched_at) VALUES ('https://old.parity.test/', now() - interval '30 days');
SET session_replication_role = replica;
INSERT INTO user_roles(user_id, role_id, server_id) VALUES ('gone', 'gone', 'gone');
INSERT INTO attachments(id, message_id, filename, file_url) VALUES ('orphan-at', 'gone', 'x', '/api/uploads/x')`);
    const r = await run({});
    out.sweep = [...r.stdout, ...r.stderr].filter((l) => l.includes("component=maintenance"));
    q(`DELETE FROM attachments WHERE id='orphan-at'; DELETE FROM user_roles WHERE user_id='gone'`);
  }
  if (only.has("appLogs")) {
    // pipelineHandler.Enabled: a warning below LOG_LEVEL is copied to
    // app_logs as little as it is printed.
    q(`SET session_replication_role = replica;
INSERT INTO attachments(id, message_id, filename, file_url) VALUES ('orphan-al', 'gone', 'x', '/api/uploads/x')`);
    out.appLogs = {};
    for (const level of ["warn", "error"]) {
      q(`DELETE FROM app_logs`);
      const r = await run({ LOG_LEVEL: level });
      out.appLogs[level] = { exit: r.exit, rows: q(`SELECT level || '|' || message FROM app_logs ORDER BY created_at, id`).split("\n") };
    }
    q(`DELETE FROM attachments WHERE id='orphan-al'`);
  }
  if (only.has("maintenance")) {
    // Raw exchanges: what the client sees byte for byte, Date masked.
    const raw = (text) => new Promise((done) => {
      const s = connect(Number(port), "127.0.0.1");
      let got = "";
      s.on("data", (d) => { got += d; });
      s.on("error", (e) => done(`error ${e.code}`));
      s.on("close", () => done(got.replace(/Date: [^\r]+/gi, "Date: <T>").replace(/^[A-Za-z-]+(?=: )/gm, (n) => n.toLowerCase())
        .split("\r\n\r\n").map((part, i) => (i ? part : part.split("\r\n").sort().join("\n"))).join("\n\n")));
      s.write(text);
    });
    const ask = (line, rest = "") => raw(`${line} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n${rest || "\r\n"}`);
    let answers;
    const r = await run({ HICHAT_MAINTENANCE: "1", SERVER_HOST: "0.0.0.0", LOG_FORMAT: "json" }, {
      stopAfterHealthy: false,
      during: async (proc, _text, healthy) => {
        for (let i = 0; i < 600 && !healthy(); i++) await sleep(100);
        const began = Date.now();
        const slowHead = await raw("GET /api/health HTTP/1.1\r\nHost: x\r\n");
        const slowMs = Date.now() - began;
        answers = {
          families: await families("/api/health"),
          health: await ask("GET /api/health"), escaped: await ask("GET /api/he%61lth?x=1"), head: await ask("HEAD /api/health"),
          post: await ask("POST /api/health", "Content-Length: 2\r\n\r\nhi"), root: await ask("GET /"),
          ready: await ask("GET /api/ready"), options: await ask("OPTIONS /api/health", "Origin: http://a\r\n\r\n"),
          badEscape: (await ask("GET /%zz")).split("\n")[0].slice(0, 40),
          slowHead, slowHeadClosed: slowMs > 4500 && slowMs < 7000 ? "after 5 s" : `${slowMs} ms`,
        };
        proc.stdin.write("kill\n");
      },
    });
    delete r.exit; // killed by the script
    out.maintenance = { answers, ...r };
    out.maintenance.zero = await run({ HICHAT_MAINTENANCE: "true", DATABASE_URL: "x" }, { timeoutMs: 30000 });
    out.maintenance.badPort = await run({ HICHAT_MAINTENANCE: "1", SERVER_PORT: "70000" }, { timeoutMs: 30000 });
    out.maintenance.notLocal = await run({ HICHAT_MAINTENANCE: "1", SERVER_HOST: "203.0.113.9" }, { timeoutMs: 30000 });
  }
  if (only.has("migration")) {
    const first = q(`SELECT filename FROM postgres_schema_migrations ORDER BY filename LIMIT 1`);
    q(`DELETE FROM postgres_schema_migrations WHERE filename = '${first}'`);
    out.migration = await run({}, { stopAfterHealthy: false, timeoutMs: 30000 });
    q(`INSERT INTO postgres_schema_migrations(filename) VALUES ('${first}')`);
  }
  if (only.has("portBusy")) {
    // Answers 503 so the health wait never takes it for the server.
    const holder = createServer((_, res) => { res.statusCode = 503; res.end(); });
    await new Promise((r) => holder.listen(Number(port), "127.0.0.1", r));
    out.portBusy = await run({}, { stopAfterHealthy: false, timeoutMs: 60000 });
    await new Promise((r) => holder.close(r));
  }
} finally {
  h.done(out);
}
