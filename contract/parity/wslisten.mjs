// A minimal WebSocket listener for the parity scripts: connects with a
// ws-ticket and collects the text frames the hub sends (pings answered),
// for the scripts that check which events a request broadcasts.
import http from "node:http";
import { randomBytes } from "node:crypto";

function frameOut(opcode, payload) {
  const data = Buffer.from(payload);
  const mask = randomBytes(4);
  const head = data.length < 126 ? Buffer.from([0x80 | opcode, 0x80 | data.length]) : null;
  if (!head) throw new Error("control frame too long");
  const body = Buffer.alloc(data.length);
  for (let i = 0; i < data.length; i++) body[i] = data[i] ^ mask[i % 4];
  return Buffer.concat([head, mask, body]);
}

// listen(port, ticket): resolves once upgraded; `take()` returns and clears
// the frames received so far (as parsed JSON), `end()` closes.
export function listen(port, ticket) {
  return new Promise((resolve, reject) => {
    const req = http.request({
      host: "127.0.0.1", port, path: `/ws?ticket=${encodeURIComponent(ticket)}`, agent: false,
      headers: { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") },
    });
    req.on("error", reject);
    req.on("response", (res) => reject(new Error(`ws refused: ${res.statusCode}`)));
    req.on("upgrade", (res, socket, head) => {
      const frames = [];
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
          if (op === 1) frames.push(JSON.parse(p.toString("utf8")));
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("error", () => {});
      parse();
      resolve({
        take: () => frames.splice(0),
        end: () => { try { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); } catch {} },
      });
    });
    req.end();
  });
}

// The frames of the given ops only, with the hub sequence masked.
export const ops = (frames, names) =>
  frames.filter((f) => names.includes(f.op)).map((f) => ({ ...f, seq: typeof f.seq === "number" ? "N" : f.seq }));
