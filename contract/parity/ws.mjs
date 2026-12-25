// The WebSocket hub on a fresh database: /ws refusals in Go's order (ticket,
// legacy token, revocation, suspension, then gorilla's handshake checks with
// their status texts and headers), ready and voice_states_sync, heartbeats,
// channel and DM typing with their permission filters, manual and automatic
// presence with the rows they write, the debounced offline transition, the
// outbox delivery of message_create to the channel's readers, channel events,
// the 32 KB read limit, and the bot gateway (refusals, read-only delivery,
// inbound ops ignored), the queue waker (its LISTEN connection and a
// psql-written message delivered through NOTIFY), the close handshake (the
// Close frame the server echoes) and its answers to malformed frames (Close
// 1002 with gorilla's text) and, after a restart, the enabled legacy ?token=
// path. Run once per server and diff.
// HICHAT_WS_KNOWN_DIFFERENCES=1 adds `knownDifferences`: the frames whose
// answer the Rust server cannot make equal (crates/server/parity-notes/hub.md).
// Every client speaks raw RFC 6455 over node:http, so the refusals' status,
// headers and body are visible and frames are read exactly as sent. Frames
// are compared per client and per step as a sorted set (presence callbacks
// are asynchronous); seq numbers, ids and times are masked by shape.
// Usage: node contract/parity/ws.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { createHash, randomBytes } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- a minimal client
function frameOut(opcode, payload) {
  const data = Buffer.from(payload);
  const mask = randomBytes(4);
  let head;
  if (data.length < 126) head = Buffer.from([0x80 | opcode, 0x80 | data.length]);
  else if (data.length < 65536) { head = Buffer.alloc(4); head[0] = 0x80 | opcode; head[1] = 0x80 | 126; head.writeUInt16BE(data.length, 2); }
  else { head = Buffer.alloc(10); head[0] = 0x80 | opcode; head[1] = 0x80 | 127; head.writeBigUInt64BE(BigInt(data.length), 2); }
  const body = Buffer.alloc(data.length);
  for (let i = 0; i < data.length; i++) body[i] = data[i] ^ mask[i % 4];
  return Buffer.concat([head, mask, body]);
}

// One frame built by hand: FIN, the RSV bits (0x40, 0x20, 0x10), the opcode,
// the mask bit and the payload are the caller's.
function rawFrame({ fin = true, rsv = 0, op, masked = true, payload = "" }) {
  const data = Buffer.from(payload);
  const bit = masked ? 0x80 : 0;
  const head = [(fin ? 0x80 : 0) | rsv | op];
  if (data.length < 126) head.push(bit | data.length);
  else head.push(bit | 126, data.length >> 8, data.length & 0xff);
  if (!masked) return Buffer.concat([Buffer.from(head), data]);
  const mask = randomBytes(4);
  return Buffer.concat([Buffer.from(head), mask, Buffer.from(data.map((b, i) => b ^ mask[i % 4]))]);
}
const closePayload = (code, reason = "") => Buffer.concat([Buffer.from([code >> 8, code & 0xff]), Buffer.from(reason)]);

const pick = (hdrs) => ({ type: hdrs["content-type"] ?? null, version: hdrs["sec-websocket-version"] ?? null, upgrade: hdrs["upgrade"] ?? null, nosniff: hdrs["x-content-type-options"] ?? null });

function connect(path, headers = {}, method = "GET") {
  const base = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
  const all = { ...base, ...headers };
  for (const k of Object.keys(all)) if (all[k] === null) delete all[k];
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, path, method, headers: all, agent: false });
    req.on("error", reject);
    req.on("response", (res) => {
      let body = "";
      res.on("data", (d) => (body += d));
      res.on("end", () => resolve({ status: res.statusCode, ...pick(res.headers), body }));
    });
    req.on("upgrade", (res, socket, head) => {
      const c = { status: res.statusCode, accept: res.headers["sec-websocket-accept"] === createHash("sha1").update(all["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64"),
        extra: Object.keys(res.headers).filter((k) => !["upgrade", "connection", "sec-websocket-accept", "date"].includes(k)).sort(), frames: [], closed: null, closes: 0, socket };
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
          else if (op === 8) { c.closes++; c.closed = { code: p.length >= 2 ? p.readUInt16BE(0) : null, reason: p.subarray(2).toString() }; }
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("close", () => { c.ended = true; });
      socket.on("error", () => {});
      parse();
      c.send = (v) => socket.write(frameOut(1, typeof v === "string" ? v : JSON.stringify(v)));
      c.take = () => c.frames.splice(0);
      c.end = () => { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); };
      resolve(c);
    });
    req.end();
  });
}

