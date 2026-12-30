// A proxy between a music bot and its LiveKit server, for the failure
// scenarios (music-failures.mjs): it logs the signal messages both ways and
// can hold them back, drop them or add its own. With the two media ports
// given, the bot's UDP passes here as well (the candidates LiveKit sends name
// the second port) and can be cut.
//
// It runs as a process of its own, because the scenario's psql calls block
// theirs. The LiveKit HTTP routes (/rtc/validate, /twirp) pass unchanged.
//
// Usage: node contract/parity/signal-proxy.mjs <port> <control port> <livekit port> [<its udp port> <udp port here> <address>]
// (the two UDP ports have as many digits, so that the messages keep their length)
// Everything on 127.0.0.1, except the UDP port: it is on <address>, the
// rtc.node_ip that LiveKit names. Windows sends nothing from a socket of
// another address to 127.0.0.1, so it is one of this machine's that only
// this machine reaches (a virtual switch's). Control (JSON over HTTP POST):
//   /set     { rules: [{ dir: "in"|"out", field, action: "hold"|"drop" }], silent, refuse, deaf }
//            replaces the rules; `field` is the member of SignalRequest
//            ("out") or SignalResponse ("in"). `silent`: a new connection is
//            accepted and never answered; `refuse`: it is closed at once.
//            `deaf`: UDP is dropped, both ways.
//            A held message keeps those behind it, so the order stays.
//   /release sends what is held, and holds no more
//   /inject  { b64 }: a SignalResponse to the newest bot connection
//   /cut     ends the bot connections' TCP, without a word
//   /log     { log: [...] } since the last /clear; /clear empties it
//   /media   { media: { ssrc: { n, first, last, gap, before } } }: the bot's RTP as it came
//            here, cut or not, since the last /clear (times in ms)
//            `join`: { relay, ice }: LiveKit's join and reconnect answers are
//            rewritten for the bot. `relay`: client_configuration.force_relay is
//            ENABLED; `ice`: [{ urls, username, credential }] instead of its ICE
//            servers, a missing username or credential being LiveKit's own.
//            `lossy`: { loss, reorder, seed }: shares of the UDP datagrams, both
//            ways, that are dropped or that three later ones overtake (or 60 ms),
//            chosen by a generator with that seed
//   /ice     { ice: [{ urls }], relay }: LiveKit's last ICE servers, without
//            their credentials, and its force_relay
// Environment: SIGNAL_PROXY_BIND, the address of the two TCP ports (127.0.0.1),
// and SIGNAL_PROXY_UPSTREAM, LiveKit's host (127.0.0.1), for a container.
// A dial's log says what its query asks for (resume, the participant's sid)
// and the token's fingerprint, never the token.
import { createHash } from "node:crypto";
import dgram from "node:dgram";
import http from "node:http";
import net from "node:net";
import { pathToFileURL } from "node:url";

// ---- protobuf, as little as is needed
export function fields(b) {
  const out = [];
  let i = 0;
  const varint = () => { let v = 0n, s = 0n; for (;;) { const c = b[i++]; v |= BigInt(c & 0x7f) << s; s += 7n; if (c < 0x80) return Number(v); } };
  while (i < b.length) {
    const from = i, key = varint(), n = key >>> 3, wire = key & 7;
    if (wire === 0) { const v = varint(); out.push({ n, v, raw: b.subarray(from, i) }); }
    else if (wire === 2) { const len = varint(); out.push({ n, v: b.subarray(i, i + len), raw: b.subarray(from, i + len) }); i += len; }
    else { const len = wire === 1 ? 8 : 4; out.push({ n, v: b.subarray(i, i + len), raw: b.subarray(from, i + len) }); i += len; }
  }
  return out;
}
const get = (f, n) => f.find((x) => x.n === n)?.v;
const text = (f, n) => get(f, n)?.toString("utf8") ?? "";
const varint = (v) => { const o = []; while (v > 127) { o.push((v & 127) | 128); v >>>= 7; } o.push(v); return Buffer.from(o); };
export const bytes = (n, v) => { const b = Buffer.from(v); return Buffer.concat([varint((n << 3) | 2), varint(b.length), b]); };
export const number = (n, v) => Buffer.concat([varint(n << 3), varint(v)]);

