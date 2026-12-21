// The error records of a failed viewer lookup (allowedViewers) on a fresh
// database: a pin, an unpin, a reaction and a channel delivery whose bulk
// permission read fails must each leave the app_logs row Go writes
// (service.pin, service.reaction and service.message "bulk permission
// resolve failed", with the channel and the error text), and nothing is
// broadcast.
//
// How the read is made to fail without a database fault: the actor's own
// permission on a thread is cached (30 s) while the thread is intact; then
// the thread loses its parent by SQL, which no cache hears about. The
// actor's checks still pass from the cache, but the bulk read for the other
// online member, who has no cached entry, cannot find the thread's policy
// channel.
// Run once per server and diff.
// Usage: node contract/parity/viewers-errors.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,5}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anon(JSON.stringify(v)))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : norm(r.json?.data)];
const send = (method, path, body, u) => call(method, path, body == null ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u));
// The records of the three services. The app log groups equal records per
// flush batch, so the rows are summed here; a delivery is retried with a
// growing delay, so how often its record repeated is timing and only "at
// least once" is kept.
const records = (since) => norm(JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.component, t.message, t.metadata), '[]') FROM (
  SELECT level, category, user_id, server_id, message, metadata, component, event_code, error_kind,
         CASE WHEN component = 'service.message' THEN (sum(occurrence_count) >= 1)::text ELSE sum(occurrence_count)::text END AS occurrences
  FROM app_logs WHERE created_at > '${since}'::timestamptz AND component IN ('service.pin','service.reaction','service.message')
  GROUP BY level, category, user_id, server_id, message, metadata, component, event_code, error_kind) t`) || "[]"));

const out = {};
const ws = wsClients(h, port);
try {
  await h.register(["owner", "alice", "bob"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, MANAGE = 1 << 4;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob"].map((u) => `('s1','${id(u)}')`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mod','s1','Mod','#00FF00',5,${VIEW | READ | SEND | MANAGE},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),
     ('${id("alice")}','mod','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m0','t1','${id("alice")}','starter',${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at,parent_channel_id,starter_message_id) VALUES ('th1','s1','side','thread',1,${T},'t1','m0')`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','th1','${id("alice")}','in the thread',${T}),
     ('m2','th1','${id("alice")}','pinned before',${T} + interval '1 second')`);
  q(`INSERT INTO pinned_messages(id,message_id,channel_id,pinned_by,created_at) VALUES ('pin1','m2','th1','${id("alice")}',${T})`);

  const S = "/api/servers/s1";
  const c = { alice: await ws.open("alice"), bob: await ws.open("bob") };
  await ws.drain(c, 600);
  await sleep(1500);
  const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);

  // Intact thread: alice's permission is read and cached; bob never reads.
  out.history = sum(await send("GET", `${S}/channels/th1/messages`, null, "alice")).slice(0, 3);
  out.intactFrames = await ws.step(c, 400);
  // The thread loses its parent behind the server.
  q(`UPDATE channels SET parent_channel_id = NULL WHERE id = 'th1'`);

  out.pin = sum(await send("POST", `${S}/channels/th1/messages/m1/pin`, null, "alice"));
  out.pinFrames = await ws.step(c, 500);
  out.unpin = sum(await send("DELETE", `${S}/channels/th1/messages/m2/pin`, null, "alice"));
  out.unpinFrames = await ws.step(c, 500);
  out.react = sum(await send("POST", `${S}/messages/m1/reactions`, { emoji: "👍" }, "alice"));
  out.reactFrames = await ws.step(c, 500);
  // A send: the outbox worker cannot name the viewers and retries.
  out.send = sum(await send("POST", `${S}/channels/th1/messages`, { content: "after the break" }, "alice"));
  out.sendFrames = await ws.step(c, 2500);

  out.records = records(since);
  out.rows = {
    pins: q(`SELECT message_id FROM pinned_messages ORDER BY message_id`),
    reactions: anon(q(`SELECT message_id, user_id, emoji FROM reactions ORDER BY 1`)),
    outbox: q(`SELECT op, published_at IS NULL, last_error FROM channel_delivery_outbox ORDER BY event_id`),
  };
} catch (e) {
  out.error = String(e.stack ?? e);
}
ws.closeAll();
h.done(out);
