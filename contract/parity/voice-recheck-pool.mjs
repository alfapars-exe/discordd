// The voice access recheck under a small connection pool
// (POSTGRES_MAX_OPEN_CONNS=3), against a fake LiveKit (a local HTTP server
// that answers every Twirp call with 200; nothing reaches a real LiveKit).
//
// Seven role permission edits arrive at once while a member sits in a voice
// channel; one of them takes the member's Connect permission away. Every
// edit invalidates all permissions and rechecks every voice session. A
// request must not need a second pooled connection for that recheck while it
// still holds its own: with three connections, three such requests would
// wait on each other until the pool's acquire timeout (10 s), the rechecks
// would be skipped with "voice permission recheck failed", and the member
// would stay in the channel until some later recheck.
// Expected on both servers: every edit answers 200 well inside the timeout,
// no recheck fails, and the member is out of the channel.
// Run once per server and diff.
// Usage: node contract/parity/voice-recheck-pool.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- the fake LiveKit
const fake = http.createServer((req, res) => {
  req.on("data", () => {});
  req.on("end", () => {
    if (req.url === "/metrics") { res.writeHead(200, { "Content-Type": "text/plain" }); res.end("go_goroutines 1\n"); return; }
    if (req.url.startsWith("/rtc")) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { "Content-Type": "application/protobuf" });
    res.end();
  });
});
fake.on("upgrade", (req, socket) => socket.destroy());
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
const LK = { LIVEKIT_URL: `ws://127.0.0.1:${fake.address().port}`, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789" };

const h = await open(exe, port);
const { q, call, users, as } = h;
const out = {};
const ws = wsClients(h, port);
try {
  await h.register(["owner", "bob", "carol"]);
  const id = (u) => users[u].id;
  // The first start with LiveKit configured seeds the platform instance.
  await h.restart(LK);
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, SEND = 1 << 11, CONNECT = 64, SPEAK = 128;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("owner")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["owner", "bob", "carol"].map((u) => `('s1','${id(u)}',1)`).join(",")}`);
  const extra = ["r1", "r2", "r3", "r4", "r5", "r6"];
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | SEND | SPEAK},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}),
     ('conn','s1','Connect','#00FF00',1,${VIEW | CONNECT},0,0,1,${T}),
     ${extra.map((r, i) => `('${r}','s1','Extra ${i}','#0000FF',${i + 2},${VIEW | SEND},0,0,1,${T})`).join(",")}`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),
     ('${id("bob")}','every','s1'),('${id("bob")}','conn','s1'),('${id("carol")}','every','s1'),('${id("carol")}','conn','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
  // The small pool: Go keeps one of its connections for the backend owner.
  await h.restart({ ...LK, POSTGRES_MAX_OPEN_CONNS: "3" });
  await sleep(500);

  const states = async () => (JSON.parse((await call("GET", "/api/servers/s1/voice/states", undefined, as("owner"))).text)?.data ?? []).map((s) => h.anon(s.user_id)).sort();
  const c = {};
  for (const u of ["bob", "carol"]) {
    c[u] = await ws.open(u);
    await sleep(300);
    c[u].send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(500);
  }
  await ws.drain(c, 800);
  out.inVoice = await states();

  const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);
  const patch = (role, permissions) => call("PATCH", `/api/servers/s1/roles/${role}`, JSON.stringify({ permissions }), as("owner"));
  const started = Date.now();
  const answers = await Promise.all([...extra.map((r) => patch(r, VIEW)), patch("conn", VIEW)]);
  const elapsed = Date.now() - started;
  out.statuses = answers.map((r) => r.status);
  // The pool's acquire timeout is 10 s: a request that had to wait for a
  // second connection would take at least that long.
  out.insideTimeout = elapsed < 8000;
  if (!out.insideTimeout) process.stderr.write(`role edits took ${elapsed} ms\n`);
  await sleep(1500);
  out.afterEdits = await states();
  out.forceDisconnects = Object.fromEntries(Object.entries(c).map(([u, cl]) => [u, cl.take().filter((f) => f.op === "voice_force_disconnect").length]));
  await sleep(1500);
  out.recheckFailures = q(`SELECT count(*) FROM app_logs WHERE created_at > '${since}'::timestamptz AND message = 'voice permission recheck failed'`);
  out.roles = q(`SELECT id, permissions FROM roles WHERE server_id='s1' ORDER BY id`);
} catch (e) {
  out.error = String(e.stack ?? e);
}
ws.closeAll();
fake.close();
h.done(out);
