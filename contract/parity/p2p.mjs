// P2P calls over the WebSocket (p2p_call_initiate / accept / decline / end,
// p2p_signal, p2p_call_busy) on a fresh database, with twelve users, two
// devices for alice and for bob, one user who connects late, one who never
// connects and two whose rows are deleted under a live call attempt.
//
// Every step lists the frames it produced in the hub's seq order, each with
// the set of connections that received it, so the audience (all devices of
// a user, never the acting device's siblings where Go sends to "the other
// user" only) and the order between the two parties are both compared. The
// frames are compared as the bytes the server sent (key order, escaping,
// number forms), with seq, ids and times masked by shape.
//
// Covered: every refusal of initiate (missing fields, self, no friendship,
// pending, blocked in either direction, a block beside an accepted row, an
// unknown user, both busy cases), ring / accept / decline / cancel / end in
// each state and by each role, the payload forms of p2p_call_end, signal
// relay (legacy and v1 revisions, answer relations, glare, ICE shapes,
// every Validate refusal, decode failures that are dropped without a
// record, a number no float64 holds), a partial and a full disconnect while
// ringing and while active by either party (the caller's last device too,
// with the receiver connected), a receiver who connects while being rung,
// the 30 s ring timeout for an online and three offline receivers with the
// missed-call e-mail job (written only for a verified address that keeps
// communication e-mail on; one write is refused by a trigger, for the
// error record), when the no-answer frame arrives counted from the ring
// (29.5 s to 31.5 s), an accepted call outliving the ring deadline, frames
// nested as deep as encoding/json reads and one level deeper (through an
// active call: a signal, a hang-up, a number out of range at the bottom),
// a caller and a receiver whose user row is gone when the call is set up,
// and the per-connection rate limit. At the end: the app_logs rows written
// since the start, the e-mail jobs and every table's row count.
// Usage: node contract/parity/p2p.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { randomBytes } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------------------------------------------------------------- client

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

// A connection that keeps every text frame as the server wrote it.
function connect(path) {
  const headers = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, path, method: "GET", headers, agent: false });
    req.on("error", reject);
    req.on("response", (res) => reject(new Error(`ws refused: ${res.statusCode}`)));
    req.on("upgrade", (res, socket, head) => {
      const c = { frames: [], closed: null };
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
          if (op === 1) { const raw = p.toString("utf8"); c.frames.push({ raw, json: JSON.parse(raw), at: Date.now() }); }
          else if (op === 8) c.closed = { code: p.length >= 2 ? p.readUInt16BE(0) : null };
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("error", () => {});
      parse();
      c.take = () => c.frames.splice(0);
      // A string is sent as written (duplicate keys, number forms).
      c.send = (v) => socket.write(frameOut(1, typeof v === "string" ? v : JSON.stringify(v)));
      c.sendMany = (list) => socket.write(Buffer.concat(list.map((v) => frameOut(1, JSON.stringify(v)))));
      c.end = () => { try { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); } catch {} };
      resolve(c);
    });
    req.end();
  });
}

