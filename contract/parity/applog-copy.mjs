// The automatic copy of warn and error log records into app_logs
// (logx.SetAppSink -> AppLogService.ConsumeRecord) on a fresh database:
// the ws.dispatch warnings an inbound frame triggers (invalid message,
// rate limit, unknown op, invalid presence status) and the ws.hub events of
// refused /ws connections (invalid ticket, legacy ?token= path; a revoked
// token version and a suspension are refused earlier, with no row), plus
// the origin refusal of ws.handler. Rows
// written after a marker are compared with ids, times, durations and the
// peer's port masked. Run once per server and diff.
// Usage: node contract/parity/applog-copy.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { randomBytes } from "node:crypto";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, anon, users, as, call } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// A bare upgrade request: its status is all the refusals need.
const knock = (path, headers = {}) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path, agent: false, headers: { Connection: "Upgrade", Upgrade: "websocket",
    "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64"), "User-Agent": "parity-agent/1", ...headers } });
  req.on("error", reject);
  req.on("response", (res) => { res.resume(); res.on("end", () => resolve(res.statusCode)); });
  req.on("upgrade", (res, socket) => { socket.destroy(); resolve(res.statusCode); });
  req.end();
});

const rows = (since) => JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata), '[]') FROM (
  SELECT level, category, user_id, server_id, message, metadata, request_id, event_code, component, error_kind, occurrence_count,
         created_at IS NOT NULL AS created, last_seen_at >= created_at AS seen_after
  FROM app_logs WHERE created_at > '${since}'::timestamptz) t`) || "[]");
const mask = (v) => JSON.parse(anon(JSON.stringify(v))
  .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:PORT")
  .replace(/\\"duration_ms\\":\\"\d+\\"/g, '\\"duration_ms\\":\\"N\\"'));

const out = {};
const ws = wsClients(h, port);
try {
  await h.register(["alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  await sleep(1500);
  const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);

  // ---- ws.dispatch
  const c = { alice: await ws.open("alice") };
  await ws.drain(c, 600);
  c.alice.send("{not json");
  c.alice.send([1, 2]);
  c.alice.send(null);
  c.alice.send({ op: "no_such_op", d: {} });
  c.alice.send({ op: "presence_update", d: { status: "sparkly" } });
  for (let i = 0; i < 5; i++) c.alice.send({ op: "game_join_offer", d: null });
  out.frames = await ws.step(c, 800);

  // ---- ws.hub refusals and ws.handler's origin check
  out.status = {};
  out.status.badTicket = await knock("/ws?ticket=nope");
  out.status.legacy = await knock("/ws?token=abc.def.ghi");
  const ticket = async (u) => (await call("POST", "/api/auth/ws-ticket", "", as(u))).json?.data?.ticket;
  out.status.origin = await knock(`/ws?ticket=${await ticket("alice")}`, { Origin: "https://evil.test" });
  // A bumped token version or a suspension also ends the ticket's session,
  // so both servers refuse these at session validation, before the
  // revoked/suspended gates (no row).
  const bobTicket = await ticket("bob");
  q(`UPDATE users SET token_version = token_version + 1 WHERE id='${id("bob")}'`);
  out.status.revoked = await knock(`/ws?ticket=${bobTicket}`);
  const carolTicket = await ticket("carol");
  q(`UPDATE users SET is_platform_banned = 1 WHERE id='${id("carol")}'`);
  out.status.suspended = await knock(`/ws?ticket=${carolTicket}`);

  await sleep(2500);
  out.rows = mask(rows(since));
} finally {
  ws.closeAll();
}
h.done(out);