// Where the join answer (1) and the reconnect answer (19) have their ICE
// servers and their client configuration.
const PLACES = { 1: { ice: 5, config: 8 }, 19: { ice: 1, config: 2 } };
export const iceOf = (payload) => {
  const [m] = fields(payload), at = PLACES[m?.n];
  if (!at) return null;
  const f = fields(m.v);
  return { ice: all(f, at.ice).map((x) => ({ urls: all(fields(x), 1).map(String), username: text(fields(x), 2), credential: text(fields(x), 3) })), relay: get(fields(get(f, at.config) ?? Buffer.alloc(0)), 5) ?? 0 };
};
export const withIce = (payload, { ice, relay }) => {
  const [m] = fields(payload), at = PLACES[m?.n];
  if (!at) return payload;
  const had = iceOf(payload).ice.find((x) => x.username) ?? { username: "", credential: "" };
  let f = fields(m.v).map((x) => ({ n: x.n, raw: x.raw }));
  if (ice) f = [...f.filter((x) => x.n !== at.ice), ...ice.map((x) => ({ n: at.ice, raw: bytes(at.ice, Buffer.concat([...x.urls.map((u) => bytes(1, u)), bytes(2, x.username ?? had.username), bytes(3, x.credential ?? had.credential)])) }))];
  if (relay) {
    const config = fields(m.v).find((x) => x.n === at.config)?.v ?? Buffer.alloc(0);
    f = [...f.filter((x) => x.n !== at.config), { n: at.config, raw: bytes(at.config, Buffer.concat([...fields(config).filter((x) => x.n !== 5).map((x) => x.raw), number(5, 2)])) }];
  }
  return bytes(m.n, Buffer.concat(f.sort((a, b) => a.n - b.n).map((x) => x.raw)));
};
const unmasked = (payload) => Buffer.concat([payload.length < 126 ? Buffer.from([0x82, payload.length]) : payload.length < 65536 ? Buffer.from([0x82, 126, payload.length >> 8, payload.length & 255])
  : (() => { const h = Buffer.alloc(10); h[0] = 0x82; h[1] = 127; h.writeBigUInt64BE(BigInt(payload.length), 2); return h; })(), payload]);

// The audio section of an SDP: direction, port and what it says of a track.
export const audioSection = (sdp) => {
  const at = sdp.indexOf("m=audio");
  if (at < 0) return null;
  const lines = sdp.slice(at).split("\r\nm=")[0].split("\r\n");
  return { direction: lines.find((l) => /^a=(sendrecv|recvonly|sendonly|inactive)$/.test(l))?.slice(2) ?? null, open: lines[0].split(" ")[1] !== "0",
    msid: lines.filter((l) => l.startsWith("a=msid:")).length, ssrc: lines.filter((l) => l.startsWith("a=ssrc:")).length };
};
const OUT = { 1: "offer", 2: "answer", 3: "trickle", 4: "add_track", 5: "mute", 6: "subscription", 8: "leave", 12: "sync_state", 14: "ping" };
const IN = { 1: "join", 2: "answer", 3: "offer", 4: "trickle", 5: "update", 6: "track_published", 8: "leave", 9: "mute", 10: "speakers", 11: "room_update",
  12: "quality", 16: "refresh_token", 17: "track_unpublished", 19: "reconnect", 23: "track_subscribed", 24: "room_moved" };
export const fingerprint = (token) => createHash("sha256").update(token).digest("hex").slice(0, 8);
const all = (f, n) => f.filter((x) => x.n === n).map((x) => x.v);
const published = (b) => { const f = fields(b), t = fields(get(f, 2) ?? Buffer.alloc(0)); return { cid: text(f, 1), sid: text(t, 1), info: t.map((x) => x.n) }; };
// What a SyncState says (livekit_rtc.proto:505).
const sync = (f) => {
  const sd = (n) => { const d = get(f, n); return d ? { type: text(fields(d), 1), sdp: text(fields(d), 2) } : null; };
  const sub = fields(get(f, 2) ?? Buffer.alloc(0));
  return { fields: f.map((x) => x.n), offer: sd(5), answer: sd(1), subscription: { sids: all(sub, 1).map(String), subscribe: Boolean(get(sub, 2)) }, tracks: all(f, 3).map(published),
    channels: all(f, 4).map((b) => { const c = fields(b); return `${text(c, 1)} id=${get(c, 2) ?? 0} ${get(c, 3) ? "subscriber" : "publisher"}`; }), disabled: all(f, 6).map(String) };
};
const tracks = (p) => p.filter((x) => x.n === 4).map((x) => { const t = fields(x.v); return { sid: text(t, 1), muted: Boolean(get(t, 4)) }; });
function describe(dir, payload) {
  const [m] = fields(payload);
  if (!m) return { field: 0, name: "empty" };
  const name = (dir === "out" ? OUT : IN)[m.n] ?? `field ${m.n}`;
  const e = { field: m.n, name };
  if (!Buffer.isBuffer(m.v)) return e;
  if (name === "refresh_token") return { ...e, token: fingerprint(m.v.toString("utf8")) };
  const f = fields(m.v);
  if (name === "sync_state") Object.assign(e, sync(f));
  if (name === "room_moved") e.token = fingerprint(text(f, 2));
  if (name === "offer" || name === "answer") { e.audio = audioSection(text(f, 2)); e.sections = text(f, 2).split("\r\nm=").slice(1).map((s) => `${s.split(" ")[0]} mid=${s.match(/\r\na=mid:(\S+)/)?.[1]}`); }
  if (name === "mute") { e.sid = text(f, 1); e.muted = Boolean(get(f, 2)); }
  if (name === "track_published") { e.cid = text(f, 1); e.sid = text(fields(get(f, 2) ?? Buffer.alloc(0)), 1); }
  if (name === "track_unpublished") e.sid = text(f, 1);
  if (name === "leave") { e.reason = get(f, 2) ?? 0; e.action = get(f, 3) ?? 0; }
  if (name === "update") e.participants = f.filter((x) => x.n === 1).map((x) => { const p = fields(x.v); return { sid: text(p, 1), identity: text(p, 2), tracks: tracks(p) }; });
  return e;
}

