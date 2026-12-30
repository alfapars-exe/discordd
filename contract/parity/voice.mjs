// Voice and LiveKit on a fresh database, against a fake LiveKit (a local
// HTTP server that records every Twirp call and serves /metrics; nothing
// reaches a real LiveKit). Covers the voice token and screen-share token
// refusals and grants (tokens compared by decoded claims with times
// masked), Server-Timing, the voice states route, the WebSocket voice ops
// (join, state, watch, admin mute, move, disconnect, leave, the orphan
// sweep) with the frames every client receives and the LiveKit calls they
// cause, entrance sounds, the media broadcasts, soundboard play
// and clip recording over a live voice state, the group call token, the
// webhook's verification and event logging, and the LiveKit admin routes
// (create, update, quota, metrics, history and time series) with the
// metrics collector's startup snapshot. Run once per server and diff.
// Usage: node contract/parity/voice.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { createHash, createHmac, randomBytes } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const b64url = (b) => Buffer.from(b).toString("base64url");

// ---- the fake LiveKit
const calls = [];
const METRICS = [
  "# HELP go_goroutines x", "go_goroutines 42", "process_resident_memory_bytes 1.5e+06", "livekit_room_total 2",
  "livekit_participant_total 5", "livekit_track_published_total{kind=\"audio\"} 3", "livekit_track_published_total{kind=\"video\"} 1",
  "livekit_track_subscribed_total 7", "livekit_packet_bytes{direction=\"incoming\"} 1000", "livekit_packet_bytes{direction=\"outgoing\"} 2000",
  "livekit_packet_total{direction=\"incoming\"} 10", "livekit_packet_total{direction=\"outgoing\"} 20", "livekit_nack_total{a=\"1\"} 4",
  "process_cpu_seconds_total 12.5", "",
].join("\n");
const decodeJwt = (t) => {
  if (!t) return null;
  const [h, c] = t.replace(/^Bearer /, "").split(".");
  try { return { header: JSON.parse(Buffer.from(h, "base64url")), claims: JSON.parse(Buffer.from(c, "base64url")) }; } catch { return "undecodable"; }
};
const fake = http.createServer((req, res) => {
  const chunks = [];
  req.on("data", (d) => chunks.push(d));
  req.on("end", () => {
    if (req.url === "/metrics") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(METRICS);
      return;
    }
    calls.push({ method: req.method, path: req.url, type: req.headers["content-type"] ?? null, auth: req.headers.authorization ?? null, body: [...Buffer.concat(chunks)].map((b) => (b >= 0x20 && b < 0x7f && b !== 0x3c ? String.fromCharCode(b) : `<${b.toString(16).padStart(2, "0")}>`)).join("") });
    res.writeHead(200, { "Content-Type": "application/protobuf" });
    res.end();
  });
});
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
const LK = `ws://127.0.0.1:${fake.address().port}`;
const LK_KEY = "devkey", LK_SECRET = "devsecret-0123456789abcdef0123456789";

const h = await open(exe, port);
const { q, call, anon, users, as } = h;

