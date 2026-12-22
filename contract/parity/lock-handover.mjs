// Single-backend ownership handover between server binaries on ONE database
// (server/database/singleton.go, crates/server/src/owner.rs): the advisory
// lock pg_try_advisory_lock(7341982,30) held by an `application_name=hichat`
// session checked out of the pool for good (db.Conn), 30 s
// idle_session_timeout, a 5 s retry while busy, a stale (>60 s idle) holder
// reclaim and a 1 s ownership probe.
//
// Chains (each on a fresh database): A owns; B starts and must wait without
// touching A's holder session for WAIT_S seconds (past the 60 s stale limit);
// A is killed; B must take over and serve; C starts and waits; B is killed; C
// takes over. Run for Go>Rust>Go, Rust>Go>Rust, Go>Go>Go, Rust>Rust>Rust.
// Per binary also: refusal after a short HICHAT_BACKEND_OWNER_WAIT,
// HICHAT_BACKEND_OWNER_WAIT=0 on a free lock, loss of the lock while serving
// (pg_terminate_backend on the holder), the reclaim of an orphaned idle
// `hichat` holder, and `probe`: what the owner session runs while serving,
// sampled from pg_stat_activity every 50 ms for 8 s (its statements, the
// interval between probes and its spread, and whether it is a session the
// pool opened: its backend_start against the server's other sessions).
//
// The output has a "behaviour" part (shape only: phases, exit codes, timing
// windows, log events, pg_stat_activity holder facts) that must match per
// binary, and a "measured" part with the raw numbers.
//
// Shared with Go, not fixed here: the holder lookup and the stale reclaim in
// singleton.go do not filter pg_locks on the database, while advisory locks
// are per database. With several HiChat databases on one cluster a waiting
// server can name another database's owner, wait longer than 60 s on an
// orphan, or terminate another database's orphaned owner session.
//
// Usage: node contract/parity/lock-handover.mjs <go-exe> <rust-exe> <base-port> [waitSeconds=65] [only=chains,refuse,zero,lost,orphan,probe]
// Uses ports base..base+2. Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [goExe, rsExe, basePortArg, waitArg, onlyArg] = process.argv.slice(2);
if (!goExe || !rsExe || !basePortArg) throw new Error("usage: lock-handover.mjs <go-exe> <rust-exe> <base-port> [waitSeconds] [only]");
const basePort = Number(basePortArg);
const WAIT_S = Number(waitArg ?? 65);
const only = new Set((onlyArg ?? "chains,refuse,zero,lost,orphan,probe").split(","));
const container = process.env.HICHAT_E2E_PG_CONTAINER;
if (!container) throw new Error("set HICHAT_E2E_PG_CONTAINER");
const root = fileURLToPath(new URL("../..", import.meta.url));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const now = () => Date.now();
const exes = { go: resolve(goExe), rust: resolve(rsExe) };

// ---- databases (the e2e fixture, as harness.mjs) ----
const fxEnv = { ...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
const runs = [];
const procs = new Set();
const killTree = (pid) => spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], { stdio: "ignore" });
const orphans = new Set();
process.on("exit", () => {
  for (const p of procs) killTree(p.pid);
  for (const o of orphans) { try { o.kill(); } catch {} }
  for (const r of runs) { spawnSync(r.fixture, ["drop", r.runDir, r.runId], { env: fxEnv, stdio: "ignore" }); rmSync(r.runDir, { recursive: true, force: true }); }
});
process.on("SIGINT", () => process.exit(130));