const maskTimes = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`);
const norm = (raw) => maskTimes(anon(raw)).replace(/"seq":\d+/, '"seq":N');

// Presence of the test users coming and going, and what every connection
// gets when it opens.
const noise = new Set(["presence_update", "ready", "voice_states_sync"]);
const clients = {};
const openAs = async (name, user) => {
  const t = (await call("POST", "/api/auth/ws-ticket", "", as(user))).json?.data?.ticket;
  const c = await connect(`/ws?ticket=${t}`);
  for (let i = 0; i < 60 && !c.frames.some((f) => f.json.op === "voice_states_sync"); i++) await sleep(50);
  clients[name] = c;
  return c;
};
const close = async (name) => { clients[name].end(); delete clients[name]; await sleep(700); };
// One frame from one connection, then a pause so the next action of another
// user is handled after it.
const act = async (name, frame) => { clients[name].send(frame); await sleep(120); };
const ev = (op, d) => (d === undefined ? { op } : { op, d });

// Waits until the frames stop arriving, then lists them in seq order with
// their audiences. Frames without a seq (sent to one connection) follow.
const raws = [];
async function step(wait = 500) {
  await sleep(wait);
  let total = -1;
  for (let i = 0; i < 20; i++) {
    const n = Object.values(clients).reduce((a, c) => a + c.frames.length, 0);
    if (n === total) break;
    total = n;
    await sleep(200);
  }
  const bySeq = new Map();
  const direct = [];
  for (const [name, c] of Object.entries(clients)) {
    for (const f of c.take()) {
      if (noise.has(f.json.op)) continue;
      raws.push(f);
      if (typeof f.json.seq !== "number") { direct.push({ name, raw: f.raw }); continue; }
      const e = bySeq.get(f.json.seq) ?? { seq: f.json.seq, raw: f.raw, to: [] };
      if (e.raw !== f.raw) e.to.push(`${name}(DIFFERENT BYTES)`); else e.to.push(name);
      bySeq.set(f.json.seq, e);
    }
  }
  const lines = [...bySeq.values()].sort((a, b) => a.seq - b.seq).map((e) => `${e.to.sort().join(",")} <- ${norm(e.raw)}`);
  for (const d of direct.sort((a, b) => (a.name + a.raw < b.name + b.raw ? -1 : 1))) lines.push(`${d.name} <= ${norm(d.raw)}`);
  return lines;
}
// The id of the last call announced.
const lastCall = () => {
  for (let i = raws.length - 1; i >= 0; i--) if (raws[i].json.op === "p2p_call_initiate") return raws[i].json.d.id;
  throw new Error("no call was announced");
};

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "erin", "frank", "gina", "hank", "ivy", "jack", "kim", "lena"]);
  const id = (u) => users[u].id;
  const fr = (n, a, b, status) => `('pf${n}','${id(a)}','${id(b)}','${status}')`;
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${[fr(1, "alice", "bob", "accepted"), fr(2, "carol", "alice", "accepted"),
    fr(3, "bob", "carol", "accepted"), fr(4, "alice", "dave", "pending"), fr(5, "erin", "alice", "blocked"), fr(6, "alice", "frank", "accepted"),
    fr(7, "frank", "alice", "blocked"), fr(8, "dave", "carol", "accepted"), fr(9, "erin", "frank", "accepted"), fr(10, "gina", "alice", "accepted"),
    fr(11, "hank", "ivy", "accepted"), fr(12, "jack", "kim", "accepted"), fr(13, "lena", "jack", "accepted")].join(",")}`);
  // bob can be mailed; ivy turned communication e-mail off; lena can be
  // mailed but her job cannot be written; the others have no verified
  // address.
  q(`UPDATE users SET email_verified_at=1 WHERE id IN ('${id("bob")}','${id("ivy")}','${id("lena")}')`);
  q(`CREATE FUNCTION p2p_parity_refuse_job() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'p2p parity: job refused'; END $$;
     CREATE TRIGGER p2p_parity_refuse_job BEFORE INSERT ON email_delivery_jobs FOR EACH ROW WHEN (NEW.user_id = '${id("lena")}') EXECUTE FUNCTION p2p_parity_refuse_job()`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("ivy")}','{"email_preferences":{"communication":false}}')`);
  q(`UPDATE users SET display_name='Bob <B> & "Co"', avatar_url='/api/uploads/avatars/bob.png' WHERE id='${id("bob")}'`);
  q(`UPDATE users SET display_name='' WHERE id='${id("carol")}'`);
  await sleep(1200);
  const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);

  await openAs("a1", "alice"); await openAs("a2", "alice");
  await openAs("b1", "bob"); await openAs("b2", "bob");
  await openAs("c1", "carol"); await openAs("e1", "erin"); await openAs("f1", "frank"); await openAs("g1", "gina");
  await openAs("h1", "hank"); await openAs("j1", "jack");
  await step(800);

  const init = (to, type = "voice") => ev("p2p_call_initiate", { receiver_id: to, call_type: type });
  const withId = (op, callId) => ev(op, { call_id: callId });

  // ---- initiate: payloads that are refused or dropped
  for (const d of [{}, { receiver_id: id("bob") }, { call_type: "voice" }, null, "text", [1], { receiver_id: 5, call_type: "voice" },
    { receiver_id: id("bob"), call_type: 7 }]) await act("a1", ev("p2p_call_initiate", d));
  await act("a1", { op: "p2p_call_initiate" });
  out.initiateMalformed = await step();
  // ---- initiate: who may call whom
  await act("a1", init(id("alice")));
  await act("a1", init(id("dave")));          // pending request
  await act("a1", init(id("erin")));          // erin blocked alice
  await act("e1", init(id("alice")));         // the blocker calls
  await act("a1", init(id("frank")));         // accepted row beside a block
  await act("f1", init(id("alice")));
  await act("a1", init("no-such-user"));
  await act("e1", init(id("bob")));           // strangers
  out.initiateRefused = await step();

  // ---- ringing: alice (two devices) calls bob (two devices)
  await act("a1", init(id("bob")));
  out.ring = await step();
  let CALL = lastCall();
  await act("a1", withId("p2p_call_accept", CALL));            // the caller cannot accept
  await act("c1", withId("p2p_call_accept", CALL));            // nor a third user
  await act("c1", withId("p2p_call_decline", CALL));
  await act("b1", withId("p2p_call_accept", "no-such-call"));
  await act("b1", ev("p2p_call_accept", {}));
  await act("b1", ev("p2p_call_accept", null));
  await act("b1", ev("p2p_call_accept", { call_id: 5 }));
  await act("b1", ev("p2p_call_decline", {}));
  await act("b1", withId("p2p_call_decline", "no-such-call"));
  await act("a1", ev("p2p_signal", { call_id: CALL, type: "offer", sdp: "v=0" })); // not active yet
  await act("a1", withId("p2p_call_end", "another-call"));
  await act("c1", withId("p2p_call_end", CALL));               // carol is in no call
  out.ringRefusals = await step();
  await act("c1", init(id("alice")));                          // busy: the callee is the caller of a ringing call
  out.busyCaller = await step();
  await act("c1", init(id("bob")));                            // busy: the callee is being rung
  out.busyReceiver = await step();
  await act("a2", init(id("carol")));                          // the caller's other device
  await act("b2", init(id("carol")));                          // the receiver, while being rung
  await act("a1", init(id("bob")));
  out.alreadyInCall = await step();

  // ---- accept on bob's second device
  await act("b2", withId("p2p_call_accept", CALL));
  out.accept = await step();
  await act("b1", withId("p2p_call_accept", CALL));
  await act("b1", withId("p2p_call_decline", CALL));
  await act("a1", withId("p2p_call_decline", CALL));
  await act("c1", withId("p2p_call_decline", CALL));
  out.activeRefusals = await step();
  await act("c1", init(id("bob")));
  out.busyActive = await step();

  // ---- signalling on the active call
  const sig = (callId, type, rest = {}) => ev("p2p_signal", { call_id: callId, type, ...rest });
  const U = (n) => `aaaaaaaa-0000-4000-8000-${String(n).padStart(12, "0")}`;
  await act("a1", sig(CALL, "offer", { sdp: "v=0\r\no=- <1> & \u2028 \"q\"\r\n" }));
  out.legacyOffer = await step();
  await act("b1", sig(CALL, "answer", { sdp: "v=0" }));
  out.legacyAnswer = await step();
  await act("a2", sig(CALL, "ice-candidate", { candidate: { candidate: "candidate:1 1 UDP 2122 192.0.2.1 5000 typ host", sdpMid: "0", sdpMLineIndex: 0, usernameFragment: "abc" } }));
  await act("b2", `{"op":"p2p_signal","d":{"type":"ice-candidate","call_id":"${CALL}","candidate":{"sdpMLineIndex":1.0,"candidate":"","sdpMid":null},"extra":true,"sdp":""}}`);
  await act("a1", sig(CALL, "ice-candidate", { candidate: { candidate: null, sdpMLineIndex: 65535, usernameFragment: null } }));
  await act("a1", `{"op":"p2p_signal","d":{"candidate":{"candidate":"x","sdpMLineIndex":6.5535e4,"candidate":"last <wins>"},"type":"ice-candidate","call_id":"${CALL}"}}`);
  // Keys that differ only in case: the struct field takes the last one in
  // sorted order, and a null leaves what an earlier key stored.
  await act("a1", `{"op":"p2p_signal","d":{"call_id":"${CALL}","CALL_ID":"zzz","Type":"offer","sdp":null,"SDP":"upper","Candidate":null}}`);
  out.iceAndForms = await step();
  const invalid = [
    sig(CALL, "source-map", { sdp: "v=0" }), sig("", "offer", { sdp: "v=0" }), sig("x".repeat(129), "offer", { sdp: "v=0" }),
    sig(CALL, "offer"), sig(CALL, "offer", { sdp: "v=0", candidate: { candidate: "" } }), sig(CALL, "answer", { sdp: "x".repeat(30001) }),
    sig(CALL, "offer", { sdp: "v=0", description_id: U(1) }), sig(CALL, "offer", { sdp: "v=0", description_revision: 1 }),
    sig(CALL, "offer", { sdp: "v=0", reply_to_description_id: U(1) }), sig(CALL, "offer", { sdp: "v=0", capabilities: ["screen-audio-v1"] }),
    sig(CALL, "offer", { sdp: "v=0", sources: [null] }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "" }, sdp: "v=0" }), sig(CALL, "ice-candidate", { candidate: null }), sig(CALL, "ice-candidate"),
    sig(CALL, "ice-candidate", { candidate: ["candidate"] }), sig(CALL, "ice-candidate", { candidate: "candidate" }), sig(CALL, "ice-candidate", { candidate: 5 }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "", actor: "other" } }), sig(CALL, "ice-candidate", { candidate: { sdpMid: "0" } }),
    sig(CALL, "ice-candidate", { candidate: { Candidate: "" } }), sig(CALL, "ice-candidate", { candidate: {} }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "x".repeat(4097) } }), sig(CALL, "ice-candidate", { candidate: { candidate: 5 } }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMLineIndex: -1 } }), sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMLineIndex: 0.5 } }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMLineIndex: 65536 } }), sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMLineIndex: "1" } }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMid: 1 } }), sig(CALL, "ice-candidate", { candidate: { candidate: "", sdpMid: "m".repeat(257) } }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "", usernameFragment: false } }),
    sig(CALL, "ice-candidate", { candidate: { candidate: "" }, media_protocol: 1 }), sig(CALL, "ice-candidate", { candidate: { candidate: "" }, capabilities: ["x"] }),
    // A candidate whose JSON is over 8192 bytes while each member is in bounds.
    sig(CALL, "ice-candidate", { candidate: { candidate: "<".repeat(1400) } }),
  ];
  const v1 = (type, rev, did, rest = {}) => sig(CALL, type, { sdp: "v=0", media_protocol: 1, description_id: did, description_revision: rev, ...rest });
  invalid.push(sig(CALL, "offer", { sdp: "v=0", media_protocol: 2, description_id: U(1), description_revision: 1 }), sig(CALL, "offer", { sdp: "v=0", media_protocol: -1 }),
    v1("offer", 0, U(1)), v1("offer", 9007199254740992, U(1)), v1("offer", 1, "invalid"), v1("offer", 1, "00000000-0000-0000-0000-000000000000"),
    v1("offer", 1, U(1).replaceAll("-", "")), v1("offer", 1, `{${U(1)}}`), v1("offer", 1, `urn:uuid:${U(1)}`),
    v1("offer", 1, U(1), { reply_to_description_id: U(2) }), v1("answer", 1, U(1)), v1("answer", 1, U(1), { reply_to_description_id: "nope" }),
    v1("offer", 1, U(1), { capabilities: ["unknown"] }), v1("offer", 1, U(1), { capabilities: ["screen-audio-v1", "screen-audio-v1"] }),
    v1("offer", 1, U(1), { sources: [{ mid: "0", source: "microphone" }, { mid: "0", source: "camera" }] }),
    v1("offer", 1, U(1), { sources: [{ mid: "0", source: "microphone" }, { mid: "1", source: "microphone" }] }),
    v1("offer", 1, U(1), { sources: [{ mid: "bad mid", source: "microphone" }] }), v1("offer", 1, U(1), { sources: [{ mid: "m".repeat(33), source: "camera" }] }),
    v1("offer", 1, U(1), { sources: [{ mid: "", source: "camera" }] }), v1("offer", 1, U(1), { sources: [{ mid: "0\n", source: "camera" }] }),
    v1("offer", 1, U(1), { sources: [{ mid: "0", source: "unknown" }] }), v1("offer", 1, U(1), { sources: [{ mid: "0", source: "screen-audio" }] }),
    v1("offer", 1, U(1), { sources: [null] }),
    v1("offer", 1, U(1), { sources: ["a", "b", "c", "d", "e"].map((m) => ({ mid: m, source: "camera" })) }),
    ev("p2p_signal", null), { op: "p2p_signal" }, ev("p2p_signal", {}));
  out.invalidSignals = invalid.length;
  for (const f of invalid) await act("a1", f);
  // Decode failures: dropped without a record.
  for (const d of ["text", [1], 5, true, { call_id: CALL, type: "offer", sdp: 5 }, { call_id: CALL, type: "offer", sdp: "v=0", media_protocol: 1.5 },
    { call_id: CALL, type: "offer", sdp: "v=0", media_protocol: "1" }, { call_id: CALL, type: "offer", sdp: "v=0", media_protocol: 1e20 },
    { call_id: CALL, type: "offer", sdp: "v=0", description_revision: -1 }, { call_id: CALL, type: "offer", sdp: "v=0", description_revision: 1e21 },
    { call_id: CALL, type: "offer", sdp: "v=0", capabilities: "x" }, { call_id: CALL, type: "offer", sdp: "v=0", capabilities: [1] },
    { call_id: CALL, type: "offer", sdp: "v=0", sources: [1] }, { call_id: CALL, type: "offer", sdp: "v=0", sources: { mid: "0" } },
    { call_id: CALL, type: "offer", sdp: "v=0", sources: [{ mid: 1 }] }, { call_id: [CALL], type: "offer", sdp: "v=0" }]) await act("a1", ev("p2p_signal", d));
  out.invalidAndDropped = await step();

  // v1 descriptions: revisions, answer relations, glare, legacy takeover.
  const full = { capabilities: ["screen-audio-v1"], sources: [{ mid: "0", source: "microphone" }, { mid: "a_B-1", source: "screen-audio" }, { mid: "2", source: "camera" }, { mid: "3", source: "screen-video" }] };
  await act("a1", v1("offer", 1, U(1), full));
  await act("a1", v1("offer", 1, U(1), full));                                   // the same description again
  await act("a1", v1("offer", 1, U(20)));                                        // revision not above the last
  await act("b1", v1("answer", 1, U(2), { reply_to_description_id: U(99) }));    // answers nothing
  await act("b1", v1("answer", 1, U(2).toUpperCase(), { reply_to_description_id: U(1), capabilities: [], sources: [] }));
  await act("b1", v1("answer", 2, U(3), { reply_to_description_id: U(1) }));     // the offer was consumed
  await act("a1", v1("offer", 2, U(4)));
  await act("b1", v1("answer", 3, U(5), { reply_to_description_id: U(1) }));     // superseded offer
  await act("b1", v1("answer", 3, U(5), { reply_to_description_id: U(4) }));
  await act("b1", v1("offer", 4, U(4)));                                         // the peer's description id
  await act("a1", v1("offer", 9007199254740991, U(6)));
  await act("a1", sig(CALL, "offer", { sdp: "legacy" }));                        // a legacy offer drops the pending v1 offer
  await act("b1", v1("answer", 4, U(7), { reply_to_description_id: U(6) }));
  out.v1 = await step();
  await act("b1", v1("offer", 5, U(8)));
  await act("b2", sig(CALL, "ice-candidate", { candidate: { candidate: "keeps the relation" } }));
  await act("a1", sig(CALL, "answer", { sdp: "legacy answer" }));                // a legacy answer consumes the peer's offer
  await act("a1", `{"op":"p2p_signal","d":{"call_id":"${CALL}","type":"answer","sdp":"v=0","media_protocol":1,"description_id":"${U(9)}","description_revision":9007199254740991.0,"reply_to_description_id":"${U(8)}"}}`);
  await act("c1", v1("offer", 1, U(30)));                                        // an outsider
  await act("a1", sig("no-such-call", "offer", { sdp: "v=0" }));
  out.v1Legacy = await step();

  // ---- end: payload forms, then the hang-up
  for (const d of ["text", [1], 5, { call_id: 5 }, { call_id: "" }, { other: 1 }, { CALL_ID: CALL }, { call_id: null }]) await act("b1", ev("p2p_call_end", d));
  await act("b1", withId("p2p_call_end", "another-call"));
  // A number no float64 holds fails the whole message, whatever else it says.
  await act("b1", `{"op":"p2p_call_end","d":{"call_id":"${CALL}","n":1e999}}`);
  await act("b1", `{"op":"p2p_call_end","d":{"n":[{"m":[0,-1e400]}]}}`);
  await act("b1", `{"op":"p2p_call_end","d":1e999}`);
  out.endDropped = await step();
  await act("b1", `{"op":"p2p_call_end","d":{"call_id":"another-call","user_id":"spoofed","call_id":"${CALL}"}}`);
  out.end = await step();
  await act("a1", { op: "p2p_call_end" });
  await act("a1", sig(CALL, "offer", { sdp: "v=0" }));
  await act("b1", withId("p2p_call_accept", CALL));
  await act("b1", withId("p2p_call_decline", CALL));
  out.afterEnd = await step();

  // ---- decline by the receiver, cancel by the caller
  await act("b1", init(id("alice"), "video"));
  out.ringVideo = await step();
  CALL = lastCall();
  await act("a2", withId("p2p_call_decline", CALL));
  out.decline = await step();
  await act("a2", init(id("carol"), "hologram"));      // the call type is not checked
  out.ringAnyType = await step();
  CALL = lastCall();
  await act("a1", withId("p2p_call_decline", CALL));  // the caller's other device cancels
  out.cancel = await step();

  // ---- end while ringing: by the caller without a payload, by the receiver with {} and with null
  await act("c1", init(id("bob")));
  out.ring3 = await step();
  await act("c1", { op: "p2p_call_end" });
  out.endRingingByCaller = await step();
  await act("c1", init(id("bob")));
  await step();
  await act("b2", ev("p2p_call_end", {}));
  out.endRingingByReceiver = await step();
  await act("g1", init(id("alice")));
  await step();
  CALL = lastCall();
  await act("a1", withId("p2p_call_accept", CALL));
  await step();
  await act("g1", v1("offer", 1, U(1)));              // a new call starts with no revisions
  // Arrays under keys that differ only in case decode into one slice.
  await act("g1", `{"op":"p2p_signal","d":{"call_id":"${CALL}","type":"offer","sdp":"v=0","media_protocol":1,"description_id":"${U(40)}","description_revision":2,` +
    `"SOURCES":[{"mid":"0","source":"microphone"},{"mid":"9","source":"camera"}],"Sources":[{"mid":"1"}],"sources":[{},{}],"CAPABILITIES":["screen-audio-v1","b"],"capabilities":[null]}}`);
  await act("a2", ev("p2p_call_end", null));
  out.freshCallThenEndNull = await step();

  // ---- disconnects
  await act("a1", init(id("bob")));
  out.ring4 = await step();
  await close("b2");                                   // one of two devices: the call keeps ringing
  out.partialDisconnect = await step();
  await close("b1");                                   // the last device
  out.fullDisconnectRinging = await step();
  await close("e1");                                   // a user in no call
  await openAs("b1", "bob"); await openAs("b2", "bob");
  await step(800);
  await act("b1", init(id("alice")));
  await step();
  CALL = lastCall();
  await act("a1", withId("p2p_call_accept", CALL));
  out.acceptBeforeDisconnect = await step();
  await close("a1");
  out.partialDisconnectActive = await step();
  await close("a2");                                   // the acceptor's last device
  out.fullDisconnectActive = await step();
  await act("b1", { op: "p2p_call_end" });             // nothing left to end
  await openAs("a1", "alice"); await openAs("a2", "alice"); await openAs("e1", "erin");
  await step(800);
  // A receiver who is offline is rung all the same; the caller leaves.
  await act("c1", init(id("dave")));
  out.ringOffline = await step();
  CALL = lastCall();
  await openAs("d1", "dave");                          // connects while being rung: nothing is replayed
  out.receiverConnectsLate = await step(800);
  await act("d1", withId("p2p_call_accept", CALL));    // the call is his all the same
  out.lateAccept = await step();
  await close("d1");
  out.lateReceiverLeaves = await step();
  await act("c1", init(id("dave")));
  await step();
  await close("c1");
  out.callerLeavesOfflineReceiver = await step();
  await openAs("c1", "carol");
  await step(800);
  // The caller's last device closes while a connected receiver is being
  // rung, then while the call is active: the receiver's devices hear it.
  await act("c1", init(id("bob")));
  out.ring5 = await step();
  await close("c1");
  out.callerLeavesRinging = await step();
  await act("b1", { op: "p2p_call_end" });             // nothing left to end
  await openAs("c1", "carol");
  await step(800);
  await act("c1", init(id("bob")));
  await step();
  CALL = lastCall();
  await act("b2", withId("p2p_call_accept", CALL));
  out.acceptBeforeCallerLeaves = await step();
  await close("c1");
  out.callerLeavesActive = await step();
  await act("b2", { op: "p2p_call_end" });
  out.afterCallerLeft = await step();
  await openAs("c1", "carol");
  await step(800);

  // ---- the 30 s ring deadline
  const t0 = Date.now();
  await act("a1", init(id("bob")));                    // online, mailable receiver
  const ringTimeout = await step();
  const TIMED = lastCall();
  const timed = [TIMED];
  await act("c1", init(id("dave")));                   // offline receiver without a verified address
  const ringTimeout2 = await step();
  timed.push(lastCall());
  await act("h1", init(id("ivy")));                    // offline receiver who turned the e-mail off
  const ringTimeout3 = await step();
  timed.push(lastCall());
  await act("j1", init(id("lena")));                   // offline receiver whose e-mail job cannot be written
  const ringTimeout4 = await step();
  timed.push(lastCall());
  await act("e1", init(id("frank")));                  // accepted in time: outlives the deadline
  await step();
  const KEPT = lastCall();
  await act("f1", withId("p2p_call_accept", KEPT));
  out.ringTimeout = [ringTimeout, ringTimeout2, ringTimeout3, ringTimeout4, await step()];
  await act("g1", init(id("alice")));                  // busy while the timed call rings
  out.busyDuringRing = await step();
  out.beforeDeadline = { elapsedUnder25s: Date.now() - t0 < 25000, frames: await step(200) };
  await sleep(Math.max(0, 35500 - (Date.now() - t0)));
  out.timeout = await step();
  // The deadline is the server's: each no_answer frame came 30 s after the
  // ring's own frame (the first arrival of each, on any socket).
  const arrival = (match) => Math.min(...raws.filter(match).map((f) => f.at));
  out.ringDeadline = timed.map((callId) => {
    const waited = arrival((f) => f.json.op === "p2p_call_end" && f.json.d.call_id === callId && f.json.d.reason === "no_answer")
      - arrival((f) => f.json.op === "p2p_call_initiate" && f.json.d.id === callId);
    console.error(`ring deadline: no_answer after ${waited} ms`);
    return waited >= 29500 && waited <= 31500 ? "30 s after the ring" : `after ${waited} ms`;
  });
  await act("e1", sig(KEPT, "offer", { sdp: "still active" }));
  out.acceptedOutlivesDeadline = await step();
  await act("f1", withId("p2p_call_end", KEPT));
  await act("b1", withId("p2p_call_decline", TIMED));  // nothing rings any more
  await act("b1", withId("p2p_call_accept", TIMED));
  out.afterTimeout = await step();
  await act("g1", init(id("alice")));                  // both parties are free again
  await step();
  await act("g1", { op: "p2p_call_end" });
  out.freeAgain = await step();

  // ---- frames nested as deep as encoding/json reads (10,000 containers,
  // the frame's own object and d's among them), and deeper
  const nest = (n, inner = "") => "[".repeat(n) + inner + "]".repeat(n);
  await act("g1", init(id("alice")));
  await step();
  CALL = lastCall();
  await act("a1", withId("p2p_call_accept", CALL));
  await step();
  await act("g1", `{"op":"p2p_signal","d":{"call_id":"${CALL}","type":"offer","sdp":"deep","junk":${nest(9998, "0")}}}`);
  out.deepSignal = await step();
  await act("a1", `{"op":"heartbeat","d":${nest(9999)}}`);
  await act("a1", `{"op":"heartbeat","d":${nest(9999, "1e308")}}`);
  await act("a1", `{"op":"heartbeat","d":${nest(10000)}}`);         // one container too many
  await act("a1", `{"op":"heartbeat","d":${nest(10000, "0")}}`);
  await act("a1", `{"op":"heartbeat","d":${nest(16000)}}`);
  out.deepHeartbeat = await step();
  // A number no float64 holds at the bottom: refused with its whole path.
  await act("a2", `{"op":"p2p_call_end","d":{"call_id":"${CALL}","n":${nest(9998, "1e999")}}}`);
  await act("a2", `{"op":"p2p_call_end","d":{"n":{"m":${nest(300, "0,-1e999")}},"call_id":"${CALL}"}}`);
  out.deepRefused = await step();
  await act("a2", `{"op":"p2p_call_end","d":{"junk":${nest(9998, "1e308")},"call_id":"${CALL}"}}`);
  out.deepEnd = await step();
  await act("a1", { op: "heartbeat" });
  await act("g1", { op: "p2p_call_end" });             // the deep frame ended the call
  out.afterDeep = await step();

  // ---- a user row that is gone when InitiateCall reads it, under a
  // friendship that is still there (the row alone is deleted, on a session
  // that skips the foreign keys)
  await close("j1");
  await openAs("j1", "jack"); await openAs("l1", "lena");
  await step(800);
  const gone = (u) => q(`SET session_replication_role = replica; DELETE FROM users WHERE id='${id(u)}'`);
  gone("kim");
  await act("j1", init(id("kim")));                    // the receiver cannot be read
  out.receiverLookupFails = await step();
  await act("j1", init(id("lena")));                   // the caller was freed by it
  out.ringAfterFailedLookup = await step();
  await act("j1", { op: "p2p_call_end" });
  await step();
  gone("jack");
  await act("j1", init(id("lena")));                   // the caller cannot be read
  out.callerLookupFails = await step();
  await act("l1", init(id("jack")));                   // lena was freed: this fails on jack's row, not on a call of hers
  out.afterCallerLookupFails = await step();

  // ---- rate limit: 30 at once, then one per 50 ms, per connection and op
  const before = Number(q(`SELECT coalesce(sum(occurrence_count),0) FROM app_logs WHERE message='p2p call decline failed' AND user_id='${id("gina")}'`));
  clients.g1.sendMany(Array.from({ length: 80 }, () => withId("p2p_call_decline", "flood")));
  await step(1500);
  await sleep(2500);
  const handled = Number(q(`SELECT coalesce(sum(occurrence_count),0) FROM app_logs WHERE message='p2p call decline failed' AND user_id='${id("gina")}'`)) - before;
  const limited = Number(q(`SELECT coalesce(sum(occurrence_count),0) FROM app_logs WHERE message='rate limit exceeded, event dropped' AND user_id='${id("gina")}'`));
  out.rateLimit = { sent: 80, accounted: handled + limited, burstHandled: handled >= 30 && handled <= 40 };

  await sleep(1500);
  // The hub's own info rows (a connection closing) are not P2P's and are a
  // listed difference (parity-notes/hub.md); the flood is counted above.
  const rows = JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.user_id, t.metadata), '[]') FROM (
    SELECT level, category, user_id, server_id, message, metadata, request_id, event_code, component, error_kind, sum(occurrence_count) AS occurrences
    FROM app_logs WHERE created_at > '${since}'::timestamptz AND level <> 'info'
      AND NOT (user_id = '${id("gina")}' AND message IN ('p2p call decline failed', 'rate limit exceeded, event dropped'))
    GROUP BY 1,2,3,4,5,6,7,8,9,10) t`) || "[]");
  // A call given up before any frame named it is known only from its row:
  // those ids are labelled in the order the calls were made.
  for (const callId of q(`SELECT (metadata::jsonb)->>'call_id' FROM app_logs WHERE message LIKE 'P2P call initiate: % lookup failed' ORDER BY created_at`).split("\n").filter(Boolean)) h.label(callId);
  // Sorted once the ids are labelled: the stored order follows random ids.
  out.appLogs = rows.map((r) => anon(JSON.stringify(r))).sort().map((r) => JSON.parse(r));
  out.emailJobs = JSON.parse(anon(q(`SELECT coalesce(json_agg(t ORDER BY t.user_id, t.dedupe_key), '[]') FROM (
    SELECT user_id, category, dedupe_key, subject, body_html, status, attempts, last_error, server_event_id, dm_message_id, friendship_id, expires_at,
           next_attempt_at <= created_at + interval '1 second' AS due_now, id ~ '^[0-9a-f]{16}$' AS id_shape FROM email_delivery_jobs) t`)));
  // runtime_telemetry belongs to the runtime stats logger: its row comes
  // with the clock, not with a call.
  out.tables = h.tables().replace(/runtime_telemetry=\d+,?/, "");
} finally {
  for (const c of Object.values(clients)) c.end();
}
h.done(out);