// ---- masking
const mask = (s) => s.split(`127.0.0.1:${fake.address().port}`).join("FAKE_LK")
  .replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
    (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,9})?$/.test(frac) ? "ok" : `frac${frac}`}]`))
  .replace(/"(?:[^"\\]|\\.)*"/g, (x) => x.replace(/\b[0-9a-f]{16}(\b|(?=_))/g, "HEX16").replace(/\b[0-9a-f]{32}\b/g, "HEX32"));
// Ids are relabeled only inside JSON strings: a float's digits can look
// like one.
const inStrings = (s, f) => s.replace(/"(?:[^"\\]|\\.)*"/g, f);
const anonAll = (s) => inStrings(s, (x) => anon(x.replace(/\b([0-9a-f]{16})_ss\b/g, (m, y) => `${anon(y)}_ss`)));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anonAll(JSON.stringify(v)))));
const claimsOf = (jwt) => {
  const d = decodeJwt(jwt);
  if (!d || typeof d === "string") return d;
  const c = { ...d.claims };
  const ttl = c.exp !== undefined && c.nbf !== undefined ? c.exp - c.nbf : null;
  for (const k of ["exp", "nbf", "iat"]) if (k in c) c[k] = typeof c[k];
  return { header: d.header, claims: norm(c), ttl };
};
// e2ee material is random: keep its shape.
const shape = (s) => (typeof s === "string" ? `${s.length}:${/^[A-Za-z0-9_-]*$/.test(s) ? "b64url" : /^[A-Za-z0-9+/=]*$/.test(s) ? "b64" : "other"}` : s);
const SECRET_KEYS = new Set(["e2ee_passphrase", "e2ee_key_context", "passphrase", "key_context"]);
const unwrap = (v) => {
  if (Array.isArray(v)) return v.map(unwrap);
  if (!v || typeof v !== "object") return v;
  const o = {};
  for (const [k, x] of Object.entries(v)) o[k] = k === "token" && typeof x === "string" ? claimsOf(x) : SECRET_KEYS.has(k) ? shape(x) : unwrap(x);
  return o;
};
const tokenData = (d) => norm(unwrap(d));
const timing = (v) => (v == null ? null : v.replace(/dur=[0-9.]+/g, "dur=N"));
const sortIds = (d) => {
  if (d && typeof d === "object") for (const k of ["included_user_ids", "excluded_user_ids"]) if (Array.isArray(d[k])) d[k].sort();
  return d;
};
const sum = (r, data = (d) => sortIds(norm(d))) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : data(r.json?.data)];
const send = async (method, path, body, u, extra = {}) => {
  const r = await fetch(`http://127.0.0.1:${port}${path}`, { method, headers: { "Content-Type": "application/json", ...(u ? as(u) : {}), ...extra }, body: body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)) });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, text, timing: r.headers.get("server-timing") };
};
const takeCalls = () => calls.splice(0).map((c) => JSON.stringify(norm({ ...c, auth: c.auth === null ? null : claimsOf(c.auth) }))).sort();

// ---- a minimal WebSocket client (as in ws.mjs)
function frameOut(opcode, payload) {
  const data = Buffer.from(payload);
  const m = randomBytes(4);
  let head;
  if (data.length < 126) head = Buffer.from([0x80 | opcode, 0x80 | data.length]);
  else { head = Buffer.alloc(4); head[0] = 0x80 | opcode; head[1] = 0x80 | 126; head.writeUInt16BE(data.length, 2); }
  const body = Buffer.alloc(data.length);
  for (let i = 0; i < data.length; i++) body[i] = data[i] ^ m[i % 4];
  return Buffer.concat([head, m, body]);
}
function connect(path) {
  const headers = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, path, headers, agent: false });
    req.on("error", reject);
    req.on("response", (res) => reject(new Error(`no upgrade: ${res.statusCode}`)));
    req.on("upgrade", (res, socket, head) => {
      const c = { frames: [] };
      let buf = head;
      const parse = () => {
        for (;;) {
          if (buf.length < 2) return;
          const op = buf[0] & 0x0f;
          let len = buf[1] & 0x7f, off = 2;
          if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
          else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
          if (buf.length < off + len) return;
          const p = buf.subarray(off, off + len);
          buf = buf.subarray(off + len);
          if (op === 1) c.frames.push(JSON.parse(p.toString("utf8")));
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("error", () => {});
      parse();
      c.send = (v) => socket.write(frameOut(1, JSON.stringify(v)));
      c.take = () => c.frames.splice(0);
      c.end = () => { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); };
      resolve(c);
    });
    req.end();
  });
}
const normFrame = (f) => {
  const g = structuredClone(f);
  if (typeof g.seq === "number") g.seq = "N";
  if (g.d?.online_user_ids) g.d.online_user_ids = g.d.online_user_ids.map(anon).sort();
  // voice_states_sync / snapshots list states in map order.
  const h2 = JSON.parse(mask(anonAll(JSON.stringify(unwrap(g)))));
  if (Array.isArray(h2.d?.states)) h2.d.states.sort((a, b) => (a.user_id < b.user_id ? -1 : 1));
  return JSON.stringify(h2);
};
const step = async (clients, wait = 1000) => {
  await sleep(wait);
  const r = {};
  // message_create of the seeded message reaches the sockets whenever the
  // channel delivery worker runs (not voice): left out.
  for (const [name, c] of Object.entries(clients)) r[name] = c.take().filter((f) => f.op !== "message_create").map(normFrame).sort();
  r.livekit = takeCalls();
  return r;
};

