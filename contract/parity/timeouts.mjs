// The http.Server deadlines of server/main.go (ReadTimeout 15 s,
// WriteTimeout 15 s, IdleTimeout 60 s) as a client sees them, on raw
// sockets: a connection that sends nothing, a head that arrives late or
// never ends, a body that stalls or drips, an idle keep-alive connection
// (untouched, with fewer than four bytes, with a late second request), a
// reader that stops reading a large download, and two WebSocket connections
// that outlive all of them (one answering the hub's pings, one silent until
// the hub's own 90 s pong deadline).
//
// Every time is measured from the connect (or from the first response where
// the case says so) and rounded to the second; every case is scheduled so
// that its events fall well inside a second. The cases run side by side, so
// one run takes about 95 s. Run once per server and diff.
//
// Two things are deliberately not measured, because Go itself does not
// answer them the same way twice:
//  - a body that stalls after a head sent in one piece right at the connect:
//    the read deadline (start of the request + 15 s) and the write deadline
//    (end of the head + 15 s) then expire microseconds apart, and whether
//    the handler's answer still gets out is a race. The body cases here send
//    the end of the head one second late, which puts the answer safely
//    inside the write deadline.
//  - how many bytes of a download reach a reader that stopped reading: that
//    is the kernel's buffering. The case reports whether the response was
//    complete.
// Usage: node contract/parity/timeouts.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import net from "node:net";
import http from "node:http";
import { randomBytes } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sec = (ms) => (ms === null ? null : Math.round(ms / 1000));

// One raw connection. `drive(c)` writes to it; the result is what came back
// and when: every response (time of its first byte, status, Connection
// header, body) and how and when the server closed.
function raw(drive, { giveUp = 100_000 } = {}) {
  return new Promise((resolve) => {
    const t0 = Date.now();
    const sock = net.connect({ host: "127.0.0.1", port });
    const chunks = [];
    let closed = null;
    const c = {
      sock,
      t0,
      open: true,
      write: (s) => { if (c.open) sock.write(s); },
      at: async (ms) => { const d = t0 + ms - Date.now(); if (d > 0) await sleep(d); },
      responses: () => parse(chunks),
    };
    sock.on("data", (d) => chunks.push([Date.now() - t0, d]));
    const end = (how) => { if (!closed) { closed = { at: Date.now() - t0, how }; c.open = false; } };
    sock.on("end", () => end("fin"));
    sock.on("error", (e) => end(e.code ?? "error"));
    const timer = setTimeout(() => { end("still open"); sock.destroy(); }, giveUp);
    sock.on("close", () => {
      clearTimeout(timer);
      end("closed");
      resolve({ responses: parse(chunks), closed: closed.how, closedAt: sec(closed.at) });
    });
    sock.on("connect", () => Promise.resolve(drive(c)).catch(() => {}));
  });
}

// Splits what arrived into responses (Content-Length framing; these routes
// never answer chunked).
function parse(chunks) {
  const all = Buffer.concat(chunks.map(([, d]) => d));
  const timeAt = (offset) => { let n = 0; for (const [t, d] of chunks) { n += d.length; if (offset < n) return t; } return null; };
  const out = [];
  let pos = 0;
  while (pos < all.length) {
    const headEnd = all.indexOf("\r\n\r\n", pos);
    if (headEnd < 0) { out.push({ at: sec(timeAt(pos)), partial: all.length - pos }); break; }
    const lines = all.subarray(pos, headEnd).toString("latin1").split("\r\n");
    const headers = Object.fromEntries(lines.slice(1).map((l) => { const i = l.indexOf(":"); return [l.slice(0, i).toLowerCase(), l.slice(i + 1).trim()]; }));
    const len = Number(headers["content-length"] ?? 0);
    const body = all.subarray(headEnd + 4, headEnd + 4 + len);
    out.push({
      at: sec(timeAt(pos)),
      status: lines[0],
      connection: headers.connection ?? null,
      complete: body.length === len,
      // The health answer's length follows its uptime digits; the download's
      // length is the file's.
      body: len > (1 << 20) ? `${len} bytes declared` : len > 300 ? "long" : body.toString("utf8").replace(/"correlation_id":"[^"]+"/, '"correlation_id":"cid"'),
    });
    pos = headEnd + 4 + len;
  }
  return out;
}

const HEALTH = "GET /api/health HTTP/1.1\r\nHost: parity\r\n\r\n";
const waitResponses = async (c, n) => { while (c.open && c.responses().filter((r) => r.complete).length < n) await sleep(20); };
// A request whose head ends one second after it began (see the file comment).
const lateHead = async (c, start, lines) => {
  await c.at(start);
  c.write(lines.slice(0, 2).join("\r\n") + "\r\n");
  await c.at(start + 1000);
  c.write(lines.slice(2).join("\r\n") + "\r\n\r\n");
};
const post = (path, type, length, extra = []) => [`POST ${path} HTTP/1.1`, "Host: parity", `Content-Type: ${type}`, `Content-Length: ${length}`, ...extra];

