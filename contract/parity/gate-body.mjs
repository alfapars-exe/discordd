// The auth gate refusing a request whose body it never reads: an
// unauthenticated multipart upload of a few KB, a large one, one sent with
// Expect: 100-continue, and a chunked one, each followed by a second request
// on the same keep-alive connection where the first one left it open. Go's
// net/http discards up to 256 KiB of an unread body so the connection can be
// reused, and closes it past that. Run once per server and diff.
// Usage: node contract/parity/gate-body.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { request, Agent } from "node:http";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);

// One request on its own keep-alive agent, then a GET on the same agent:
// reused says whether the second request rode the first one's socket.
const pair = (path, size, headers = {}, chunked = false) => new Promise((resolve) => {
  const agent = new Agent({ keepAlive: true, maxSockets: 1 });
  const boundary = "----parity";
  const head = `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="a.bin"\r\nContent-Type: application/octet-stream\r\n\r\n`;
  const body = Buffer.concat([Buffer.from(head), Buffer.alloc(size, 0x61), Buffer.from(`\r\n--${boundary}--\r\n`)]);
  const hdrs = { "Content-Type": `multipart/form-data; boundary=${boundary}`, ...headers };
  if (!chunked) hdrs["Content-Length"] = body.length;
  let firstSocket = null;
  const req = request({ host: "127.0.0.1", port, method: "POST", path, agent, headers: hdrs }, (res) => {
    let text = "";
    res.on("data", (d) => (text += d));
    res.on("end", () => {
      const first = { status: res.statusCode, connection: res.headers.connection ?? null, body: text.replace(/"correlation_id":"[^"]+"/, '"correlation_id":"cid"') };
      setTimeout(() => {
        const r2 = request({ host: "127.0.0.1", port, method: "GET", path: "/api/health", agent }, (res2) => {
          res2.resume();
          res2.on("end", () => { agent.destroy(); resolve({ first, second: res2.statusCode, reused: r2.socket === firstSocket }); });
        });
        r2.on("error", (e) => { agent.destroy(); resolve({ first, second: `error ${e.code}` }); });
        r2.end();
      }, 50);
    });
  });
  req.on("socket", (s) => (firstSocket = s));
  req.on("error", (e) => { agent.destroy(); resolve({ first: `error ${e.code ?? e.message}` }); });
  if (headers.Expect) {
    req.on("continue", () => req.end(body));
    req.flushHeaders();
  } else if (chunked) {
    for (let i = 0; i < body.length; i += 16384) req.write(body.subarray(i, i + 16384));
    req.end();
  } else req.end(body);
});

const out = {};
try {
  for (const [name, path] of [["gate", "/api/users/me/avatar"], ["unrouted", "/api/no-such-route"]]) {
    const o = (out[name] = {});
    o.small = await pair(path, 4 << 10);
    o.limit = await pair(path, (256 << 10) - 300);
    o.large = await pair(path, 2 << 20);
    o.chunkedSmall = await pair(path, 4 << 10, {}, true);
    o.chunkedLarge = await pair(path, 1 << 20, {}, true);
    o.expect = await pair(path, 4 << 10, { Expect: "100-continue" });
    o.badToken = await pair(path, 4 << 10, { Authorization: "Bearer nope" });
  }
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
