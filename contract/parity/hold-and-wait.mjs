// A request must not keep a pooled connection while it asks for another one.
// Where one does, as many of them as the pool has free connections wait for
// each other, and the whole server waits with them.
//
// Two parts:
// - "many": private images, preference updates, group reads and DM accepts,
//   10 and 30 at once on the pool as it comes (8 connections);
// - "one": every other place that read twice, alone, with one free
//   connection (POSTGRES_MAX_OPEN_CONNS=2: the backend owner keeps the
//   other). A single request then hangs if it holds one and asks again.
// Every step reports its statuses and whether all came within QUICK_MS, so
// that a limit on the wait for a connection cannot hide such a place; after
// each, a plain read must answer. Then a game update while no connection
// comes free: after its five seconds the old game is withdrawn. Last, two
// stops, each with a WebSocket client that has just reported a game: one
// while requests wait for a connection that does not come, one right after a
// burst. The server must be gone in seconds.
//
// Usage: node contract/parity/hold-and-wait.mjs <server-exe> <port> [step]
//   [step]: only the steps whose name begins so; a server that hangs in one
//   step fails all that follow.
// Run once per server and diff.
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import http from "node:http";
import { join } from "node:path";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, only = ""] = process.argv.slice(2);
const QUICK_MS = 10_000, GIVE_UP_MS = 40_000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// A LiveKit that answers every call, for the voice context of a game join.
const fake = http.createServer((req, res) => {
  req.resume();
  req.on("end", () => { res.writeHead(req.url.startsWith("/rtc") ? 404 : 200, { "Content-Type": "application/protobuf" }); res.end(); });
});
fake.on("upgrade", (_, socket) => socket.destroy());
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
const LK = { LIVEKIT_URL: `ws://127.0.0.1:${fake.address().port}`, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789" };

const h = await open(exe, port, { wrap: ctrlrun(), env: LK });
const { q, call, users, as } = h;
const out = {};
let lock = null;
const one = async (method, path, user, body) => {
  try {
    const r = await fetch(h.base + path, { method, signal: AbortSignal.timeout(GIVE_UP_MS), body: body && JSON.stringify(body),
      headers: { ...as(user), ...(body ? { "Content-Type": "application/json" } : {}) } });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json };
  } catch (e) {
    return { status: e.name === "TimeoutError" ? "gave up" : "no answer" };
  }
};
const step = async (name, requests) => {
  if (!name.startsWith(only)) return [];
  const start = Date.now();
  const all = await Promise.all(requests.map((r) => one(...r)));
  const took = Date.now() - start;
  if (took >= QUICK_MS) process.stderr.write(`${name} took ${took} ms\n`);
  const statuses = {};
  for (const r of all) statuses[r.status] = (statuses[r.status] ?? 0) + 1;
  out[name] = { statuses, quick: took < QUICK_MS, after: (await one("GET", "/api/servers", "alice")).status };
  return all;
};
// Two requests that wait for a table lock, on both free connections of a pool
// of three.
const waiting = () => q("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat' AND wait_event_type='Lock'");
const park = async () => {
  const url = JSON.parse(readFileSync(join(h.runDir, "hichat-e2e-postgres.json"), "utf8")).url;
  const db = new URL(url.replace(/^postgres(ql)?:/, "http:")).pathname.slice(1);
  lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At"], { stdio: ["pipe", "ignore", "inherit"] });
  lock.stdin.write("BEGIN;\nLOCK TABLE server_stickers IN ACCESS EXCLUSIVE MODE;\n");
  for (let i = 0; i < 100 && q("SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE c.relname='server_stickers' AND l.mode='AccessExclusiveLock' AND l.granted") !== "1"; i++) await sleep(100);
  const parked = [one("GET", "/api/servers/s1/stickers", "alice"), one("GET", "/api/servers/s1/stickers", "alice")];
  for (let i = 0; i < 100 && waiting() !== "2"; i++) await sleep(100);
  return parked;
};
const unpark = async () => {
  lock.stdin.end("ROLLBACK;\n");
  await new Promise((done) => lock.on("close", done));
  lock = null;
};
// The console's stop: its exit code, and whether it was over in 20 s.
const stop = async () => {
  const server = h.proc(), start = Date.now();
  const gone = new Promise((r) => server.once("exit", (code) => r(code)));
  server.stdin.write("break\n");
  const code = await Promise.race([gone, sleep(60_000).then(() => "still running after 60 s")]);
  process.stderr.write(`stop took ${Date.now() - start} ms\n`);
  return { code, quick: Date.now() - start < 20_000 };
};
const range = (n, f) => Array.from({ length: n }, (_, i) => f(i));