// A WebSocket connection that answers pings or stays silent; resolves with
// the pings of its first 80 s and whether and when the server closed it
// within `watch` ms.
function socket(path, pong, watch) {
  const headers = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
  return new Promise((resolve) => {
    const t0 = Date.now();
    const req = http.request({ host: "127.0.0.1", port, path, method: "GET", headers, agent: false });
    req.on("error", (e) => resolve({ error: e.code ?? String(e) }));
    req.on("response", (res) => { res.resume(); resolve({ refused: res.statusCode }); });
    req.on("upgrade", (res, sock, head) => {
      const r = { status: res.statusCode, pings: 0, closeFrame: null, closed: "still open", closedAt: null };
      let buf = head;
      const frames = () => {
        for (;;) {
          if (buf.length < 2) return;
          const op = buf[0] & 0x0f;
          let len = buf[1] & 0x7f, off = 2;
          if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
          else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
          if (buf.length < off + len) return;
          const p = buf.subarray(off, off + len);
          buf = buf.subarray(off + len);
          if (op === 9) {
            // The third ping is due at 90 s, the same moment as the pong
            // deadline of a silent client; which of the two the hub gets to
            // first is a race on both servers, so only earlier pings count.
            if (Date.now() - t0 < 80_000) r.pings++;
            // A masked pong with the ping's payload.
            if (pong) { const m = randomBytes(4); sock.write(Buffer.concat([Buffer.from([0x8a, 0x80 | p.length]), m, Buffer.from(p.map((b, i) => b ^ m[i % 4]))])); }
          } else if (op === 8) r.closeFrame = p.length >= 2 ? p.readUInt16BE(0) : "empty";
        }
      };
      const end = (how) => { if (r.closedAt === null) { r.closed = how; r.closedAt = sec(Date.now() - t0); } };
      sock.on("data", (d) => { buf = Buffer.concat([buf, d]); frames(); });
      sock.on("end", () => end("fin"));
      sock.on("error", (e) => end(e.code ?? "error"));
      const timer = setTimeout(() => { sock.destroy(); }, watch);
      sock.on("close", () => { clearTimeout(timer); resolve(r); });
      frames();
    });
    req.end();
  });
}