function main() {
  const [port, control, upstream, udp, udpHere] = process.argv.slice(2, 7).map(Number), address = process.argv[7];
  const bind = process.env.SIGNAL_PROXY_BIND ?? "127.0.0.1", host = process.env.SIGNAL_PROXY_UPSTREAM ?? "127.0.0.1";
  let join = null, lastIce = null, lossy = null, random = () => 1, mangled = { seen: 0, dropped: 0, overtaken: 0 };
  let rules = [], silent = false, refuse = false, deaf = false, media = {}, log = [], connections = 0, newest = null;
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
    return { op: buf[0] & 15, payload, mask, at, whole: buf.subarray(0, at + len), rest: buf.subarray(at + len) };
  };
  // The candidates of our UDP port instead of LiveKit's.
  const ours = (whole) => {
    for (let at = 0; (at = whole.indexOf(` ${udp} typ `, at)) >= 0; at++) whole.write(` ${udpHere} typ `, at, "latin1");
    return whole;
  };
  // The bot's UDP candidates with a port where nobody listens: LiveKit
  // would reach the bot past us otherwise.
  const theirs = ({ whole, payload, mask, at }) => {
    const text = payload.toString("latin1").replace(/( udp \d+ \S+ )\d{5}( typ (?!relay))/gi, `$1${udp + 7}$2`), b = Buffer.from(text, "latin1");
    for (let i = 0; i < b.length; i++) b[i] ^= mask[i & 3];
    return Buffer.concat([whole.subarray(0, at), b]);
  };
  // One way of one peer's datagrams through `lossy`.
  const line = (send) => {
    let waiting = [];
    const late = (w) => { if (waiting.includes(w)) { waiting = waiting.filter((x) => x !== w); send(w.d); } };
    return (d) => {
      if (!lossy) return send(d);
      mangled.seen++;
      const x = random();
      if (x < lossy.loss) { mangled.dropped++; return; }
      if (x < lossy.loss + lossy.reorder) { mangled.overtaken++; const w = { d, after: 3 }; waiting.push(w); setTimeout(late, 60, w); return; }
      send(d);
      for (const w of [...waiting]) if (--w.after === 0) late(w);
    };
  };
  if (udp) {
    const here = dgram.createSocket("udp4"), peers = new Map();
    here.on("error", (e) => console.error(`the proxy's UDP: ${e.message}`));
    here.on("message", (m, from) => {
      // RTP, not RTCP (RFC 5761).
      if (m.length > 12 && m[0] >> 6 === 2 && (m[1] < 192 || m[1] > 223)) {
        const now = Date.now(), s = (media[m.readUInt32BE(8)] ??= { n: 0, first: now, last: now, gap: 0, before: now });
        // The longest silence, and when it began.
        if (now - s.last > s.gap) { s.gap = now - s.last; s.before = s.last; }
        s.n++;
        s.last = now;
      }
      if (deaf) return;
      const key = `${from.address}:${from.port}`;
      let up = peers.get(key)?.up;
      if (!up) {
        up = dgram.createSocket("udp4");
        up.on("error", () => {});
        const down = line((a) => here.send(a, from.port, from.address));
        up.on("message", (a) => { if (!deaf) down(a); });
        peers.set(key, { up, send: line((a) => up.send(a, udp, host)) });
      }
      peers.get(key).send(m);
    });
    here.bind(udpHere, address);
  }
  const bots = new Set();
  const messages = (from, to, dir, conn, first) => {
    let buf = first;
    const read = () => {
      for (let f; (f = frame(buf)); buf = f.rest) {
        if (f.op !== 2) { if (f.op === 8) note({ conn, dir, name: "close" }); to.write(f.whole); continue; }
        const e = { conn, dir, ...describe(dir, f.payload) };
        const rule = held.some((h) => h.to === to) ? { action: "hold" } : rules.find((r) => r.dir === dir && r.field === e.field);
        note(rule ? { ...e, [rule.action]: true } : e);
        const ice = dir === "in" ? iceOf(f.payload) : null;
        if (ice) lastIce = { ice: ice.ice.map((i) => ({ urls: i.urls, username: Boolean(i.username) })), relay: ice.relay };
        const whole = ice && join ? unmasked(withIce(f.payload, join)) : !udp ? Buffer.from(f.whole) : dir === "in" ? ours(Buffer.from(f.whole)) : theirs(f);
        if (rule?.action === "hold") held.push({ to, whole });
        else if (rule?.action !== "drop") to.write(whole);
      }
    };
    read();
    from.on("data", (d) => { buf = Buffer.concat([buf, d]); read(); });
  };
  net.createServer((client) => {
    client.on("error", () => {});
    if (refuse) { note({ name: "refused" }); client.destroy(); return; }
    if (silent) { note({ name: "accepted, not answered" }); return; }
    const server = net.connect(upstream, host);
    // As the programs at both ends do: held back, a small message would wait
    // for the acknowledgement of the one before it (40 ms on Linux).
    client.setNoDelay(true); server.setNoDelay(true);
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
      const [path, query] = lines[0].split(" ")[1].split("?"), asks = new URLSearchParams(query);
      const token = asks.get("access_token") ?? lines.find((l) => /^authorization:/i.test(l))?.split(" ").pop() ?? "";
      if (!lines.some((l) => /^upgrade:\s*websocket/i.test(l))) {
        note({ name: "http", path, token: fingerprint(token) });
        server.write(head); client.pipe(server); server.pipe(client);
        return;
      }
      const conn = ++connections;
      note({ name: "dial", conn, path, resume: asks.get("reconnect"), sid: asks.get("sid"), token: fingerprint(token) });
      bots.add(client);
      client.on("close", () => bots.delete(client));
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
  }).listen(port, bind);

  const controls = http.createServer(async (req, res) => {
    let body = "";
    for await (const d of req) body += d;
    const v = body ? JSON.parse(body) : {};
    let answer = {};
    if (req.url === "/set") { rules = v.rules ?? []; silent = v.silent ?? false; refuse = v.refuse ?? false; deaf = v.deaf ?? false; join = v.join ?? null;
      lossy = v.lossy ?? null;
      if (lossy) {
        // mulberry32: the same losses for both servers, datagram by datagram.
        let a = lossy.seed >>> 0;
        random = () => { a = (a + 0x6d2b79f5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
        mangled = { seen: 0, dropped: 0, overtaken: 0 };
      } }
    else if (req.url === "/ice") answer = { ...lastIce, mangled };
    else if (req.url === "/cut") { note({ name: "cut" }); answer.cut = bots.size; for (const c of bots) c.destroy(); }
    else if (req.url === "/media") answer.media = media;
    else if (req.url === "/release") { rules = rules.filter((r) => r.action !== "hold"); answer.released = held.length; for (const m of held.splice(0)) m.to.write(m.whole); }
    else if (req.url === "/inject") {
      const payload = Buffer.from(v.b64, "base64");
      note({ dir: "in", injected: true, ...describe("in", payload) });
      const head = payload.length < 126 ? Buffer.from([0x82, payload.length]) : Buffer.from([0x82, 126, payload.length >> 8, payload.length & 255]);
      newest.write(Buffer.concat([head, payload]));
    } else if (req.url === "/clear") { log = []; media = {}; }
    answer.log = log;
    res.end(JSON.stringify(answer));
  });
  // A step can last longer than the 5 s after which node closes an idle
  // connection, and fetch would find it closed.
  controls.keepAliveTimeout = 300000;
  controls.listen(control, bind, () => console.log("ready"));
}
if (import.meta.url === pathToFileURL(process.argv[1]).href) main();
