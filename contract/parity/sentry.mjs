// Error reporting to Sentry (pkg/logx/sentry.go, src/sentry.rs): what a
// fake Sentry on 127.0.0.1:<port+1> receives from the server.
//
//   errors   a handler's 500, two answers no handler reported, a service
//            record and a reused refresh token are events; warnings and the
//            access lines of the same requests are not. No credential of the
//            scenario may be in anything sent.
//   pending  a clean stop with one event in flight and one queued: both
//            arrive before the process ends
//   silent   a Sentry that never answers holds the stop for the flush's two
//            seconds, not longer
//   limited  X-Sentry-Rate-Limits for another category stops nothing, a 429
//            stops everything after it
//   fatal    logx.Fatal after logx.Init: the event arrives, then exit 1
//   badDsn   a DSN that does not parse is a warning, the server runs
//   off      without SENTRY_DSN nothing is sent or logged
//
// Event ids, times, durations and the SDK's name and version are masked.
// What only one server's SDK adds to an event (host name, modules, device
// and runtime contexts) is not compared: its keys go to stderr. Run once per
// server and diff stdout.
// Usage: node contract/parity/sentry.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and
// rustc for the launcher (tools/ctrlrun.rs).
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { join, resolve } from "node:path";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const waitFor = async (check, ms = 15000) => { for (const end = Date.now() + ms; !check() && Date.now() < end;) await sleep(50); return !!check(); };

// ---- the fake Sentry. `answer(n)` gives the n-th request's response.
let got = [];
let answer = () => ({ status: 200 });
const fake = createServer((req, res) => {
  const chunks = [];
  req.on("data", (c) => chunks.push(c));
  req.on("end", async () => {
    const n = got.length;
    got.push({ at: Date.now(), method: req.method, path: req.url, headers: req.headers, raw: Buffer.concat(chunks) });
    const { status, headers = {} } = await answer(n);
    res.writeHead(status, headers);
    res.end("{}");
  });
});
await new Promise((r) => fake.listen(Number(port) + 1, "127.0.0.1", r));
const SENTRY = { SENTRY_DSN: `http://paritykey@127.0.0.1:${Number(port) + 1}/sub/42`, RELEASE: "parity-1",
  SENTRY_TAGS_region: "eu", LOG_FORMAT: "text", HTTP_PROXY: "", HTTPS_PROXY: "", http_proxy: "", https_proxy: "" };

// The envelope: a header line, then for each item its header and `length`
// bytes. Only events are compared (Go's SDK also sends client reports).
const events = () => got.flatMap((r) => {
  let rest = r.raw;
  const line = () => { const i = rest.indexOf(10); const l = i < 0 ? rest : rest.subarray(0, i); rest = i < 0 ? Buffer.alloc(0) : rest.subarray(i + 1); return JSON.parse(l.toString()); };
  const head = line();
  const found = [];
  while (rest.length > 1) {
    const item = line();
    const body = rest.subarray(0, item.length);
    if (rest[item.length] !== 10) throw new Error("item length");
    rest = rest.subarray(item.length + 1);
    if (item.type === "event") found.push({ request: r, head, event: JSON.parse(body.toString()) });
  }
  return found;
});
const COMPARED = ["event_id", "timestamp", "level", "message", "environment", "release", "tags", "fingerprint", "contexts", "sdk"];
const TIMES = ["original_used", "reuse_window_at"];
const extras = new Set();
const recent = (t, at) => Math.abs(at - Date.parse(t)) < 60000 ? "recent" : `not recent: ${t}`;
const shown = ({ request: r, head, event: e }) => {
  for (const k of Object.keys(e)) if (!COMPARED.includes(k)) extras.add(k);
  for (const k of Object.keys(e.contexts ?? {})) if (k !== "attributes") extras.add(`contexts.${k}`);
  return JSON.parse(h.anon(JSON.stringify({
    request: `${r.method} ${r.path}`, type: r.headers["content-type"],
    auth: r.headers["x-sentry-auth"].replace(/sentry_client=[^,]+/, "sentry_client=<SDK>"),
    agentIsClient: r.headers["x-sentry-auth"].includes(`sentry_client=${r.headers["user-agent"]},`),
    ids: /^[0-9a-f]{32}$/.test(e.event_id) && head.event_id === e.event_id,
    sentAt: recent(head.sent_at, r.at), timestamp: recent(e.timestamp, r.at), sdk: !!(e.sdk?.name && e.sdk?.version),
    level: e.level, message: e.message, environment: e.environment, release: e.release,
    tags: Object.fromEntries(Object.entries(e.tags ?? {}).sort()), fingerprint: e.fingerprint ?? null,
    attributes: Object.fromEntries(Object.entries(e.contexts?.attributes ?? {}).sort()
      .map(([k, v]) => [k, k === "duration_ms" && typeof v === "number" ? "<MS>" : TIMES.includes(k) ? recent(v, r.at) : v])),
  })).replaceAll(inv?.id ?? "\0", "<INVOCATION>"));
};

let inv;
const h = await open(exe, port, { wrap: ctrlrun(), env: SENTRY });
const { q, as, call } = h;
const rid = (n) => ({ "X-Request-Id": `parity-req-${n}` });
const unreported = (n) => call("GET", "/api/gifs/trending", undefined, { ...as("bob"), ...rid(n) }).then((r) => r.status);
// Another run of the server: events and log lines from here on only.
let logFrom = 0;
const fresh = async (respond, env = {}) => { got = []; answer = respond; logFrom = h.log().length; await h.restart(env); };
const log = () => h.log().slice(logFrom);
const exited = () => { const p = h.proc(); return p.exitCode !== null ? Promise.resolve(p.exitCode) : new Promise((r) => p.on("exit", r)); };
const sentryLines = (text) => text.split(/\r?\n/).filter((l) => /sentry/i.test(l)).map((l) => l.replace(/^time=\S+ /, ""));

