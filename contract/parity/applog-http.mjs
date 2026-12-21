// The app_logs rows of HTTP 5xx diagnostics and of service warn/error
// records (logx.SetAppSink -> AppLogService.ConsumeRecord) on a fresh
// database. Requests carry a fixed X-Request-Id so the request id column
// and metadata compare as they are. Rows written after a marker are
// compared with ids, times and durations masked. Run once per server and
// diff.
// Usage: node contract/parity/applog-http.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, anon, users, as, call } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const rid = (n) => ({ "X-Request-Id": `parity-req-${n}` });
const bearer = (t) => ({ Authorization: `Bearer ${t}` });
const sum = (r) => [r.status, r.json?.error ?? null, r.json?.code ?? null, r.json?.correlation_id ?? null];

const rows = (since) => JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.request_id, t.message, t.metadata), '[]') FROM (
  SELECT level, category, user_id, server_id, message, metadata, request_id, event_code, component, error_kind, occurrence_count
  FROM app_logs WHERE created_at > '${since}'::timestamptz) t`) || "[]");
const mask = (v) => JSON.parse(anon(JSON.stringify(v))
  .replace(/\\"duration_ms\\":\\"\d+\\"/g, '\\"duration_ms\\":\\"N\\"')
  .replace(/\b[0-9a-f]{32}\b/g, "HEX32")
  .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ/g, "TIME"));

const out = {};
await h.register(["alice", "bob"]);
const id = (u) => users[u].id;
await sleep(1500);
const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);

// ---- HTTP_INTERNAL: CompleteInvocation's statement cannot be prepared on
// PostgreSQL (parity-notes/w3-bots.md), so a valid completion answers 500.
const helper = (await call("POST", "/api/bots", JSON.stringify({ username: "helper" }), as("alice"))).json?.data;
await call("PUT", `/api/bots/${helper.bot.id}/manifest`, JSON.stringify({ test_mode: true, actions: [{ name: "ping", label: "Ping" }] }), as("alice"));
const action = q(`SELECT id FROM application_actions WHERE name='ping'`);
const inv = (await call("POST", `/api/bots/${helper.bot.id}/actions/${action}/test`, "", as("alice"))).json?.data;
out.complete = sum(await call("POST", `/api/application-invocations/${inv?.id}/complete`, JSON.stringify({ status: "succeeded", result_text: "ok" }),
  { ...bearer(helper.token), ...rid(1) }));

// ---- HTTP_UNREPORTED: a 503 written without a diagnostic (no GIF key).
out.gifs = sum(await call("GET", "/api/gifs/trending", undefined, { ...as("alice"), ...rid(4) }));

// ---- auth app events (authService.logWarn / logError, request context).
const login = (username, password, n) => fetch(`http://127.0.0.1:${port}/api/auth/login`, { method: "POST",
  headers: { "Content-Type": "application/json", "X-Forwarded-For": `198.51.100.${n}`, ...rid(n) }, body: JSON.stringify({ username, password }) });
out.loginBad = (await login("alice", "wrong-password", 10)).status;
out.loginUnknown = (await login("nobody", "wrong-password", 11)).status;
q(`UPDATE users SET is_platform_banned = 1 WHERE id='${id("bob")}'`);
out.loginSuspended = (await login("bob", "password123", 12)).status;
out.passwordBad = sum(await call("POST", "/api/users/me/password", JSON.stringify({ current_password: "nope-nope", new_password: "password456" }), { ...as("alice"), ...rid(13) }));
// Refresh-token reuse after the 5 s grace.
const lj = await login("alice", "password123", 14);
const rt = lj.headers.getSetCookie().find((x) => x.startsWith("hichat_refresh=")).split(";")[0].split("=")[1];
out.rotate = (await call("POST", "/api/auth/refresh", JSON.stringify({ refresh_token: rt }), rid(15))).status;
await sleep(6000);
out.reuse = sum(await call("POST", "/api/auth/refresh", JSON.stringify({ refresh_token: rt }), rid(16)));

await sleep(2500);
out.rows = mask(rows(since));
h.done(out);