try {
  const pals = ["bob", "carol", "dave", "erin", "gina", "hal", "ian", "joe", "kim"];
  await h.register(["alice", ...pals]);
  const id = (u) => users[u].id;
  const [a, b] = [id("alice"), id("bob")];
  const VIEW = 1 << 12, SEND = 1 << 11, CONNECT = 64, EXPRESSIONS = 1 << 20;
  const everyone = ["alice", ...pals];
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','One','${a}'),('s2','Two','${a}');
INSERT INTO server_members(server_id,user_id,game_activity_audience) VALUES ${["s1", "s2"].flatMap((s) => everyone.map((u) => `('${s}','${id(u)}',1)`)).join(",")};
INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
  ('every1','s1','@everyone','#99AAB5',0,${VIEW | SEND | CONNECT},1,0,0),('every2','s2','@everyone','#99AAB5',0,${VIEW | SEND | CONNECT | EXPRESSIONS},1,0,0);
INSERT INTO user_roles(user_id,role_id,server_id) VALUES ${["1", "2"].flatMap((s) => everyone.map((u) => `('${id(u)}','every${s}','s${s}')`)).join(",")};
INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','text','text',0),('v1','s1','voice','voice',1);
INSERT INTO messages(id,channel_id,user_id,content) VALUES ('m1','t1','${a}','x');
INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${pals.map((u, i) => `('f${i}','${a}','${id(u)}','accepted')`).join(",")};
INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id)
  VALUES ('dev1','${b}','d1','x','ik','sk','sp',1,'sig',5);