const out = {};

// ---- errors
// bob asks where alice's sessions no longer count: a reused refresh token
// ends them all.
await h.register(["alice", "bob"]);
const helper = (await call("POST", "/api/bots", JSON.stringify({ username: "helper" }), as("alice"))).json.data;
await call("PUT", `/api/bots/${helper.bot.id}/manifest`, JSON.stringify({ test_mode: true, actions: [{ name: "ping", label: "Ping" }] }), as("alice"));
const action = q(`SELECT id FROM application_actions WHERE name='ping'`);
inv = (await call("POST", `/api/bots/${helper.bot.id}/actions/${action}/test`, "", as("alice"))).json.data;
const statuses = {};
// CompleteInvocation's statement cannot be prepared (applog-http.mjs).
statuses.internal = (await call("POST", `/api/application-invocations/${inv.id}/complete`, JSON.stringify({ status: "succeeded", result_text: "ok" }),
  { Authorization: `Bearer ${helper.token}`, ...rid(1) })).status;
statuses.unreported = await unreported(2);
statuses.webhook = (await call("POST", "/api/livekit/webhook", "{}", { "Content-Type": "application/webhook+json", ...rid(3) })).status;
const login = (password, n) => fetch(`${h.base}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json", ...rid(n) }, body: JSON.stringify({ username: "alice", password }) });
statuses.warning = (await login("wrong-password", 4)).status;
const cookie = (await login("password123", 5)).headers.getSetCookie().find((c) => c.startsWith("hichat_refresh=")).split(";")[0].split("=")[1];
const refresh = (n) => call("POST", "/api/auth/refresh", JSON.stringify({ refresh_token: cookie }), rid(n)).then((r) => r.status);
statuses.rotated = await refresh(6);
await sleep(6000);
statuses.reused = await refresh(7);
await waitFor(() => events().some((e) => e.event.tags?.event_code === "token_compromise_detected"));
await sleep(1000);
const sent = Buffer.concat(got.map((r) => r.raw)).toString();
const db = new URL(JSON.parse(readFileSync(join(h.runDir, "hichat-e2e-postgres.json"), "utf8")).url.replace(/^postgres(ql)?:/, "http:"));
const secrets = { access: h.users.alice.token, bot: helper.token, refresh: cookie, password: "password123", wrongPassword: "wrong-password",
  jwt: "hichat-playwright-e2e-secret-key", encryption: "0123456789abcdef".repeat(4), database: decodeURIComponent(db.password) };
out.errors = {
  statuses, events: events().map(shown), leaked: Object.keys(secrets).filter((k) => secrets[k] && sent.includes(secrets[k])),
  accessLines: h.accessLog(/gifs\/trending/), log: sentryLines(h.log()),
};

// ---- pending
let release;
let held = new Promise((r) => { release = r; });
await fresh(async (n) => { if (n === 0) await held; return { status: 200 }; });
await unreported(10);
await waitFor(() => got.length === 1);
await unreported(11);
await sleep(500);
const before = events().length;
let end = exited();
h.proc().stdin.write("break\n");
await waitFor(() => /hub shut down/.test(log()));
await sleep(700);
const during = events().length;
release();
out.pending = { exit: await end, before, during, events: events().map((e) => e.event.contexts.attributes.request_id) };

// ---- silent
held = new Promise((r) => { release = r; });
await fresh(async () => { await held; return { status: 200 }; });
await unreported(20);
await waitFor(() => got.length === 1);
end = exited();
h.proc().stdin.write("break\n");
await waitFor(() => /hub shut down/.test(log()));
const began = Date.now();
const code = await end;
const took = Date.now() - began;
release();
out.silent = { exit: code, stop: took >= 1900 && took < 6000 ? "the flush's 2 s" : `${took} ms` };

// ---- limited
await fresh((n) => n === 0 ? { status: 200, headers: { "X-Sentry-Rate-Limits": "60:transaction:key" } } : { status: 429, headers: { "Retry-After": "60" } });
for (const n of [30, 31, 32, 33]) { await unreported(n); await sleep(700); }
out.limited = events().map((e) => e.event.contexts.attributes.request_id);

// ---- badDsn, off
await fresh(() => ({ status: 200 }), { SENTRY_DSN: `ftp://paritykey@127.0.0.1:${Number(port) + 1}/42` });
out.badDsn = { status: await unreported(40), log: sentryLines(log()) };
await sleep(1000);
out.badDsn.requests = got.length;
await fresh(() => ({ status: 200 }), { SENTRY_DSN: "" });
out.off = { status: await unreported(41), log: sentryLines(log()) };
await sleep(1000);
out.off.requests = got.length;

// ---- fatal: never healthy, so started here and not by the harness.
got = [];
answer = async () => { await sleep(500); return { status: 200 }; };
out.fatal = await new Promise((done) => {
  const p = spawn(resolve(exe), [], { cwd: h.runDir, stdio: "ignore",
    env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: String(Number(port) + 2), DATABASE_URL: "postgres://nobody@127.0.0.1:1/none",
      JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
      ENVIRONMENT: "development", ...SENTRY, TRUSTED_PROXIES: "10.0.0.0/33" } });
  const timer = setTimeout(() => p.kill(), 20000);
  p.on("exit", (exit) => { clearTimeout(timer); done({ exit, events: events().map(shown) }); });
});

console.error(`not compared: ${[...extras].sort().join(", ")}`);
h.done(out);
