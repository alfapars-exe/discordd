// Answers HTTP and WebSocket requests with the Origin header it received.
const crypto = require("crypto");
const server = require("http").createServer((q, r) => { r.setHeader("access-control-allow-origin", q.headers.origin || "*"); r.end(String(q.headers.origin)); });
server.on("upgrade", (q, s) => {
  const accept = crypto.createHash("sha1").update(q.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  s.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  const text = Buffer.from(String(q.headers.origin)); s.write(Buffer.concat([Buffer.from([0x81, text.length]), text])); s.on("error", () => {});
});
server.listen(Number(process.argv[2]), "127.0.0.1");