// ---- masking
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,5}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const normFrame = (f) => {
  const g = structuredClone(f);
  if (typeof g.seq === "number") g.seq = "N";
  if (g.d?.online_user_ids) g.d.online_user_ids = g.d.online_user_ids.map(anon).sort();
  return mask(anon(JSON.stringify(g))).replace(/\b[0-9a-f]{16}\b/g, "HEX16");
};
const step = async (clients, wait = 800) => {
  await sleep(wait);
  const r = {};
  for (const [name, c] of Object.entries(clients)) r[name] = c.take().map(normFrame).sort();
  return r;
};

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave", "erin", "frank", "botty", "gina"]);
  const id = (u) => users[u].id;
  const ticket = async (u) => (await call("POST", "/api/auth/ws-ticket", "", as(u))).json?.data?.ticket;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, MANAGE = 1 << 4;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at) VALUES ('s1','Main <&>','${id("owner")}','/i.png',${T}), ('s2','Other','${id("owner")}',NULL,${T})`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["owner", "alice", "bob", "carol", "botty"].map((u) => `('s1','${id(u)}',1)`).join(",")}, ('s2','${id("owner")}',0)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mod','s1','Mod','#00FF00',5,${VIEW | READ | SEND | MANAGE},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','mod','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1'),('${id("botty")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s1','staff','text',1,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW}), ('t2','mod',${VIEW},0)`);
  q(`INSERT INTO server_mutes(user_id,server_id) VALUES ('${id("alice")}','s2')`);
  q(`INSERT INTO channel_mutes(user_id,channel_id,server_id) VALUES ('${id("alice")}','t2','s1')`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('dm1','${id("alice")}','${id("bob")}',${T})`);

  // ---- refusals, in Go's order
  const ref = {};
  ref.none = await connect("/ws");
  ref.badTicket = await connect("/ws?ticket=nope");
  ref.legacy = await connect(`/ws?token=${users.alice.token}`);
  ref.emptyTicketLegacy = await connect(`/ws?ticket=&token=x`);
  let t = await ticket("alice");
  ref.notUpgrade = await connect(`/ws?ticket=${t}`, { Connection: "keep-alive", Upgrade: null });
  ref.reused = await connect(`/ws?ticket=${t}`);
  ref.noUpgradeToken = await connect(`/ws?ticket=${await ticket("alice")}`, { Upgrade: "h2c" });
  ref.version = await connect(`/ws?ticket=${await ticket("alice")}`, { "Sec-WebSocket-Version": "12" });
  ref.origin = await connect(`/ws?ticket=${await ticket("alice")}`, { Origin: "https://evil.example" });
  ref.key = await connect(`/ws?ticket=${await ticket("alice")}`, { "Sec-WebSocket-Key": "c2hvcnQ=" });
  ref.head = await connect(`/ws?ticket=${await ticket("alice")}`, {}, "HEAD");
  ref.post = await connect(`/ws?ticket=${await ticket("alice")}`, {}, "POST");
  t = await ticket("dave");
  q(`UPDATE users SET token_version=token_version+1 WHERE id='${id("dave")}'`);
  ref.revoked = await connect(`/ws?ticket=${t}`);
  t = await ticket("erin");
  q(`UPDATE users SET is_platform_banned=1 WHERE id='${id("erin")}'`);
  ref.suspended = await connect(`/ws?ticket=${t}`);
  t = await ticket("frank");
  q(`DELETE FROM auth_sessions WHERE user_id='${id("frank")}'`);
  ref.sessionGone = await connect(`/ws?ticket=${t}`);
  out.refusals = Object.fromEntries(Object.entries(ref).map(([k, v]) => [k, v.socket ? { status: v.status } : v]));

  // An allowed foreign origin upgrades; gorilla's 101 has no other header.
  const capacitor = await connect(`/ws?ticket=${await ticket("owner")}`, { Origin: "capacitor://localhost" });
  const capFrames = await step({ capacitor });
  out.capacitor = { status: capacitor.status, accept: capacitor.accept, extra: capacitor.extra, frames: capFrames.capacitor };
  capacitor.end();
  // Let the debounced offline transition of that connection pass.
  await sleep(9500);
  // The client's Close frame is echoed (same code, no text) before the
  // server closes: a clean close for the client.
  out.capacitorClose = { closed: capacitor.closed, ended: !!capacitor.ended };
  out.ownerAfterGrace = q(`SELECT status, pref_status, last_seen_at IS NOT NULL FROM users WHERE id='${id("owner")}'`);

  // ---- ready
  const alice = await connect(`/ws?ticket=${await ticket("alice")}`);
  out.aliceReady = await step({ alice });
  const bob = await connect(`/ws?ticket=${await ticket("bob")}`);
  out.bobJoins = await step({ alice, bob });
  const owner = await connect(`/ws?ticket=${await ticket("owner")}`);
  out.ownerJoins = await step({ alice, bob, owner });
  const carol = await connect(`/ws?ticket=${await ticket("carol")}`);
  const all = { alice, bob, owner, carol };
  out.carolJoins = await step(all);
  out.statusRows = q(`SELECT username, status, pref_status FROM users ORDER BY username`);

  // ---- heartbeat, bad frames, unknown ops
  alice.send("{");
  alice.send({ op: "heartbeat", seq: "1" });
  alice.send({ op: 7 });
  alice.send({ op: "no_such_op", d: {} });
  alice.send({ OP: "heartbeat" });
  out.heartbeat = await step(all);

  // ---- typing
  alice.send({ op: "typing", d: { channel_id: "t1" } });
  out.typingT1 = await step(all);
  alice.send({ op: "typing", d: { channel_id: "t2" } });
  out.typingT2 = await step(all);
  carol.send({ op: "typing", d: { channel_id: "t2" } });
  bob.send({ op: "typing", d: { channel_id: "missing" } });
  bob.send({ op: "typing", d: { channel_id: 5 } });
  out.typingRefused = await step(all);
  alice.send({ op: "dm_typing_start", d: { dm_channel_id: "dm1" } });
  carol.send({ op: "dm_typing_start", d: { dm_channel_id: "dm1" } });
  out.dmTyping = await step(all);

  // ---- presence
  bob.send({ op: "presence_update", d: { status: "dnd" } });
  out.bobDnd = await step(all);
  bob.send({ op: "presence_update", d: { status: "idle", is_auto: true } });
  carol.send({ op: "presence_update", d: { status: "idle", is_auto: true } });
  carol.send({ op: "presence_update", d: { status: "away" } });
  out.autoIdle = await step(all);
  owner.send({ op: "presence_update", d: { status: "offline" } });
  out.ownerInvisible = await step(all);
  owner.send({ op: "presence_update", d: { status: "online" } });
  out.ownerVisible = await step(all);
  // A second tab of carol: the aggregate (online beats idle) is persisted.
  const carol2 = await connect(`/ws?ticket=${await ticket("carol")}`);
  all.carol2 = carol2;
  out.carolSecondTab = await step(all);
  out.presenceRows = q(`SELECT username, status, pref_status, last_seen_at IS NOT NULL FROM users ORDER BY username`);
  // Rate limit: three presence updates per burst, the rest dropped.
  for (let i = 0; i < 5; i++) bob.send({ op: "presence_update", d: { status: i % 2 ? "dnd" : "idle" } });
  out.presenceBurst = await step(all, 1500);

  // ---- outbox delivery
  const m1 = await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "hello <b>&" }), as("alice"));
  const m2 = await call("POST", "/api/servers/s1/channels/t2/messages", JSON.stringify({ content: "staff only" }), as("alice"));
  out.sends = [m1.status, m2.status];
  out.delivery = await step(all, 3000);

  // ---- channel events
  const up = await call("PATCH", "/api/servers/s1/channels/t2", JSON.stringify({ name: "staff2" }), as("owner"));
  const cr = await call("POST", "/api/servers/s1/channels", JSON.stringify({ name: "new", type: "text" }), as("owner"));
  out.channelCalls = [up.status, cr.status];
  out.channelEvents = await step(all, 1500);

  // ---- bot gateway
  const botToken = "hb_" + "a1".repeat(24);
  q(`UPDATE users SET is_bot=1 WHERE id='${id("botty")}'`);
  q(`INSERT INTO bot_tokens(id,bot_user_id,token_hash,name) VALUES ('bt1','${id("botty")}','${createHash("sha256").update(botToken).digest("hex")}','t')`);
  out.botRefusals = {
    none: await connect("/api/bot/gateway"),
    human: await connect("/api/bot/gateway", { Authorization: `Bearer ${users.alice.token}` }),
    wrong: await connect("/api/bot/gateway", { Authorization: "Bearer hb_wrong" }),
    noBearer: await connect("/api/bot/gateway", { Authorization: "hb_wrong" }),
  };
  const bot = await connect("/api/bot/gateway", { Authorization: `Bearer ${botToken}` });
  all.bot = bot;
  out.botUpgrade = { status: bot.status, extra: bot.extra };
  out.botJoins = await step(all);
  out.botLastUsed = q(`SELECT last_used_at IS NOT NULL FROM bot_tokens`);
  bot.send({ op: "typing", d: { channel_id: "t1" } });
  bot.send({ op: "heartbeat" });
  bob.send({ op: "typing", d: { channel_id: "t1" } });
  out.botInbound = await step(all);
  await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "for the bot" }), as("bob"));
  out.botDelivery = await step(all, 3000);

  // ---- read limit and the offline transition
  carol2.send("x".repeat(40000));
  await sleep(500);
  out.readLimit = { closed: carol2.closed, ended: !!carol2.ended };
  delete all.carol2;
  out.afterReadLimit = await step(all);
  carol.end();
  delete all.carol;
  out.carolLeaves = await step(all, 1000);
  out.carolClose = { closed: carol.closed, ended: !!carol.ended };
  out.carolBeforeGrace = q(`SELECT status FROM users WHERE id='${id("carol")}'`);
  out.carolOffline = await step(all, 9000);
  out.carolAfterGrace = q(`SELECT status, last_seen_at IS NOT NULL FROM users WHERE id='${id("carol")}'`);
  out.tables = h.tables();

  // ---- the queue waker: one LISTEN connection, and a row written outside
  // the server reaches the readers through NOTIFY well before the idle poll.
  out.listening = q(`SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND query ILIKE 'listen%'`);
  // A message written by hand waits unready for the 10 s preparation sweep;
  // marking it ready fires the wake trigger.
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('ext1','t1','${id("owner")}','from psql',${T}); UPDATE channel_delivery_outbox SET ready=TRUE WHERE message_id='ext1'`);
  out.notifyDelivery = await step(all, 300);
  out.notifyDeliveryLate = await step(all, 2500);
  out.wakerErrors = h.log().split("\n").filter((l) => /listen|queue.?wake/i.test(l) && /error|fail/i.test(l)).length;

  // ---- the close handshake and malformed frames. Each case is its own
  // connection of a user nobody shares a server with; the tickets come from
  // another address so they do not use up the ws-ticket limit.
  const probe = async (send, settle = 1500) => {
    const tk = (await call("POST", "/api/auth/ws-ticket", "", { ...as("gina"), "X-Forwarded-For": "203.0.113.200" })).json?.data?.ticket;
    const c = await connect(`/ws?ticket=${tk}`);
    for (let i = 0; i < 40 && !c.frames.some((f) => f.op === "voice_states_sync"); i++) await sleep(50);
    c.take();
    for (const bytes of [send].flat()) c.socket.write(bytes);
    // Until the server closes, or `settle` ms for a frame it accepts.
    for (let i = 0; i < settle / 50 && !c.ended; i++) await sleep(50);
    // The connection's own presence broadcast arrives when it arrives.
    const r = { closed: c.closed, closeFrames: c.closes, ended: !!c.ended, frames: c.take().filter((f) => f.op !== "presence_update").map(normFrame) };
    c.socket.destroy();
    return r;
  };
  const text = (v, o = {}) => rawFrame({ op: 1, payload: typeof v === "string" ? v : JSON.stringify(v), ...o });
  const hb = JSON.stringify({ op: "heartbeat" });
  // `{"op":"heartbeat","x":"<0xFF>"}`: not UTF-8.
  const notUtf8 = Buffer.concat([Buffer.from('{"op":"heartbeat","x":"'), Buffer.from([0xff]), Buffer.from('"}')]);
  out.closeHandshake = {
    // The client waits for the echo, as a browser does.
    noStatus: await probe(rawFrame({ op: 8 })),
    normal: await probe(rawFrame({ op: 8, payload: closePayload(1000) })),
    goingAway: await probe(rawFrame({ op: 8, payload: closePayload(1001) })),
    application: await probe(rawFrame({ op: 8, payload: closePayload(4000) })),
    // A one-byte payload has no status: the echo is empty.
    oneByte: await probe(rawFrame({ op: 8, payload: Buffer.from([0x03]) })),
  };
  out.frames = {
    // Accepted: a fragmented message, a ping between its fragments, a
    // binary message.
    fragmented: await probe([text(hb.slice(0, 5), { fin: false }), rawFrame({ op: 9, payload: "p" }), rawFrame({ op: 0, payload: hb.slice(5) })], 600),
    binary: await probe(rawFrame({ op: 2, payload: hb }), 600),
    binaryNotUtf8: await probe(rawFrame({ op: 2, payload: notUtf8 }), 600),
    // Refused with Close 1002 and gorilla's text.
    unmasked: await probe(text(hb, { masked: false })),
    rsv1: await probe(text(hb, { rsv: 0x40 })),
    reservedData: await probe(rawFrame({ op: 3, payload: "x" })),
    reservedControl: await probe(rawFrame({ op: 11, payload: "x" })),
    reservedControlNoFin: await probe(rawFrame({ op: 11, fin: false, payload: "x" })),
    bigControl: await probe(rawFrame({ op: 9, payload: "p".repeat(126) })),
    fragmentedControl: await probe(rawFrame({ op: 9, fin: false, payload: "p" })),
    strayContinuation: await probe(rawFrame({ op: 0, payload: "x" })),
    dataBeforeFin: await probe([text("{", { fin: false }), text(hb)]),
    reservedInsideFragments: await probe([text("{", { fin: false }), rawFrame({ op: 5, payload: "x" })]),
    // The read limit counts the fragments of one message together.
    bigFragments: await probe([text("x".repeat(20000), { fin: false }), rawFrame({ op: 0, payload: "x".repeat(20000) })]),
  };
  if (process.env.HICHAT_WS_KNOWN_DIFFERENCES === "1") {
    out.knownDifferences = {
      closeReason: await probe(rawFrame({ op: 8, payload: closePayload(1000, "bye") })),
      closeBadCode: await probe(rawFrame({ op: 8, payload: closePayload(1005) })),
      closeNotUtf8: await probe(rawFrame({ op: 8, payload: Buffer.concat([closePayload(1000), Buffer.from([0xff])]) })),
      rsv2: await probe(text(hb, { rsv: 0x20 })),
      rsv3: await probe(text(hb, { rsv: 0x10 })),
      twoViolations: await probe(text(hb, { rsv: 0x40, masked: false })),
      bigControlNoFin: await probe(rawFrame({ op: 9, fin: false, payload: "p".repeat(126) })),
      // The same bytes as `binaryNotUtf8`, as a text message.
      textNotUtf8: await probe(rawFrame({ op: 1, payload: notUtf8 }), 600),
      // gorilla answers on the two header bytes; the payload never comes.
      headerOnly: await probe(Buffer.from([0x81, 0x05])),
    };
  }

  // ---- the legacy token path, enabled
  for (const c of Object.values(all)) c.socket.destroy();
  await h.restart({ HICHAT_ALLOW_LEGACY_WS_TOKEN: "1" });
  const legacy = {};
  const lg = await connect(`/ws?token=${users.alice.token}`);
  legacy.valid = { status: lg.status, frames: (await step({ lg })).lg.map((f) => f.replace(/"online_user_ids":\[[^\]]*\]/, "\"online_user_ids\":\"masked\"")) };
  lg.socket.destroy();
  legacy.garbage = await connect("/ws?token=garbage");
  legacy.badTicketWins = await connect(`/ws?ticket=nope&token=${users.alice.token}`);
  legacy.bot = await connect(`/ws?token=${users.botty.token}`);
  legacy.suspended = await connect(`/ws?token=${users.erin.token}`);
  out.legacy = Object.fromEntries(Object.entries(legacy).map(([k, v]) => [k, v.socket ? { status: v.status } : v]));
} catch (e) {
  out.error = String(e?.stack ?? e);
}
h.done(out);
