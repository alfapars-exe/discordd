// A minimal WebSocket client for the parity scripts (raw RFC 6455 over
// node:http, as ws.mjs speaks it) and the frame normalisation they share:
// frames are compared per client and per step as a sorted set, with seq
// numbers, ids and times masked by shape (zones and fractions kept).
// Usage:
//   const ws = wsClients(h, port);
//   const c = await ws.open("alice");        // ready + voice_states_sync drained
//   ... await ws.step({ alice: c, bob: d }); // { alice: [frames], bob: [...] }
//   ws.closeAll();
import http from "node:http";
import { randomBytes } from "node:crypto";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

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

function connect(port, path) {
  const headers = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, path, method: "GET", headers, agent: false });
    req.on("error", reject);
    req.on("response", (res) => reject(new Error(`ws refused: ${res.statusCode}`)));
    req.on("upgrade", (res, socket, head) => {
      const c = { frames: [], closed: null, socket };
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
          else if (op === 8) c.closed = { code: p.length >= 2 ? p.readUInt16BE(0) : null };
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("error", () => {});
      parse();
      c.take = () => c.frames.splice(0);
      c.send = (v) => socket.write(frameOut(1, JSON.stringify(v)));
      c.sendText = (text) => socket.write(frameOut(1, text));
      c.end = () => { try { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); } catch {} };
      resolve(c);
    });
    req.end();
  });
}

// Times keep their zone and whether the fraction is Go-shaped; dates before
// 2026 are seeded and shown as written.
const maskTimes = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (/^20(1\d|2[0-5])-/.test(m) ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));

// opts.fix(frame) may rewrite a frame once its ids are labelled (e.g. to
// order pairs that follow random ids).
// Stored upload names ("{16 hex}_{name}", "dmstage_{16 hex}_{name}"): the
// random prefix gets a label (harness.anon's \b misses it before "_").
// Group ids and call rooms ("gdm_{32 hex}") are labelled too.
export const diskNames = (h, s) => s.replace(/(^|[/"\s]|dmstage_)([0-9a-f]{16})_/g, (_, p, hex) => `${p}${h.label(hex)}_`)
  .replace(/gdm_room_[0-9a-f]{32}|gdm_[0-9a-f]{32}/g, (m) => h.label(m));

export function wsClients(h, port, opts = {}) {
  const open = [];
  // Frames that carry no information for these scenarios: presence of the
  // test users coming and going.
  const noise = new Set(["presence_update", "ready", "voice_states_sync"]);
  const norm = (f) => {
    const g = structuredClone(f);
    if (typeof g.seq === "number") g.seq = "N";
    if (typeof g.dm_sequence === "string") g.dm_sequence = "N";
    // Outbox numbering follows the workers' commit order, which is timing.
    if (typeof g.channel_sequence === "number") g.channel_sequence = "N";
    if (typeof g.event_id === "string") g.event_id = g.event_id.replace(/\d+$/, "N");
    let t = maskTimes(h.anon(diskNames(h, JSON.stringify(g)))).replace(/\b[0-9a-f]{16}\b/g, "HEX16").replace(/\b[0-9a-f]{64}\b/g, "HEX64");
    // The fix sees labelled ids, so an order it imposes is the same on both
    // servers.
    if (opts.fix) t = JSON.stringify(opts.fix(JSON.parse(t)));
    return t;
  };
  const api = {
    async open(user) {
      const t = (await h.call("POST", "/api/auth/ws-ticket", "", h.as(user))).json?.data?.ticket;
      const c = await connect(port, `/ws?ticket=${t}`);
      open.push(c);
      // ready, voice_states_sync and the presence fan-out of this connection.
      for (let i = 0; i < 40 && !c.frames.some((f) => f.op === "voice_states_sync"); i++) await sleep(50);
      return c;
    },
    // Waits `wait` ms (more while frames keep arriving), then takes every
    // client's frames, normalised and sorted.
    async step(clients, wait = 700) {
      await sleep(wait);
      let total = -1;
      for (let i = 0; i < 20; i++) {
        const n = Object.values(clients).reduce((a, c) => a + c.frames.length, 0);
        if (n === total) break;
        total = n;
        await sleep(250);
      }
      const r = {};
      for (const [name, c] of Object.entries(clients)) r[name] = c.take().filter((f) => !noise.has(f.op)).map(norm).sort();
      return r;
    },
    // Drops whatever is queued (e.g. presence after a connect).
    async drain(clients, wait = 400) { await sleep(wait); for (const c of Object.values(clients)) c.take(); },
    closeAll() { for (const c of open) c.end(); },
  };
  return api;
}

// A small valid PNG (1x1, RGBA) and a text body for multipart sends.
export const PNG_1x1 = Buffer.from("89504e470d0a1a0a0000000d4948445200000001000000010806000000" +
  "1f15c4890000000d49444154789c6360f8cfc0f01f0005000201e5274fa40000000049454e44ae426082", "hex");

// multipart/form-data body: fields [[name, value]] and files
// [[field, filename, contentType|null, Buffer]].
export function multipart(fields = [], files = []) {
  const boundary = "----parity" + randomBytes(8).toString("hex");
  const parts = [];
  for (const [k, v] of fields) parts.push(Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="${k}"\r\n\r\n${v}\r\n`));
  for (const [k, name, type, data] of files) {
    parts.push(Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="${k}"; filename="${name}"\r\n${type ? `Content-Type: ${type}\r\n` : ""}\r\n`));
    parts.push(Buffer.from(data));
    parts.push(Buffer.from("\r\n"));
  }
  parts.push(Buffer.from(`--${boundary}--\r\n`));
  return { body: Buffer.concat(parts), type: `multipart/form-data; boundary=${boundary}` };
}