INSERT INTO user_preferences(user_id,data) VALUES ('${a}','${JSON.stringify({ privacy: { shareGameActivity: true, allowFriendsToJoinGame: true, allowVoiceParticipantsToJoinGame: true } })}');`);

  // Private images: attachments of a message bob may read.
  const uploads = join(h.runDir, "data", "uploads");
  const image = (i) => `${String(i).padStart(16, "0")}_x.png`;
  const png = Buffer.concat([Buffer.from("89504e470d0a1a0a0000000d49484452", "hex"), Buffer.alloc(40, 7)]);
  mkdirSync(join(uploads, "emojis"), { recursive: true });
  for (let i = 0; i < 30; i++) writeFileSync(join(uploads, image(i)), png);
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type) VALUES ${range(30, (i) => `('a${i}','m1','x.png','/api/uploads/${image(i)}',56,'image/png')`).join(",")}`);

  // Message requests to bob, each from somebody else, each with its notice.
  q(`INSERT INTO users SELECT (jsonb_populate_record(u, jsonb_build_object('id','ux'||g,'username','ux'||g,'email',null))).* FROM users u, generate_series(1,43) g WHERE u.id='${a}';
INSERT INTO dm_channels(id,user1_id,user2_id,status,initiated_by) SELECT 'd'||g, LEAST('ux'||g,'${b}'), GREATEST('ux'||g,'${b}'),'pending','ux'||g FROM generate_series(1,43) g;
INSERT INTO notifications(id,user_id,kind,dm_channel_id,actor_id) SELECT 'n'||g,'${b}','dm_request','d'||g,'ux'||g FROM generate_series(1,43) g;
INSERT INTO dm_messages(id,dm_channel_id,user_id,content) VALUES ('dmm1','d43','ux43','x');
INSERT INTO notifications(id,user_id,kind,dm_channel_id,actor_id,message_id,payload) VALUES ('nm1','${b}','system','d43','ux43','dmm1','{"action":"incoming_message","source":"dm"}');`);

  // Three groups of alice's, and a message in each.
  const G = "/api/group-dms";
  const groups = [];
  for (const name of ["g1", "g2", "g3"]) {
    const made = await one("POST", G, "alice", { name, user_ids: pals.map(id) });
    const group = made.json?.data?.id;
    const epoch = Number(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${group}'`));
    const secret = { ciphertext: "c", sender_device_id: "aa", e2ee_metadata: "{}", key_epoch: epoch };
    const sent = await one("POST", `${G}/${group}/messages`, "alice", secret);
    groups.push({ id: group, message: sent.json?.data?.id, secret });
  }
  out.groups = groups.map((g) => Boolean(g.id && g.message));

  // ---- many at once, on the pool as it comes
  await h.restart({});
  await sleep(1000);
  for (const n of [10, 30]) {
    await step(`many images ${n}`, range(n, (i) => ["GET", `/api/uploads/${image(i)}`, "bob"]));
    await step(`many preferences ${n}`, range(n, (i) => ["PATCH", "/api/users/me/preferences", "bob", { expected_user_id: b, data: { privacy: { shareGameActivity: i % 2 === 0 } } }]));
    await step(`many group reads ${n}`, range(n, (i) => ["POST", `${G}/${groups[i % 3].id}/read`, ["alice", ...pals][i % 10], { message_id: groups[i % 3].message }]));
    await step(`many DM accepts ${n}`, range(n, (i) => ["POST", `/api/dms/channels/d${(n === 10 ? 1 : 11) + i}/accept`, "bob"]));
  }
  if ("many DM accepts 30" in out) out.accepted = q("SELECT count(*) FROM dm_channels WHERE status='accepted'");

  // ---- one free connection
  await h.restart({ POSTGRES_MAX_OPEN_CONNS: "2" });
  await sleep(1000);
  const [g1, g2, g3] = groups;
  await step("one image", [["GET", `/api/uploads/${image(0)}`, "carol"]]);
  await step("one preference", [["PATCH", "/api/users/me/preferences", "carol", { expected_user_id: id("carol"), data: { privacy: { shareGameActivity: true } } }]]);
  await step("one DM accept", [["POST", "/api/dms/channels/d41/accept", "bob"]]);
  await step("one DM decline", [["POST", "/api/dms/channels/d42/decline", "bob"]]);
  await step("one DM read", [["POST", "/api/dms/d43/read", "bob", {}]]);
  await step("one device delete", [["DELETE", "/api/devices/d1", "bob"]]);
  await step("one group send", [["POST", `${G}/${g1.id}/messages`, "alice", g1.secret]]);
  await step("one group read", [["POST", `${G}/${g1.id}/read`, "carol", { message_id: g1.message }]]);
  await step("one group message delete", [["DELETE", `${G}/${g1.id}/messages/${g1.message}`, "alice"]]);
  await step("one group member remove", [["DELETE", `${G}/${g1.id}/members/${id("kim")}`, "alice"]]);
  await step("one group leave", [["POST", `${G}/${g2.id}/leave`, "joe"]]);
  await step("one group owner leave", [["POST", `${G}/${g3.id}/leave`, "alice", { transfer_to: b }]]);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,copyable,file_url,created_by) VALUES ('00000000000000e1','s1','wave','wave',1,'/api/uploads/emojis/00000000000000e1.png','${a}')`);
  writeFileSync(join(uploads, "emojis", "00000000000000e1.png"), png);
  await step("one emoji clone", [["POST", "/api/servers/s2/emojis/clone", "alice", { source_id: "00000000000000e1" }]]);

  // A join offer of alice's, asked for by bob in the same voice channel.
  if ("one game join".startsWith(only)) {
    const ws = wsClients(h, port);
    const c = { alice: await ws.open("alice"), bob: await ws.open("bob") };
    await sleep(1500);
    const epoch = c.alice.frames.find((f) => f.op === "ready")?.d?.game_activity_epoch;
    for (const u of ["alice", "bob"]) {
      c[u].send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
      await sleep(800);
    }
    const game = "11111111-1111-4111-8111-111111111111";
    c.alice.send({ op: "game_activity_update", d: { game: { id: game, name: "Counter-Strike 2", canonical_game_id: "steam:730" } } });
    await sleep(1500);
    c.alice.send({ op: "game_join_offer", d: { request_id: "33333333-3333-4333-8333-333333333333", activity_epoch: epoch, source_game_id: game,
      canonical_game_id: "steam:730", offer_revision: 1, recipe: { adapter: "cs2-steam", lobbyId: "109212290963734529", inviterId: "76561197960265729" } } });
    await sleep(1500);
    const context = { target_user_id: a, context: "voice", server_id: "s1", channel_id: "v1" };
    const [r] = await step("one game join", [["POST", "/api/game-join/targets", "bob", { expected_user_id: b, targets: [context] }]]);
    out["one game join"].joinable = r.json?.data?.targets?.map((t) => t.joinable) ?? null;
    ws.closeAll();
    await sleep(500);
  }

  // ---- no connection free: two requests wait for a table lock
  if ("late game".startsWith(only)) {
    await h.restart({ POSTGRES_MAX_OPEN_CONNS: "3" });
    const ws = wsClients(h, port);
    const c = { alice: await ws.open("alice"), bob: await ws.open("bob") };
    await sleep(2500);
    const seen = () => c.bob.take().filter((f) => f.op === "game_activity_update").map((f) => f.d.game?.name ?? null);
    const play = (n) => c.alice.send({ op: "game_activity_update", d: { game: { id: `11111111-1111-4111-8111-11111111111${n}`, name: `game ${n}` } } });
    play(1);
    await sleep(1500);
    const before = seen();
    const parked = await park();
    seen();
    play(2);
    await sleep(3000);
    const early = seen();
    await sleep(5000);
    const late = seen();
    out["late game"] = { before, parked: waiting(), early, late };
    await unpark();
    out["late game"].answers = (await Promise.all(parked)).map((x) => x.status);
    ws.closeAll();
    await sleep(500);
  }

  // ---- the stop while no connection is free and others wait for one
  if ("late stop".startsWith(only)) {
    await h.restart({ POSTGRES_MAX_OPEN_CONNS: "3" });
    const ws = wsClients(h, port);
    const client = await ws.open("alice");
    await sleep(2500);
    const parked = await park();
    const waiters = [...parked, ...range(5, () => one("GET", "/api/servers", "bob"))];
    client.send({ op: "game_activity_update", d: { game: { id: "33333333-3333-4333-8333-333333333333", name: "game" } } });
    await sleep(1000);
    out["late stop"] = { parked: waiting(), ...(await stop()) };
    out["late stop"].answers = (await Promise.all(waiters)).map((x) => x.status);
    await unpark();
  }

  // ---- the stop, right after a burst, with a client that reports a game
  await h.restart({});
  const ws = wsClients(h, port);
  const client = await ws.open("alice");
  await sleep(1500);
  const late = range(30, (i) => one("GET", `/api/uploads/${image(i)}`, "bob"));
  client.send({ op: "game_activity_update", d: { game: { id: "22222222-2222-4222-8222-222222222222", name: "game" } } });
  await sleep(1500);
  out.ready = (await fetch(`${h.base}/api/ready`, { signal: AbortSignal.timeout(5000) }).catch(() => null))?.status ?? "no answer";
  out.stop = await stop();
  const answers = {};
  for (const r of await Promise.all(late)) answers[r.status] = (answers[r.status] ?? 0) + 1;
  out.lateImages = answers;
} catch (e) {
  out.error = String(e.stack || e);
}
lock?.kill();
h.done(out);