const out = {};
try {
  await h.register(["alice"]);
  const bearer = `Authorization: Bearer ${users.alice.token}`;
  // A download far larger than the socket buffers, readable by its owner.
  const dir = join(h.runDir, "data", "uploads");
  mkdirSync(dir, { recursive: true });
  const BIG = 48 << 20;
  writeFileSync(join(dir, "0123456789abcdef_big.bin"), Buffer.alloc(BIG, 0x62));
  q(`UPDATE users SET avatar_url='/api/uploads/0123456789abcdef_big.bin' WHERE username='alice'`);
  const download = `GET /api/uploads/0123456789abcdef_big.bin HTTP/1.1\r\nHost: parity\r\n${bearer}\r\n\r\n`;
  const ticket = async () => (await h.call("POST", "/api/auth/ws-ticket", "", h.as("alice"))).json?.data?.ticket;

  const login = JSON.stringify({ username: "alice", password: "not-the-password" });
  const boundary = "----parity";
  const part = `--${boundary}\r\nContent-Disposition: form-data; name="avatar"; filename="a.png"\r\nContent-Type: image/png\r\n\r\n`;
  const multipart = `multipart/form-data; boundary=${boundary}`;

  const cases = {
    // ---- before and during the first request
    // Nothing at all: closed 15 s after the accept, no answer.
    silent: raw(() => {}),
    // The deadline counts from the accept, not from the first byte.
    lateHead: raw(async (c) => { await c.at(5200); c.write("GET /api/health HTTP/1.1\r\nHost: parity\r\n"); }),
    // And it is one deadline for the whole head, not one per read.
    dripHead: raw(async (c) => {
      c.write("GET /api/health HTTP/1.1\r\n");
      for (let i = 0; c.open && i < 30; i++) { await c.at(1200 + i * 1000); c.write(`X-Drip-${i}: 1\r\n`); }
    }),
    // A head that ends late but in time is served.
    headInTime: raw(async (c) => { await lateHead(c, 7200, ["GET /api/health HTTP/1.1", "Host: parity", "X-A: 1"]); await waitResponses(c, 1); c.sock.destroy(); }),

    // ---- the body
    // A JSON body that stops: the handler's read fails at 15 s.
    stalledJson: raw(async (c) => { await lateHead(c, 200, post("/api/auth/login", "application/json", login.length)); c.write(login.slice(0, 20)); }),
    // The same deadline while bytes keep arriving, one a second.
    drippedJson: raw(async (c) => {
      await lateHead(c, 200, post("/api/auth/login", "application/json", login.length));
      for (let i = 0; c.open && i < login.length; i++) { c.write(login[i]); await sleep(1000); }
    }),
    // A slow body that still ends in time is served.
    slowJsonInTime: raw(async (c) => {
      await lateHead(c, 200, post("/api/auth/login", "application/json", login.length));
      c.write(login.slice(0, 20));
      await c.at(8200);
      c.write(login.slice(20));
      await waitResponses(c, 1);
      c.sock.destroy();
    }),
    // A body that stops after a complete JSON value, short of its declared
    // length. A handler that decodes the value from the stream has what it
    // needs (the answer still waits for the rest of the body) ...
    stalledAfterValue: raw(async (c) => {
      await lateHead(c, 200, post("/api/auth/login", "application/json", login.length + 40));
      c.write(login);
    }),
    // ... and one that reads the whole body first (io.ReadAll) has an error.
    stalledAfterDocument: raw(async (c) => {
      await lateHead(c, 200, ["PUT /api/users/me/cosmetics/equipped HTTP/1.1", "Host: parity", "Content-Type: application/json", "Content-Length: 42", bearer]);
      c.write("{}");
    }),
    // A body the handler never reads (net/http reads up to 256 KiB of it
    // before it answers): one that never comes holds the answer back until
    // the read deadline ...
    stalledUnread: raw(async (c) => {
      await lateHead(c, 200, ["GET /api/health HTTP/1.1", "Host: parity", "Content-Length: 50"]);
    }),
    // ... one that comes late holds it back until then, and the connection
    // stays usable ...
    lateUnread: raw(async (c) => {
      await lateHead(c, 200, ["GET /api/health HTTP/1.1", "Host: parity", "Content-Length: 50"]);
      await c.at(5300);
      c.write("x".repeat(50));
    }),
    // ... and one declared longer than 256 KiB is not waited for at all.
    hugeUnread: raw(async (c) => {
      await lateHead(c, 200, ["GET /api/health HTTP/1.1", "Host: parity", "Content-Length: 300000"]);
    }),
    // A multipart upload that stops inside the file part.
    stalledMultipart: raw(async (c) => {
      await lateHead(c, 200, post("/api/users/me/avatar", multipart, 50_000, [bearer]));
      c.write(part + "x".repeat(2000));
    }),
    // The auth gate answers without reading; the unread body is then waited
    // for until the same deadline.
    stalledRefused: raw(async (c) => {
      await lateHead(c, 200, post("/api/users/me/avatar", multipart, 50_000));
      c.write(part + "x".repeat(2000));
    }),
    // The same refusal for a body declared longer than 256 KiB: at once.
    hugeRefused: raw(async (c) => {
      await lateHead(c, 200, post("/api/users/me/avatar", multipart, 300_000));
      c.write(part + "x".repeat(2000));
    }),

    // ---- between requests
    // An idle keep-alive connection: closed 60 s after the answer.
    idle: raw((c) => c.write(HEALTH)),
    // Fewer than four bytes do not start the next request's 15 s.
    idleThreeBytes: raw(async (c) => { c.write(HEALTH); await c.at(5200); c.write("GET"); }),
    // The next request's first bytes do: 15 s from them.
    idleThenStalledHead: raw(async (c) => { c.write(HEALTH); await c.at(5200); c.write("GET /api/health HTTP/1.1\r\nHost: parity\r\n"); }),
    // A stalled body of a later request, counted from that request's start.
    idleThenStalledJson: raw(async (c) => {
      c.write(HEALTH);
      await lateHead(c, 5200, post("/api/auth/login", "application/json", login.length));
      c.write(login.slice(0, 20));
    }),
    // A request after 20 idle seconds is served, and the 60 s start again.
    idleThenRequest: raw(async (c) => { c.write(HEALTH); await c.at(20_200); c.write(HEALTH); }),

    // ---- a reader that stops reading
    // Reading again before the write deadline gets the whole file ...
    readerBack13: raw(async (c) => {
      c.sock.pause();
      c.write(download);
      await c.at(13_300);
      c.sock.resume();
      await waitResponses(c, 1);
      c.sock.destroy();
    }, { giveUp: 40_000 }),
    // ... after it, the connection is gone and the file cut short.
    readerBack16: raw(async (c) => { c.sock.pause(); c.write(download); await c.at(16_300); c.sock.resume(); }, { giveUp: 40_000 }),

    // ---- WebSocket: none of the above; the hub's ping every 30 s and its
    // 90 s pong deadline.
    wsAnswering: socket(`/ws?ticket=${await ticket()}`, true, 75_000),
    wsSilent: socket(`/ws?ticket=${await ticket()}`, false, 100_000),
  };
  for (const [name, p] of Object.entries(cases)) {
    const r = await p;
    out[name] = r;
  }
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
