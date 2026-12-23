// A proxy between a music bot and its LiveKit server, for the failure
// scenarios (music-failures.mjs): it logs the signal messages both ways and
// can hold them back, drop them or add its own. Media does not pass here.
//
// It runs as a process of its own, because the scenario's psql calls block
// theirs. The LiveKit HTTP routes (/rtc/validate, /twirp) pass unchanged.
//
// Usage: node contract/parity/signal-proxy.mjs <port> <control port> <livekit port>
// Everything on 127.0.0.1. Control (JSON over HTTP POST):
//   /set     { rules: [{ dir: "in"|"out", field, action: "hold"|"drop" }], silent }
//            replaces the rules; `field` is the member of SignalRequest
//            ("out") or SignalResponse ("in"). `silent`: a new connection is
//            accepted and never answered.
//            A held message keeps those behind it, so the order stays.
//   /release sends what is held, and holds no more
//   /inject  { b64 }: a SignalResponse to the newest bot connection
//   /log     { log: [...] } since the last /clear; /clear empties it
import http from "node:http";
import net from "node:net";
import { pathToFileURL } from "node:url";

// ---- protobuf, as little as is needed
export function fields(b) {
  const out = [];
  let i = 0;
  const varint = () => { let v = 0n, s = 0n; for (;;) { const c = b[i++]; v |= BigInt(c & 0x7f) << s; s += 7n; if (c < 0x80) return Number(v); } };
  while (i < b.length) {
    const key = varint(), n = key >>> 3, wire = key & 7;
    if (wire === 0) out.push({ n, v: varint() });
    else if (wire === 2) { const len = varint(); out.push({ n, v: b.subarray(i, i + len) }); i += len; }
    else { const len = wire === 1 ? 8 : 4; out.push({ n, v: b.subarray(i, i + len) }); i += len; }
  }
  return out;
}
const get = (f, n) => f.find((x) => x.n === n)?.v;
const text = (f, n) => get(f, n)?.toString("utf8") ?? "";
const varint = (v) => { const o = []; while (v > 127) { o.push((v & 127) | 128); v >>>= 7; } o.push(v); return Buffer.from(o); };
export const bytes = (n, v) => { const b = Buffer.from(v); return Buffer.concat([varint((n << 3) | 2), varint(b.length), b]); };
export const number = (n, v) => Buffer.concat([varint(n << 3), varint(v)]);

// The audio section of an SDP: direction, port and what it says of a track.
export const audioSection = (sdp) => {
  const at = sdp.indexOf("m=audio");
  if (at < 0) return null;
  const lines = sdp.slice(at).split("\r\nm=")[0].split("\r\n");
  return { direction: lines.find((l) => /^a=(sendrecv|recvonly|sendonly|inactive)$/.test(l))?.slice(2) ?? null, open: lines[0].split(" ")[1] !== "0",
    msid: lines.filter((l) => l.startsWith("a=msid:")).length, ssrc: lines.filter((l) => l.startsWith("a=ssrc:")).length };
};
const OUT = { 1: "offer", 2: "answer", 3: "trickle", 4: "add_track", 5: "mute", 6: "subscription", 8: "leave", 14: "ping" };
const IN = { 1: "join", 2: "answer", 3: "offer", 4: "trickle", 5: "update", 6: "track_published", 8: "leave", 9: "mute", 10: "speakers", 11: "room_update",
  12: "quality", 16: "refresh_token", 17: "track_unpublished", 23: "track_subscribed" };
const tracks = (p) => p.filter((x) => x.n === 4).map((x) => { const t = fields(x.v); return { sid: text(t, 1), muted: Boolean(get(t, 4)) }; });
function describe(dir, payload) {
  const [m] = fields(payload);
  if (!m) return { field: 0, name: "empty" };
  const name = (dir === "out" ? OUT : IN)[m.n] ?? `field ${m.n}`;
  const e = { field: m.n, name };
  if (!Buffer.isBuffer(m.v)) return e;
  const f = name === "refresh_token" ? [] : fields(m.v);
  if (name === "offer" || name === "answer") e.audio = audioSection(text(f, 2));
  if (name === "mute") { e.sid = text(f, 1); e.muted = Boolean(get(f, 2)); }
  if (name === "track_published") { e.cid = text(f, 1); e.sid = text(fields(get(f, 2) ?? Buffer.alloc(0)), 1); }
  if (name === "track_unpublished") e.sid = text(f, 1);
  if (name === "leave") { e.reason = get(f, 2) ?? 0; e.action = get(f, 3) ?? 0; }
  if (name === "update") e.participants = f.filter((x) => x.n === 1).map((x) => { const p = fields(x.v); return { sid: text(p, 1), identity: text(p, 2), tracks: tracks(p) }; });
  return e;
}