const out = {};
try {
  await h.register(["root", "owner", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  // The fake LiveKit for both the platform seed and the group calls.
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET, ALLOW_LIVEKIT_INSTANCE_CREATION: "true" });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  out.seeded = q(`SELECT url, is_platform_managed, max_servers FROM livekit_instances`).split(`127.0.0.1:${fake.address().port}`).join("FAKE_LK");
  // The collector's first pass scraped the fake at startup.
  await sleep(1500);
  out.collectorRows = q(`SELECT instance_id = '${lk1}', room_count, participant_count, memory_bytes, goroutines, bytes_in, bytes_out, cpu_pct, available FROM livekit_metrics_history ORDER BY id`);
  out.health = (await call("GET", "/api/health")).json?.checks?.livekit_reachable ?? null;

  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, CONNECT = 64, SPEAK = 128, STREAM = 256, MOVE = 8192, MUTE = 16384, DEAFEN = 32768, SOUNDBOARD = 65536, ENTRANCE = 1 << 21;
  const BASE = VIEW | (1 << 11) | CONNECT | SPEAK | STREAM | SOUNDBOARD | ENTRANCE;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("owner")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["owner", "alice", "bob", "carol"].map((u) => `('s1','${id(u)}',1)`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${BASE},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mod','s1','Mod','#00FF00',5,${BASE | MOVE | MUTE | DEAFEN},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("alice")}','mod','s1'),
     ${["alice", "bob", "carol"].map((u) => `('${id(u)}','every','s1')`).join(",")}`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T}), ('v2','s1','Games','voice',1,${T}),
     ('v3','s1','Locked','voice',2,${T}), ('t1','s1','general','text',3,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('v3','every',0,${CONNECT})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("owner")}','hi',${T})`);
  // Let its outbox row be delivered (to nobody) before any socket opens.
  await sleep(3000);
  // Entrance sounds: alice a server-scoped clip, bob a global preset.
  q(`INSERT INTO user_entrance_sounds(id,user_id,name,file_url,duration_ms,size) VALUES ('0123456789abcdef','${id("alice")}','Hi','/api/uploads/entrance/0123456789abcdef.wav',1500,100)`);
  q(`INSERT INTO user_entrance_selection(user_id,scope_server_id,kind,sound_id,preset) VALUES ('${id("alice")}','s1','clip','0123456789abcdef',NULL),
     ('${id("bob")}','','preset',NULL,'{"v":1,"theme":"bell","waveform":"sine","pitch":-3,"duration_ms":400}')`);

  // ---- tokens
  const tok = (u, body, path = "token") => send("POST", `/api/servers/s1/voice/${path}`, body, u);
  const tokSum = async (u, body, path) => {
    const r = await tok(u, body, path);
    return { r: sum(r, tokenData), timing: timing(r.timing) };
  };
  out.token = {
    bad: await tokSum("alice", "{"),
    noChannel: await tokSum("alice", {}),
    unknown: await tokSum("alice", { channel_id: "nope" }),
    text: await tokSum("alice", { channel_id: "t1" }),
    stranger: await tokSum("dave", { channel_id: "v1" }),
    locked: await tokSum("bob", { channel_id: "v3" }),
    ownerLocked: await tokSum("owner", { channel_id: "v3" }),
    ok: await tokSum("alice", { channel_id: "v1" }),
    screenNotJoined: await tokSum("alice", { channel_id: "v1" }, "screen-token"),
  };
  out.tokenCalls = takeCalls();

  // ---- the WebSocket voice ops
  const ticket = async (u) => (await call("POST", "/api/auth/ws-ticket", "", as(u))).json?.data?.ticket;
  const ws = {};
  // One at a time: the presence fan-out of each connection is asynchronous.
  for (const u of ["owner", "alice", "bob", "carol"]) {
    ws[u] = await connect(`/ws?ticket=${await ticket(u)}`);
    await sleep(800);
  }
  out.ready = await step(ws, 700);
  ws.alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  out.aliceJoins = await step(ws);
  ws.bob.send({ op: "voice_join", d: { channel_id: "v1", is_muted: true, is_deafened: false } });
  out.bobJoins = await step(ws);
  ws.carol.send({ op: "voice_join", d: { channel_id: "v3" } });
  ws.carol.send({ op: "voice_join", d: {} });
  out.carolRefused = await step(ws);
  out.states = {
    alice: sum(await send("GET", "/api/servers/s1/voice/states", undefined, "alice"), (d) => { const n = norm(d); return Array.isArray(n) ? n.sort((a, b) => (a.user_id < b.user_id ? -1 : 1)) : n; }),
    stranger: sum(await send("GET", "/api/servers/s1/voice/states", undefined, "dave")),
  };
  ws.alice.send({ op: "voice_state_update_request", d: { is_muted: true } });
  ws.alice.send({ op: "voice_state_update_request", d: { is_streaming: true } });
  out.aliceStreams = await step(ws);
  ws.bob.send({ op: "screen_share_watch", d: { streamer_user_id: id("alice"), watching: true } });
  out.bobWatches = await step(ws);
  out.screenToken = await tokSum("alice", { channel_id: "v1" }, "screen-token");
  out.screenTokenOther = await tokSum("bob", { channel_id: "v2" }, "screen-token");
  out.rejoinToken = await tokSum("bob", { channel_id: "v1" });

  // Soundboard play and clip recording over the live voice state.
  q(`INSERT INTO soundboard_sounds(id,server_id,name,emoji,file_url,file_size,duration_ms,uploaded_by,created_at) VALUES
     ('snd1','s1','Horn','📯','/uploads/soundboard/h.ogg',100,1200,'${id("owner")}',${T})`);
  out.play = {
    ok: sum(await send("POST", "/api/servers/s1/soundboard/sounds/snd1/play", "", "alice")),
    notInVoice: sum(await send("POST", "/api/servers/s1/soundboard/sounds/snd1/play", "", "carol")),
    missing: sum(await send("POST", "/api/servers/s1/soundboard/sounds/nope/play", "", "alice")),
  };
  out.playFrames = await step(ws);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"privacy":{"clipVoiceConsent":true}}')`);
  out.clips = {
    consent: sum(await send("GET", "/api/servers/s1/voice/clips/consent?channel_id=v1", undefined, "alice")),
    consentOther: sum(await send("GET", "/api/servers/s1/voice/clips/consent?channel_id=v2", undefined, "alice")),
    startBad: sum(await send("POST", "/api/servers/s1/voice/clips/start", "{", "alice")),
    startNotIn: sum(await send("POST", "/api/servers/s1/voice/clips/start", { channel_id: "v1" }, "carol")),
  };
  const started = await send("POST", "/api/servers/s1/voice/clips/start", { channel_id: "v1" }, "alice");
  out.clips.start = sum(started);
  const rec = started.json?.data?.recording_id;
  out.clips.stopOther = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v1", duration_ms: 5000 }, "bob"));
  out.clips.stopNoChannel = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { duration_ms: 5000 }, "alice"));
  out.clips.stopNegative = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v1", duration_ms: -1 }, "alice"));
  out.clips.stopTooLong = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v1", duration_ms: 3600001 }, "alice"));
  out.clips.stopWrongChannel = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v2", duration_ms: 5000 }, "alice"));
  out.clips.stop = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v1", duration_ms: 5000 }, "alice"));
  out.clips.stopAgain = sum(await send("POST", `/api/servers/s1/voice/clips/${rec}/stop`, { channel_id: "v1", duration_ms: 5000 }, "alice"));
  out.clipFrames = await step(ws, 300);

  // Moderation: a member without the permission is ignored.
  ws.carol.send({ op: "voice_admin_state_update", d: { target_user_id: id("bob"), is_server_muted: true } });
  ws.carol.send({ op: "voice_disconnect_user", d: { target_user_id: id("bob") } });
  out.carolDenied = await step(ws);
  ws.owner.send({ op: "voice_admin_state_update", d: { target_user_id: id("bob"), is_server_muted: true, is_server_deafened: true } });
  out.ownerMutesBob = await step(ws, 1500);
  ws.owner.send({ op: "voice_admin_state_update", d: { target_user_id: id("bob"), is_server_muted: false } });
  out.ownerUnmutesBob = await step(ws, 1500);
  ws.owner.send({ op: "voice_move_user", d: { target_user_id: id("alice"), target_channel_id: "v2" } });
  out.moveAlice = await step(ws, 2000);
  ws.alice.send({ op: "voice_join", d: { channel_id: "v2" } });
  out.aliceFollows = await step(ws, 1500);
  ws.owner.send({ op: "voice_disconnect_user", d: { target_user_id: id("bob") } });
  out.disconnectBob = await step(ws, 1500);
  ws.alice.send({ op: "voice_activity", d: {} });
  ws.alice.send({ op: "voice_leave", d: {} });
  out.aliceLeaves = await step(ws, 1500);
  await sleep(5500);
  out.activity = q(`SELECT username, last_voice_activity IS NOT NULL FROM users ORDER BY username`);
  out.audit = norm(q(`SELECT server_id, event_type, actor_user_id, target_user_id, metadata FROM audit_logs ORDER BY event_type, metadata`).split("\n"));
  q(`INSERT INTO member_timeouts(server_id,user_id,expires_at,applied_by) VALUES ('s1','${id("bob")}',now() + interval '1 hour','${id("owner")}')`);
  out.timedOut = await tokSum("bob", { channel_id: "v1" });

  // ---- webhook
  const hook = async (body, { key = LK_KEY, secret = LK_SECRET, sha, raw } = {}) => {
    const now = Math.floor(Date.now() / 1000);
    const claims = { iss: key, nbf: now - 5, exp: now + 300, sha256: sha ?? createHash("sha256").update(body).digest("base64") };
    const unsigned = `${b64url(JSON.stringify({ alg: "HS256", typ: "JWT" }))}.${b64url(JSON.stringify(claims))}`;
    const jwt = `${unsigned}.${createHmac("sha256", secret).update(unsigned).digest("base64url")}`;
    const r = await send("POST", "/api/livekit/webhook", body, undefined, { "Content-Type": "application/webhook+json", ...(raw !== undefined ? (raw === null ? {} : { Authorization: raw }) : { Authorization: jwt }) });
    return [r.status, r.text];
  };
  const ev = (event, room, identity, extra = {}) => JSON.stringify({ event, room: { name: room, sid: "RM_1" }, participant: { identity, sid: "PA_1", name: "n" }, id: "EV_1", createdAt: "1735732800", ...extra });
  out.webhook = {
    none: await hook(ev("participant_joined", "s1:v1", id("alice")), { raw: null }),
    garbage: await hook(ev("participant_joined", "s1:v1", id("alice")), { raw: "x.y.z" }),
    wrongKey: await hook(ev("participant_joined", "s1:v1", id("alice")), { key: "nokey" }),
    wrongSecret: await hook(ev("participant_joined", "s1:v1", id("alice")), { secret: "other" }),
    badSha: await hook(ev("participant_joined", "s1:v1", id("alice")), { sha: "AAAA" }),
    joined: await hook(ev("participant_joined", "s1:v1", id("carol"))),
    joinedScreen: await hook(ev("participant_joined", "s1:v2", `${id("carol")}_ss`)),
    left: await hook(JSON.stringify({ event: "participant_left", room: { name: "s1:v1" }, participant: { identity: id("carol"), disconnectReason: "CLIENT_INITIATED" }, createdAt: "1735732801" })),
    leftDup: await hook(JSON.stringify({ event: "participant_left", room: { name: "s1:v1" }, participant: { identity: id("carol"), disconnectReason: "DUPLICATE_IDENTITY" }, createdAt: "1735732802" })),
    finished: await hook(JSON.stringify({ event: "room_finished", room: { name: "s1:v1" } })),
    badRoom: await hook(ev("participant_joined", "noserver", id("carol"))),
    unknownField: await hook(JSON.stringify({ event: "participant_joined", room: { name: "s1:v1" }, participant: { identity: id("carol") }, whatever: 1 })),
    notJson: await hook("{"),
  };
  await sleep(1500);
  out.webhookCalls = takeCalls();
  // The event lines AppLog.Log writes (Go's logx sink also copies warn and
  // error records into app_logs, which Rust does not; PARITY.md).
  out.webhookLogs = norm(q(`SELECT level, message, metadata FROM app_logs WHERE category='livekit' AND metadata LIKE '%livekit_event%'`)
    .split("\n").map((l) => l.replace(/"request_id":"[^"]*"/, '"request_id":"RID"'))).sort();

  // ---- group call token
  q(`INSERT INTO group_dm_channels(id,owner_id,name,key_epoch,call_room_key) VALUES ('gdm_1','${id("alice")}','G',3,'roomkey1')`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('gdm_1','${id("alice")}'),('gdm_1','${id("bob")}')`);
  out.groupCall = {
    member: sum(await send("POST", "/api/group-dms/gdm_1/call-token", undefined, "bob"), tokenData),
    stranger: sum(await send("POST", "/api/group-dms/gdm_1/call-token", undefined, "carol"), tokenData),
  };

  // ---- LiveKit admin
  const adm = (method, path, body) => send(method, `/api/admin${path}`, body, "root").then((r) => sum(r));
  out.admin = {
    member: sum(await send("GET", "/api/admin/livekit/quota", undefined, "alice")),
    createBad: await adm("POST", "/livekit-instances", "{"),
    createNoUrl: await adm("POST", "/livekit-instances", { api_key: "k", api_secret: "s" }),
    createNeg: await adm("POST", "/livekit-instances", { url: LK, api_key: "k", api_secret: "s", max_servers: -1 }),
    create: await adm("POST", "/livekit-instances", { url: LK, api_key: "k2", api_secret: "s2", max_servers: 3, is_platform_managed: true }),
  };
  const lk2 = q(`SELECT id FROM livekit_instances WHERE id <> '${lk1}' ORDER BY created_at LIMIT 1`);
  Object.assign(out.admin, {
    update: await adm("PATCH", `/livekit-instances/${lk2}`, { url: LK, api_key: "k3", api_secret: "s3", max_servers: 4 }),
    updateMissing: await adm("PATCH", "/livekit-instances/nope", { url: LK, api_key: "k3", api_secret: "s3" }),
    quotaBad: await adm("PATCH", `/livekit-instances/${lk2}/quota`, { monthly_quota_minutes: -1 }),
    quota: await adm("PATCH", `/livekit-instances/${lk2}/quota`, { monthly_quota_minutes: 900, quota_reset_day: 5, auto_switch_enabled: false, switch_threshold_minutes: 10 }),
    report: await adm("GET", "/livekit/quota"),
    metrics: await adm("GET", `/livekit-instances/${lk1}/metrics`),
    metricsMissing: await adm("GET", "/livekit-instances/nope/metrics"),
  });
  q(`INSERT INTO livekit_metrics_history(instance_id,room_count,participant_count,memory_bytes,goroutines,cpu_pct,bandwidth_in_bps,bandwidth_out_bps,screen_share_count,available,collected_at) VALUES
     ('${lk2}',1,3,1000,10,12.5,100.25,200,1,1,now() - interval '2 hours'), ('${lk2}',2,4,3001,20,7.25,50,0.5,0,1,now() - interval '2 hours' + interval '1 minute'),
     ('${lk2}',9,9,9,9,99,99,99,9,0,now() - interval '1 hour'), ('${lk2}',5,7,2000,30,1.125,1e-7,3e21,2,1,now() - interval '3 days'),
     ('${lk2}',6,1,500,5,0,0,0,0,1,now() - interval '20 days')`);
  for (const p of ["", "24h", "7d", "30d", "1y"]) {
    out.admin[`history${p}`] = await adm("GET", `/livekit-instances/${lk2}/metrics/history${p ? `?period=${p}` : ""}`);
    // Bucket starts depend on the clock; keep the values and how many.
    const ts = await send("GET", `/api/admin/livekit-instances/${lk2}/metrics/timeseries${p ? `?period=${p}` : ""}`, undefined, "root");
    out.admin[`series${p}`] = sum(ts);
  }
  out.admin.historyMissing = await adm("GET", "/livekit-instances/nope/metrics/history");
  out.admin.seriesEmpty = await adm("GET", `/livekit-instances/${lk1}/metrics/timeseries?period=7d`);
  out.admin.rows = q(`SELECT is_platform_managed, max_servers, monthly_quota_minutes, quota_reset_day, auto_switch_enabled, switch_threshold_minutes FROM livekit_instances ORDER BY created_at`);
  out.adminCalls = takeCalls();

  // ---- the media broadcasts (soundboard, cosmetics, media labels)
  out.media = {};
  const B = "XBOUNDARYx";
  const mp3 = Buffer.concat([Buffer.from("ID3\x03\x00\x00\x00\x00\x00\x00"), Buffer.alloc(200, 7)]);
  const formBody = Buffer.concat([
    Buffer.from(`--${B}\r\nContent-Disposition: form-data; name="name"\r\n\r\nBoom\r\n--${B}\r\nContent-Disposition: form-data; name="duration_ms"\r\n\r\n1500\r\n`),
    Buffer.from(`--${B}\r\nContent-Disposition: form-data; name="file"; filename="boom.mp3"\r\nContent-Type: audio/mpeg\r\n\r\n`), mp3, Buffer.from(`\r\n--${B}--\r\n`)]);
  out.media.soundCreate = sum(await call("POST", "/api/servers/s1/soundboard/sounds", formBody, { ...as("owner"), "Content-Type": `multipart/form-data; boundary=${B}` }));
  out.media.soundCreateFrames = await step(ws, 700);
  out.media.soundUpdate = sum(await send("PATCH", "/api/servers/s1/soundboard/sounds/snd1", { name: "Horn <2>" }, "owner"));
  out.media.soundUpdateFrames = await step(ws, 700);
  out.media.soundDelete = sum(await send("DELETE", "/api/servers/s1/soundboard/sounds/snd1", undefined, "owner"));
  out.media.soundDeleteFrames = await step(ws, 700);
  const C = "/api/users/me/cosmetics";
  out.media.equipGlobal = sum(await send("PUT", `${C}/equipped`, { scope: "global", slots: { avatar_frame: "b_frame_aurora", nameplate: "b_plate_dusk" } }, "carol"));
  out.media.equipGlobalFrames = await step(ws, 700);
  out.media.equipSame = sum(await send("PUT", `${C}/equipped`, { scope: "global", slots: { avatar_frame: "b_frame_aurora" } }, "carol"));
  out.media.equipSameFrames = await step(ws, 700);
  out.media.equipServer = sum(await send("PUT", `${C}/equipped`, { scope: "s1", slots: { nameplate: null, name_style: "b_name_gold" } }, "carol"));
  out.media.equipServerFrames = await step(ws, 700);
  out.media.plainOn = sum(await send("PUT", `${C}/plain-servers/s1`, { plain: true }, "carol"));
  out.media.plainOnFrames = await step(ws, 700);
  out.media.plainAgain = sum(await send("PUT", `${C}/plain-servers/s1`, { plain: true }, "carol"));
  out.media.plainOff = sum(await send("PUT", `${C}/plain-servers/s1`, { plain: false }, "carol"));
  out.media.plainOffFrames = await step(ws, 700);
  const ref = { source_kind: "channel", channel_id: "t1", message_id: "m1", revision: "original", fingerprint: "a".repeat(64) };
  out.media.labelSet = sum(await send("PUT", "/api/users/me/media-label", { ...ref, label: "sexual", expected_version: "" }, "alice"));
  out.media.labelSetFrames = await step(ws, 700);
  const ver = q(`SELECT version FROM private_media_labels WHERE message_id='m1'`);
  out.media.labelDelete = sum(await send("DELETE", "/api/users/me/media-label", { ...ref, expected_version: ver }, "alice"));
  out.media.labelDeleteFrames = await step(ws, 700);

  // The orphan sweep: a member whose socket closes while in voice is
  // removed after the 35 s grace (swept every 5 s).
  ws.carol.send({ op: "voice_join", d: { channel_id: "v1" } });
  out.carolJoins = await step(ws);
  ws.carol.end();
  delete ws.carol;
  await sleep(43000);
  out.orphanSwept = await step(ws, 2000);

  for (const c of Object.values(ws)) c.end();
  // Every row the services write themselves (logx-sink rows carry a
  // "component" key and are Go-only; PARITY.md). The hub's "user fully
  // disconnected" rows (category ws) are a hub difference, outside voice.
  await sleep(1500);
  out.appLogs = norm(q(`SELECT level, category, user_id, server_id, message, metadata FROM app_logs WHERE metadata NOT LIKE '%"component"%' AND category <> 'ws'`)
    .split("\n").map((l) => l.replace(/"request_id":"[^"]*"/, '"request_id":"RID"')
      // The sweep runs every 5 s: 35 to 40 s offline on both servers.
      .replace(/"offline_seconds":"(3[5-9]|40)"/, '"offline_seconds":"35..40"'))).sort();
  await sleep(500);
  // runtime_telemetry is Go's periodic runtime stats logger, not ported.
  out.tables = h.tables().replace(/runtime_telemetry=\d+,/, "");
} catch (e) {
  out.error = String(e.stack ?? e);
}
fake.close();
h.done(out);