let fixtureExe = null;
function freshDb() {
  const runId = `run-${Math.floor(now() / 1000)}-${process.pid}-${randomBytes(8).toString("hex")}`;
  const runDir = join(root, "e2e", ".tmp", runId);
  mkdirSync(join(runDir, "bin"), { recursive: true });
  writeFileSync(join(runDir, "owner.json"), JSON.stringify({ pid: process.pid }));
  if (!fixtureExe) {
    fixtureExe = join(runDir, "bin", "fx.exe");
    if (spawnSync("go", ["build", "-o", fixtureExe, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("fixture build");
  }
  const fixture = join(runDir, "bin", "fx.exe");
  if (fixture !== fixtureExe) writeFileSync(fixture, readFileSync(fixtureExe));
  const c = spawnSync(fixture, ["create", runDir, runId], { env: fxEnv, encoding: "utf8" });
  if (c.status !== 0) throw new Error(c.stderr);
  const run = { runId, runDir, fixture };
  runs.push(run);
  run.url = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
  run.dbName = new URL(run.url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
  run.q = (sql) => {
    const r = spawnSync("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", run.dbName, "-At", "-F", "|", "-v", "ON_ERROR_STOP=1"], { input: sql, encoding: "utf8" });
    if (r.status !== 0) throw new Error(`psql: ${r.stderr.trim()}`);
    return r.stdout.trim();
  };
  return run;
}

// ---- servers ----
let seq = 0;
function launch(run, kind, port, extraEnv = {}) {
  const logFile = join(run.runDir, `server-${++seq}-${kind}.log`);
  const dataDir = join(run.runDir, `data-${seq}`);
  mkdirSync(dataDir, { recursive: true });
  const fd = openSync(logFile, "a");
  const child = spawn(exes[kind], [], { cwd: dataDir, env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: String(port), DATABASE_URL: run.url,
    JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
    LIVEKIT_URL: "", LIVEKIT_API_KEY: "", LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development",
    LOG_LEVEL: "info", LOG_FORMAT: "text", ...extraEnv }, stdio: ["ignore", fd, fd] });
  closeSync(fd);
  const s = { kind, port, child, logFile, startedAt: now(), exit: null };
  procs.add(child);
  child.on("exit", (code) => { s.exit = { code, at: now() }; procs.delete(child); });
  child.on("error", (e) => { console.error(e); process.exit(2); });
  s.log = () => readFileSync(logFile, "utf8");
  return s;
}
const healthy = async (s) => {
  try { return (await fetch(`http://127.0.0.1:${s.port}/api/health`, { signal: AbortSignal.timeout(1500) })).ok; } catch { return false; }
};
// Polls every 100 ms until the server answers health, exits or the limit passes.
async function waitHealthy(s, limitMs) {
  const t0 = now();
  while (now() - t0 < limitMs) {
    if (s.exit) return null;
    if (await healthy(s)) return now();
    await sleep(100);
  }
  return null;
}
async function waitExit(s, limitMs) {
  const t0 = now();
  while (!s.exit && now() - t0 < limitMs) await sleep(50);
  return s.exit;
}
const kill = async (s) => { if (!s.exit) { killTree(s.child.pid); await waitExit(s, 10000); } };

// Ownership log events, recognised in Go's slog text and in Rust's stderr.
const EVENTS = [
  ["busy", /backend ownership busy; waiting/],
  ["reclaimed", /terminated orphaned backend owner session/],
  ["refused", /another backend owns this database/],
  ["lost", /backend ownership lost; stopping service/],
];
const events = (s) => s.log().split(/\r?\n/).flatMap((line) => EVENTS.filter(([, re]) => re.test(line)).map(([name]) => ({ name, line })));
const countEvents = (s) => Object.fromEntries(EVENTS.map(([n]) => [n, events(s).filter((e) => e.name === n).length]).filter(([, c]) => c > 0));
// The attribute names each ownership line carries (values vary), and its
// level and component: Go's slog text has `level=X ... component=boot`, the
// Rust server prints `X boot message key=value...`.
const attrNames = (line) => {
  const slog = line.match(/level=(\w+) .*?component=(\S+)/);
  const plain = line.match(/^(\w+) (\S+) /);
  const head = slog ? `${slog[1]}/${slog[2]}` : plain ? `${plain[1]}/${plain[2]}` : "?";
  const rest = (slog ? line.slice(line.indexOf("component=")) : line).replace(/"(?:[^"\\]|\\.)*"/g, '""');
  return [head, ...[...rest.matchAll(/(?:^| )([a-z_]+)=/g)].map((m) => m[1]).filter((k) => !["time", "level", "msg", "component"].includes(k))];
};
const sampleLines = (s) => Object.fromEntries(EVENTS.map(([n]) => [n, events(s).find((e) => e.name === n)?.line]).filter(([, l]) => l));

const holderSql = `SELECT l.pid, coalesce(a.application_name,''), coalesce(a.state,''), coalesce(extract(epoch from (clock_timestamp()-a.state_change))::int,-1)
  FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid
  WHERE l.locktype='advisory' AND l.classid=7341982 AND l.objid=30 AND l.objsubid=2 AND l.granted
    AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database())`;
// Advisory locks are per database, but singleton.go's holder lookup and stale
// reclaim do not filter on it: on a shared cluster (other parity runs) they can
// see, and wait on, another database's owner. Counted to explain timings.
const clusterHolders = (run) => Number(run.q(`SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND classid=7341982 AND objid=30 AND objsubid=2 AND granted`));
function holder(run) {
  const row = run.q(holderSql);
  if (!row) return null;
  const [pid, app, state, idleS] = row.split("|");
  return { pid: Number(pid), app, state, idleS: Number(idleS) };
}
// Sessions of this database by application name and state.
const sessions = (run) => run.q(`SELECT k||'='||count(*) FROM (SELECT coalesce(application_name,'')||':'||coalesce(state,'') k FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()) s GROUP BY k ORDER BY k`).split("\n").filter(Boolean);
const hichatSessions = (run) => Number(run.q(`SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat'`));

const window = (ms, lo, hi) => (ms !== null && ms >= lo && ms <= hi ? `${lo}..${hi}ms` : `outside ${lo}..${hi}ms (${ms})`);

// ---- chain: A owns, B waits then takes over, C waits then takes over ----
async function chain(kinds) {
  const run = freshDb();
  const ports = [basePort, basePort + 1, basePort + 2];
  const beh = { kinds: kinds.join(">"), steps: [] };
  const meas = { kinds: kinds.join(">"), steps: [] };
  let owner = launch(run, kinds[0], ports[0]);
  const ownerUp = await waitHealthy(owner, 120000);
  beh.first = { healthy: ownerUp !== null };
  meas.first = { bootMs: ownerUp && ownerUp - owner.startedAt };
  for (let i = 1; i < kinds.length; i++) {
    const h0 = holder(run);
    const next = launch(run, kinds[i], ports[i]);
    // B must stay unhealthy (it serves nothing before ownership) and alive.
    let servedWhileWaiting = false, ownerDown = false;
    const tWait = now();
    let midSessions = null, midHichat = null, midCluster = null;
    while (now() - tWait < WAIT_S * 1000) {
      if (await healthy(next)) servedWhileWaiting = true;
      if (!(await healthy(owner))) ownerDown = true;
      if (!midSessions && now() - tWait > 10000) { midSessions = sessions(run); midHichat = hichatSessions(run); midCluster = clusterHolders(run); }
      if (next.exit) break;
      await sleep(1000);
    }
    const h1 = holder(run);
    const waitedEvents = countEvents(next);
    const step = {
      waiting: { exited: next.exit ? next.exit.code : null, servedWhileWaiting, ownerStayedUp: !ownerDown,
        holderUnchanged: !!h0 && !!h1 && h0.pid === h1.pid, holderApp: h1?.app, holderState: h1?.state, holderIdleUnder5s: !!h1 && h1.idleS <= 5,
        // A busy line per retry: one at 0 s and one every 5 s.
        busyLines: (waitedEvents.busy ?? 0) >= Math.floor(WAIT_S / 5) && (waitedEvents.busy ?? 0) <= Math.floor(WAIT_S / 5) + 2,
        busyAttrs: attrNames(events(next).find((e) => e.name === "busy")?.line ?? ""), otherEvents: Object.keys(waitedEvents).filter((k) => k !== "busy") },
    };
    // Kill the owner: its session closes, the lock goes with it.
    const tKill = now();
    await kill(owner);
    const killedCode = owner.exit?.code;
    const up = await waitHealthy(next, 30000);
    const h2 = holder(run);
    const takeoverMs = up && up - tKill;
    // Expected: the next 5 s retry (0..5 s) plus the rest of the boot.
    step.takeover = { killedExit: killedCode, served: up !== null, within: window(takeoverMs, 0, 9000),
      newHolder: !!h2 && h2.pid !== h1?.pid, holderApp: h2?.app, holderState: h2?.state };
    // Still serving afterwards and still the holder 3 s later (probe running).
    await sleep(3000);
    step.takeover.stillServing = await healthy(next);
    step.takeover.holderStable = holder(run)?.pid === h2?.pid;
    beh.steps.push(step);
    meas.steps.push({ waitedS: Math.round((now() - tWait) / 1000), takeoverMs, busyLines: waitedEvents.busy ?? 0, midSessions, midHichatSessions: midHichat, clusterHolders: midCluster,
      holderBefore: h0, holderAfterWait: h1, holderAfterTakeover: h2, busySample: sampleLines(next).busy });
    owner = next;
  }
  await kill(owner);
  return { beh, meas };
}

// ---- refusal: a short HICHAT_BACKEND_OWNER_WAIT while another owns ----
async function refuse(kind) {
  const run = freshDb();
  const a = launch(run, "go", basePort);
  if (!(await waitHealthy(a, 120000))) throw new Error("owner did not start");
  const h0 = holder(run);
  const b = launch(run, kind, basePort + 1, { HICHAT_BACKEND_OWNER_WAIT: "7s" });
  const ex = await waitExit(b, 30000);
  const exitMs = ex && ex.at - b.startedAt;
  const ev = countEvents(b);
  const refusedLine = events(b).find((e) => e.name === "refused")?.line ?? "";
  const h1 = holder(run);
  const beh = { exitCode: ex?.code ?? null, within: window(exitMs, 6000, 10000), events: ev, ownerUp: await healthy(a), holderUnchanged: h1?.pid === h0?.pid, refusedAttrs: attrNames(refusedLine),
    // Go: "...: single backend ownership unavailable: held by pid N (application "hichat", client "...", state "idle", since T, last change T)".
    errorShape: refusedLine.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ/g, "<T>").replace(/pid \d+/g, "pid <N>").replace(/client \\?"[^"\\]*\\?"/, "client <addr>").match(/single backend ownership unavailable: .*?\)/)?.[0] ?? refusedLine };
  await kill(a);
  return { beh, meas: { exitMs, refusedLine, holderBefore: h0, holderAfter: h1 } };
}

// ---- HICHAT_BACKEND_OWNER_WAIT=0 with nobody holding the lock ----
async function zero(kind) {
  const run = freshDb();
  const s = launch(run, kind, basePort, { HICHAT_BACKEND_OWNER_WAIT: "0" });
  const up = await waitHealthy(s, 60000);
  const beh = { served: up !== null, exitCode: s.exit ? s.exit.code : null, events: countEvents(s), refusedAttrs: attrNames(sampleLines(s).refused ?? ""),
    error: (sampleLines(s).refused ?? "").match(/err=(.*)$/)?.[1] ?? null };
  const meas = { refusedLine: sampleLines(s).refused ?? null };
  await kill(s);
  return { beh, meas };
}

// ---- the owner session is terminated while serving ----
async function lost(kind) {
  const run = freshDb();
  const s = launch(run, kind, basePort);
  if (!(await waitHealthy(s, 120000))) throw new Error("server did not start");
  const h = holder(run);
  const t0 = now();
  run.q(`SELECT pg_terminate_backend(${h.pid})`);
  const ex = await waitExit(s, 20000);
  const exitMs = ex && ex.at - t0;
  const beh = { exitCode: ex?.code ?? null, within: window(exitMs, 0, 2500), events: countEvents(s), lockFree: holder(run) === null, lostAttrs: attrNames(sampleLines(s).lost ?? "") };
  await kill(s);
  return { beh, meas: { exitMs, lostLine: sampleLines(s).lost ?? null } };
}

// ---- what the owner session does while serving ----
async function probe(kind) {
  const run = freshDb();
  const s = launch(run, kind, basePort);
  if (!(await waitHealthy(s, 120000))) throw new Error("server did not start");
  const h = holder(run);
  // pg_stat_activity is a per-transaction snapshot: cleared each sample.
  const rows = run.q(`CREATE TEMP TABLE s(t numeric, st text, q text);
DO $$ BEGIN FOR i IN 1..160 LOOP PERFORM pg_stat_clear_snapshot();
  INSERT INTO s SELECT round(extract(epoch from state_change)::numeric, 3), state, replace(replace(query, E'\\n', ' '), '|', '/') FROM pg_stat_activity WHERE pid=${h.pid};
  PERFORM pg_sleep(0.05); END LOOP; END $$;
SELECT DISTINCT t, st, q FROM s ORDER BY t;`).split("\n").map((l) => l.split("|")).filter((r) => r.length === 3);
  const times = [...new Set(rows.map((r) => Number(r[0])))].sort((a, b) => a - b);
  const intervals = times.slice(1).map((t, i) => Math.round((t - times[i]) * 1000));
  // What runs again and again: the first sample may still show the
  // one-time set_config when sampling began before the first probe.
  const statements = [...new Set(rows.filter((r) => Number(r[0]) > times[0]).map((r) => r[2]))];
  const first = rows.find((r) => Number(r[0]) === times[0])?.[2] ?? null;
  // The owner among the server's sessions, by backend start: the pool's
  // first connection is the one the startup opened.
  const order = run.q(`SELECT pid = ${h.pid}, backend_start = min(backend_start) OVER () FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat' ORDER BY backend_start`)
    .split("\n").filter(Boolean);
  const ownerFirst = order.findIndex((l) => l.startsWith("t")) === 0;
  const median = [...intervals].sort((a, b) => a - b)[intervals.length >> 1] ?? null;
  const beh = { statements, probeEverySecond: median !== null && Math.abs(median - 1000) <= 60, idleBetween: rows.every((r) => r[1] === "idle" || r[1] === "active"),
    probesSeen: intervals.length >= 6 };
  await kill(s);
  return { beh, meas: { firstStatementSeen: first, intervalsMs: intervals, spreadMs: intervals.length ? Math.max(...intervals) - Math.min(...intervals) : null, ownerIsOldestSession: ownerFirst, sessionsByStart: order.length } };
}

// ---- an orphaned idle `hichat` holder is reclaimed after 60 s ----
async function orphan(kind) {
  const run = freshDb();
  // A psql session named hichat takes the lock and then sits idle.
  const p = spawn("docker", ["exec", "-i", "-e", "PGAPPNAME=hichat", container, "psql", "-U", "hichat_e2e", "-d", run.dbName, "-At"], { stdio: ["pipe", "pipe", "pipe"] });
  orphans.add(p);
  let out = "";
  p.stdout.on("data", (d) => { out += d; });
  p.stdin.write("SELECT pg_try_advisory_lock(7341982,30);\n");
  for (let i = 0; i < 100 && !out.includes("t"); i++) await sleep(100);
  const tIdle = now();
  const h0 = holder(run);
  const holdersAtStart = clusterHolders(run);
  const s = launch(run, kind, basePort);
  const up = await waitHealthy(s, 180000);
  const h1 = holder(run);
  const sinceIdle = up && up - tIdle;
  const ev = countEvents(s);
  const reclaimLine = sampleLines(s).reclaimed ?? "";
  // The holder each busy record named. singleton.go's lookup is not scoped to
  // the database, so on a shared cluster it may name (and wait on) another
  // database's live owner instead of the orphan. The verdict therefore goes
  // by log order: once a busy record names the orphan, the next record must
  // be the reclaim, never before 60 s; if no busy record named the orphan
  // once it was idle for 60 s, nothing could reclaim it and the run is
  // inconclusive rather than a difference.
  const seq = events(s).filter((e) => e.name === "busy" || e.name === "reclaimed");
  const pidOf = (e) => Number(e.line.match(/holder_pid=(\d+)/)?.[1] ?? 0);
  const busyHolders = seq.filter((e) => e.name === "busy").map(pidOf);
  const others = busyHolders.filter((pid) => pid !== h0?.pid).length;
  const idleMs = (e) => Date.parse(e.line.match(/time=(\S+)/)?.[1]) - Date.parse(e.line.match(/holder_last_change=(\S+)/)?.[1]);
  const sawOrphan = seq.some((e) => e.name === "reclaimed" || (e.name === "busy" && pidOf(e) === h0?.pid && idleMs(e) >= 62000));
  const ri = seq.findIndex((e) => e.name === "reclaimed");
  const verdict = !sawOrphan ? "inconclusive: only other databases' owners named"
    : ri > 0 && seq[ri - 1].name === "busy" && pidOf(seq[ri - 1]) === h0?.pid && pidOf(seq[ri]) === h0?.pid && sinceIdle >= 60000 ? "reclaimed right after a busy record naming the orphan"
    : "orphan named but not reclaimed next";
  // 60..67 s; later is accepted only when other databases' owners were named.
  const within = sinceIdle === null ? "not served" : sinceIdle < 60000 ? `early (${sinceIdle})`
    : sinceIdle <= 67000 || others > 0 ? "60000..67000ms (later only behind other databases' owners)" : `late (${sinceIdle})`;
  const beh = { verdict, served: sawOrphan ? up !== null : "n/a", within: sawOrphan ? within : "n/a", events: { reclaimed: sawOrphan ? ev.reclaimed ?? 0 : "n/a", busyAtLeast11: (ev.busy ?? 0) >= 11 },
    orphanWasHichatIdle: h0?.app === "hichat" && h0?.state === "idle", newHolder: sawOrphan ? !!h1 && h1.pid !== h0?.pid : "n/a", reclaimAttrs: sawOrphan ? attrNames(reclaimLine) : "n/a" };
  await kill(s);
  try { p.kill(); } catch {}
  return { beh, meas: { sinceIdleMs: sinceIdle, busyLines: ev.busy ?? 0, reclaimLine, clusterHoldersAtStart: holdersAtStart, orphanPid: h0?.pid,
    busyRecordsNamingOtherHolders: others } };
}

const result = { waitSeconds: WAIT_S, behaviour: {}, measured: {} };
const record = (name, r) => { result.behaviour[name] = r.beh; result.measured[name] = r.meas; };
if (only.has("chains")) {
  for (const kinds of [["go", "rust", "go"], ["rust", "go", "rust"], ["go", "go", "go"], ["rust", "rust", "rust"]]) record(`chain ${kinds.join(">")}`, await chain(kinds));
}
for (const kind of ["go", "rust"]) {
  if (only.has("refuse")) record(`refuse ${kind}`, await refuse(kind));
  if (only.has("zero")) record(`zero ${kind}`, await zero(kind));
  if (only.has("lost")) record(`lost ${kind}`, await lost(kind));
  if (only.has("orphan")) record(`orphan ${kind}`, await orphan(kind));
  if (only.has("probe")) record(`probe ${kind}`, await probe(kind));
}
// Same behaviour per binary: every chain step, and Go vs Rust per scenario.
const diffs = [];
if (only.has("chains")) {
  const ref = JSON.stringify(result.behaviour["chain go>go>go"].steps[0]);
  for (const [name, b] of Object.entries(result.behaviour).filter(([n]) => n.startsWith("chain"))) {
    const refStep = JSON.parse(ref);
    b.steps.forEach((st, i) => {
      for (const part of ["waiting", "takeover"]) for (const [k, v] of Object.entries(st[part])) {
        if (JSON.stringify(v) !== JSON.stringify(refStep[part][k])) diffs.push(`${name} step ${i + 1} ${part}.${k}: ${JSON.stringify(v)} vs ${JSON.stringify(refStep[part][k])}`);
      }
    });
  }
}
for (const sc of ["refuse", "zero", "lost", "orphan", "probe"]) {
  if (!only.has(sc)) continue;
  const [g, r] = [result.behaviour[`${sc} go`], result.behaviour[`${sc} rust`]];
  // A run that never saw its own orphan says nothing about the reclaim.
  const unseen = [g, r].filter((b) => b.verdict?.startsWith("inconclusive"));
  if (unseen.length) { diffs.push(`${sc}: inconclusive for ${unseen.map((b) => (b === g ? "go" : "rust")).join(", ")}; rerun`); continue; }
  for (const k of new Set([...Object.keys(g), ...Object.keys(r)])) if (JSON.stringify(g[k]) !== JSON.stringify(r[k])) diffs.push(`${sc}.${k}: go ${JSON.stringify(g[k])} rust ${JSON.stringify(r[k])}`);
}
result.differences = diffs;
console.log(JSON.stringify(result, null, 1));
process.exit(0);