function main() {
  const [port, control, upstream] = process.argv.slice(2).map(Number);
  let rules = [], silent = false, log = [], connections = 0, newest = null;
  const held = [];
  const note = (e) => log.push({ t: Date.now(), ...e });

  // One WebSocket message out of `buf` (none of LiveKit's is fragmented).
  const frame = (buf) => {
    if (buf.length < 2) return null;
    let len = buf[1] & 0x7f, at = 2;
    if (len === 126) { if (buf.length < 4) return null; len = buf.readUInt16BE(2); at = 4; }
    else if (len === 127) { if (buf.length < 10) return null; len = Number(buf.readBigUInt64BE(2)); at = 10; }
    const mask = buf[1] & 0x80 ? buf.subarray(at, at + 4) : null;
    if (mask) at += 4;
    if (buf.length < at + len) return null;
    const payload = Buffer.from(buf.subarray(at, at + len));
    if (mask) for (let i = 0; i < len; i++) payload[i] ^= mask[i & 3];
    return { op: buf[0] & 15, payload, whole: buf.subarray(0, at + len), rest: buf.subarray(at + len) };
  };
  const messages = (from, to, dir, conn, first) => {
    let buf = first;
    const read = () => {
      for (let f; (f = frame(buf)); buf = f.rest) {
        if (f.op !== 2) { if (f.op === 8) note({ conn, dir, name: "close" }); to.write(f.whole); continue; }
        const e = { conn, dir, ...describe(dir, f.payload) };
        const rule = held.some((h) => h.to === to) ? { action: "hold" } : rules.find((r) => r.dir === dir && r.field === e.field);
        note(rule ? { ...e, [rule.action]: true } : e);
        const whole = Buffer.from(f.whole);
        if (rule?.action === "hold") held.push({ to, whole });
        else if (rule?.action !== "drop") to.write(whole);
      }
    };
    read();
    from.on("data", (d) => { buf = Buffer.concat([buf, d]); read(); });
  };
  net.createServer((client) => {
    client.on("error", () => {});
    if (silent) { note({ name: "accepted, not answered" }); return; }
    const server = net.connect(upstream, "127.0.0.1");
    server.on("error", () => client.destroy());
    client.on("error", () => server.destroy());
    client.on("close", () => server.destroy());
    server.on("close", () => client.destroy());
    let head = Buffer.alloc(0);
    const start = (d) => {
      head = Buffer.concat([head, d]);
      const end = head.indexOf("\r\n\r\n");
      if (end < 0) return;
      client.off("data", start);
      const lines = head.subarray(0, end).toString("latin1").split("\r\n"), rest = head.subarray(end + 4);
      const path = lines[0].split(" ")[1].split("?")[0];
      if (!lines.some((l) => /^upgrade:\s*websocket/i.test(l))) {
        note({ name: "http", path });
        server.write(head); client.pipe(server); server.pipe(client);
        return;
      }
      const conn = ++connections;
      note({ name: "dial", conn, path });
      // No compression, so that the messages can be read.
      server.write(`${lines.filter((l) => !/^sec-websocket-extensions:/i.test(l)).join("\r\n")}\r\n\r\n`);
      let answer = Buffer.alloc(0);
      const answered = (a) => {
        answer = Buffer.concat([answer, a]);
        const at = answer.indexOf("\r\n\r\n");
        if (at < 0) return;
        server.off("data", answered);
        client.write(answer.subarray(0, at + 4));
        newest = client;
        messages(server, client, "in", conn, answer.subarray(at + 4));
        messages(client, server, "out", conn, rest);
      };
      server.on("data", answered);
    };
    client.on("data", start);
  }).listen(port, "127.0.0.1");

  const controls = http.createServer(async (req, res) => {
    let body = "";
    for await (const d of req) body += d;
    const v = body ? JSON.parse(body) : {};
    let answer = {};
    if (req.url === "/set") { rules = v.rules ?? []; silent = v.silent ?? false; }
    else if (req.url === "/release") { rules = rules.filter((r) => r.action !== "hold"); answer.released = held.length; for (const m of held.splice(0)) m.to.write(m.whole); }
    else if (req.url === "/inject") {
      const payload = Buffer.from(v.b64, "base64");
      note({ dir: "in", injected: true, ...describe("in", payload) });
      const head = payload.length < 126 ? Buffer.from([0x82, payload.length]) : Buffer.from([0x82, 126, payload.length >> 8, payload.length & 255]);
      newest.write(Buffer.concat([head, payload]));
    } else if (req.url === "/clear") log = [];
    answer.log = log;
    res.end(JSON.stringify(answer));
  });
  // A step can last longer than the 5 s after which node closes an idle
  // connection, and fetch would find it closed.
  controls.keepAliveTimeout = 300000;
  controls.listen(control, "127.0.0.1", () => console.log("ready"));
}
if (import.meta.url === pathToFileURL(process.argv[1]).href) main();
