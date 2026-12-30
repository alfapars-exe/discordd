// The HTTP/1.1 wire as net/http's server writes it, for request heads that
// never reach a handler or reach it in an unusual form: request lines and
// headers readRequest refuses (400, 431, 501, 505, 417 written raw by
// conn.serve), the targets the ServeMux and serverHandler decide (`*`,
// CONNECT, escaped paths), and what the connection does afterwards (closed,
// or still open for the next request).
//
// Usage: node contract/parity/http-wire.mjs <server-exe> <port>
//
// Every case is one connection. The request is written byte for byte as
// listed; the answer is read until the server closes the connection, or
// until it has been quiet for 1.5 s with a complete answer in hand (then
// "open" is recorded). Date is masked, a generated X-Request-Id is masked,
// and long bodies are shown by length. The access-log section compares the
// one "http request" record RequestLogger writes per request: its fields in
// order (time masked, the duration as under or over a second).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import net from "node:net";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// One raw exchange. `parts` are written one after another, `gap` ms apart.
const exchange = (parts, { gap = 0, quiet = 1500, limit = 20000, halfClose = false } = {}) => new Promise((resolve) => {
  const sock = net.connect(Number(port), "127.0.0.1");
  let buf = Buffer.alloc(0);
  let done = false;
  let timer = null;
  const finish = (how) => {
    if (done) return;
    done = true;
    clearTimeout(timer);
    clearTimeout(hard);
    sock.destroy();
    resolve({ buf, how });
  };
  const hard = setTimeout(() => finish(`open after ${limit} ms`), limit);
  sock.on("data", (c) => {
    buf = Buffer.concat([buf, c]);
    clearTimeout(timer);
    timer = setTimeout(() => finish("open"), quiet);
  });
  sock.on("end", () => finish("closed"));
  sock.on("close", () => finish("closed"));
  sock.on("error", (e) => {
    // No local port was free: nothing reached the server, ask again.
    if (e.code === "EADDRINUSE" && e.syscall === "connect" && !done) {
      done = true;
      clearTimeout(timer);
      clearTimeout(hard);
      sock.destroy();
      setTimeout(() => resolve(exchange(parts, { gap, quiet, limit, halfClose })), 200);
      return;
    }
    finish(`error ${e.code}`);
  });
  sock.on("connect", async () => {
    for (const [i, p] of parts.entries()) {
      if (i > 0 && gap) await sleep(gap);
      if (!sock.destroyed) sock.write(typeof p === "string" ? Buffer.from(p, "latin1") : p);
    }
    if (halfClose && !sock.destroyed) sock.end();
  });
});

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
// The answer as text: the head line by line (Date masked), the body or its
// length when long.
const show = ({ buf, how }) => {
  const text = buf.toString("latin1");
  const split = text.indexOf("\r\n\r\n");
  const head = (split < 0 ? text : text.slice(0, split)).split("\r\n").map((l) => {
    if (/^date:/i.test(l)) return "Date: (masked)";
    return l.replace(UUID, "uuid");
  });
  // Header names are compared in lower case: Go writes them canonical,
  // hyper in lower case. Their order is not compared either.
  const [first, ...rest] = head;
  const headers = rest.map((l) => { const i = l.indexOf(":"); return i < 0 ? l : l.slice(0, i).toLowerCase() + l.slice(i); }).sort();
  let body = split < 0 ? null : text.slice(split + 4).replace(UUID, "uuid");
  if (body !== null && body.length > 300) body = `${body.length} bytes`;
  return { status: first ?? "(nothing)", headers, body, connection: how };
};
const H = `Host: 127.0.0.1:${port}\r\n`;
const run = async (parts, opts) => show(await exchange([].concat(parts), opts));
// Every answer on the connection, one by one: status, the headers that tell
// the requests apart or end the connection, and the body or its length.
const runAll = async (parts, opts) => {
  const { buf, how } = await exchange([].concat(parts), opts);
  const answers = buf.toString("latin1").split(/(?=HTTP\/1\.[01] \d{3} )/).filter(Boolean).map((text) => {
    const split = text.indexOf("\r\n\r\n");
    const [status, ...headers] = text.slice(0, split).replace(UUID, "uuid").split("\r\n");
    const kept = headers.map((l) => l.replace(/^[^:]*/, (n) => n.toLowerCase())).filter((l) => /^(x-request-id|location|connection|content-length):/.test(l)).sort();
    const body = text.slice(split + 4);
    return [status, ...kept, body.length > 200 ? `${body.length} bytes` : body.replace(UUID, "uuid")].join(" | ");
  });
  return [...answers, how];
};

const out = {};
try {
  await h.register(["alice"]);
  const auth = `Authorization: Bearer ${h.users.alice.token}\r\n`;

  // A file under /static/landing/, which is streamed.
  mkdirSync(join(h.runDir, "data", "landing"), { recursive: true });
  writeFileSync(join(h.runDir, "data", "landing", "blob.bin"), Buffer.alloc(300_000, 1));

  // ---- readRequest: the request line
  out.requestLine = {};
  for (const [name, raw] of [
    ["baseline", `GET /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["bad method token", `G(T /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["method with a slash", `GE/T /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["lower-case method", `get /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["missing version", `GET /api/nope\r\n${H}\r\n`],
    ["only a method", `GET\r\n${H}\r\n`],
    ["two spaces", `GET  /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["trailing space", `GET /api/nope HTTP/1.1 \r\n${H}\r\n`],
    ["HTTP/2.0", `GET /api/nope HTTP/2.0\r\n${H}\r\n`],
    ["HTTP/0.9", `GET /api/nope HTTP/0.9\r\n${H}\r\n`],
    ["HTTP/1.2", `GET /api/nope HTTP/1.2\r\n${H}\r\n`],
    ["HTTP/1.10", `GET /api/nope HTTP/1.10\r\n${H}\r\n`],
    ["HTTP/3.0", `GET /api/nope HTTP/3.0\r\n${H}\r\n`],
    ["lower-case http", `GET /api/nope http/1.1\r\n${H}\r\n`],
    ["no slash target", `GET nope HTTP/1.1\r\n${H}\r\n`],
    ["fragment", `GET /api/nope#frag HTTP/1.1\r\n${H}\r\n`],
    ["raw NUL in path", `GET /api/no\x00pe HTTP/1.1\r\n${H}\r\n`],
    ["raw tab in path", `GET /api/no\tpe HTTP/1.1\r\n${H}\r\n`],
    ["raw non-ASCII path", Buffer.concat([Buffer.from("GET /api/n\xc3\xbcpe HTTP/1.1\r\n", "latin1"), Buffer.from(`${H}\r\n`)])],
    ["raw quote and brace", `GET /api/"nope"{x} HTTP/1.1\r\n${H}\r\n`],
    ["bad escape", `GET /api/%zz HTTP/1.1\r\n${H}\r\n`],
    ["bad escape in query", `GET /api/nope?x=%zz HTTP/1.1\r\n${H}\r\n`],
    ["leading CRLF", `\r\nGET /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["bare LF line ends", `GET /api/nope HTTP/1.1\n${H.replace("\r\n", "\n")}\n`],
    ["long target 70000", `GET /api/${"a".repeat(70000)} HTTP/1.1\r\n${H}\r\n`],
    ["PRI * HTTP/2.0", `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`],
  ]) out.requestLine[name] = await run(raw);

  // ---- readRequest: headers
  out.headers = {};
  for (const [name, raw] of [
    ["HTTP/1.1 without Host", `GET /api/nope HTTP/1.1\r\n\r\n`],
    ["HTTP/1.0 without Host", `GET /api/nope HTTP/1.0\r\n\r\n`],
    ["HTTP/1.0 with Host", `GET /api/nope HTTP/1.0\r\n${H}\r\n`],
    ["HTTP/1.0 keep-alive", `GET /api/nope HTTP/1.0\r\n${H}Connection: keep-alive\r\n\r\n`],
    ["empty Host", `GET /api/nope HTTP/1.1\r\nHost:\r\n\r\n`],
    ["two Host headers", `GET /api/nope HTTP/1.1\r\n${H}${H}\r\n`],
    ["Host with a space", `GET /api/nope HTTP/1.1\r\nHost: a b\r\n\r\n`],
    ["Host with a slash", `GET /api/nope HTTP/1.1\r\nHost: a/b\r\n\r\n`],
    ["header name with a space", `GET /api/nope HTTP/1.1\r\n${H}Bad Name: x\r\n\r\n`],
    ["space before the colon", `GET /api/nope HTTP/1.1\r\n${H}X-A : x\r\n\r\n`],
    ["header without a colon", `GET /api/nope HTTP/1.1\r\n${H}NoColon\r\n\r\n`],
    ["empty header name", `GET /api/nope HTTP/1.1\r\n${H}: x\r\n\r\n`],
    ["header name with a non-token byte", `GET /api/nope HTTP/1.1\r\n${H}X(a): x\r\n\r\n`],
    ["control byte in a value", `GET /api/nope HTTP/1.1\r\n${H}X-A: a\x01b\r\n\r\n`],
    ["DEL in a value", `GET /api/nope HTTP/1.1\r\n${H}X-A: a\x7fb\r\n\r\n`],
    ["obs-text in a value", `GET /api/nope HTTP/1.1\r\n${H}X-A: a\xe9b\r\n\r\n`],
    ["folded line", `GET /api/nope HTTP/1.1\r\n${H}X-A: a\r\n b\r\n\r\n`],
    ["first header folded", `GET /api/nope HTTP/1.1\r\n x: y\r\n${H}\r\n`],
    ["Expect other", `GET /api/nope HTTP/1.1\r\n${H}Expect: something\r\n\r\n`],
    ["Expect 100-continue no body", `GET /api/nope HTTP/1.1\r\n${H}Expect: 100-continue\r\n\r\n`],
    ["150 headers", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 150 }, (_, i) => `X-H${i}: v\r\n`).join("")}\r\n`],
    ["99 headers and Host", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 99 }, (_, i) => `X-H${i}: v\r\n`).join("")}\r\n`],
    ["100 headers and Host", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 100 }, (_, i) => `X-H${i}: v\r\n`).join("")}\r\n`],
    ["150 headers around a request id and a login", `GET /api/bots HTTP/1.1\r\n${Array.from({ length: 150 }, (_, i) => `X-H${i}: v\r\n`).join("")}${H}X-Request-Id: after-150\r\n${auth}\r\n`],
    ["header of 1000000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(1000000)}\r\n\r\n`],
    ["header of 8000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(8000)}\r\n\r\n`],
    ["header of 500000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(500000)}\r\n\r\n`],
    // What a large head carries besides its size still counts.
    ["header of 1000000 bytes, then a request id and a login", `GET /api/bots HTTP/1.1\r\n${H}X-Big: ${"b".repeat(1000000)}\r\nX-Request-Id: after-the-big-one\r\n${auth}\r\n`],
    ["499 headers and Host", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 499 }, (_, i) => `X-H${i}: v\r\n`).join("")}\r\n`],
    ["500 headers and Host", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 500 }, (_, i) => `X-H${i}: v\r\n`).join("")}\r\n`],
    ["150 Connection lines", `GET /api/nope HTTP/1.1\r\n${H}${"Connection: x\r\n".repeat(150)}\r\n`],
    ["150 Connection lines, the last one close", `GET /api/nope HTTP/1.1\r\n${H}${"Connection: x\r\n".repeat(150)}Connection: close\r\n\r\n`],
    ["header name of 70000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X${"n".repeat(70000)}: v\r\n\r\n`],
    ["5000 folded lines", `GET /api/nope HTTP/1.1\r\n${H}X-A: b\r\n${` ${"a".repeat(97)}\r\n`.repeat(5000)}\r\n`],
    ["CR before a name and after a value", `GET /api/nope HTTP/1.1\r\n${H}\rX-Request-Id: seen\r\r\n\r\n`],
    ["header of 1100000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(1100000)}\r\n\r\n`],
    ["headers of 1100000 bytes in many lines", `GET /api/nope HTTP/1.1\r\n${H}${Array.from({ length: 110 }, (_, i) => `X-B${i}: ${"b".repeat(10000)}\r\n`).join("")}\r\n`],
  ]) out.headers[name] = await run(raw);

  // ---- request framing
  out.framing = {};
  const post = (extra, body = "") => `POST /api/nope HTTP/1.1\r\n${H}${extra}\r\n${body}`;
  for (const [name, raw] of [
    ["Content-Length 5", post("Content-Length: 5\r\n", "hello")],
    ["two equal Content-Length", post("Content-Length: 5\r\nContent-Length: 5\r\n", "hello")],
    ["two different Content-Length", post("Content-Length: 5\r\nContent-Length: 6\r\n", "hello!")],
    ["Content-Length list", post("Content-Length: 5, 5\r\n", "hello")],
    ["Content-Length not a number", post("Content-Length: abc\r\n")],
    ["Content-Length negative", post("Content-Length: -1\r\n")],
    ["Content-Length plus sign", post("Content-Length: +5\r\n", "hello")],
    ["Content-Length with spaces", post("Content-Length:  5 \r\n", "hello")],
    ["chunked", post("Transfer-Encoding: chunked\r\n", "5\r\nhello\r\n0\r\n\r\n")],
    ["chunked and Content-Length", post("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n", "5\r\nhello\r\n0\r\n\r\n")],
    ["Transfer-Encoding gzip", post("Transfer-Encoding: gzip\r\n", "x")],
    ["Transfer-Encoding gzip, chunked", post("Transfer-Encoding: gzip, chunked\r\n", "5\r\nhello\r\n0\r\n\r\n")],
    ["Transfer-Encoding identity", post("Transfer-Encoding: identity\r\n", "x")],
    ["two Transfer-Encoding chunked", post("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n", "5\r\nhello\r\n0\r\n\r\n")],
    ["Transfer-Encoding Chunked", post("Transfer-Encoding: Chunked\r\n", "5\r\nhello\r\n0\r\n\r\n")],
    ["chunked on HTTP/1.0", `POST /api/nope HTTP/1.0\r\n${H}Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n`],
    ["bad chunk size", post("Transfer-Encoding: chunked\r\n", "zz\r\nhello\r\n0\r\n\r\n")],
    ["GET with a body", `GET /api/nope HTTP/1.1\r\n${H}Content-Length: 5\r\n\r\nhello`],
  ]) out.framing[name] = await run(raw);

  // A head cut off by the client's half-close, and one never finished
  // (the 15 s read deadline).
  out.cut = {
    "half-closed in the head": await run(`GET /api/nope HTTP/1.1\r\n${H}`, { halfClose: true }),
    "half-closed in the request line": await run(`GET /api/no`, { halfClose: true }),
    "half-closed with nothing": await run([], { halfClose: true }),
  };

  // ---- targets the mux and the server decide
  out.targets = {};
  for (const [name, raw] of [
    ["GET *", `GET * HTTP/1.1\r\n${H}\r\n`],
    ["HEAD *", `HEAD * HTTP/1.1\r\n${H}\r\n`],
    ["POST * with a body", `POST * HTTP/1.1\r\n${H}Content-Length: 5\r\n\r\nhello`],
    ["OPTIONS *", `OPTIONS * HTTP/1.1\r\n${H}\r\n`],
    ["OPTIONS *?x=1", `OPTIONS *?x=1 HTTP/1.1\r\n${H}\r\n`],
    ["GET /%77s", `GET /%77s HTTP/1.1\r\n${H}\r\n`],
    ["GET /%77s Origin", `GET /%77s HTTP/1.1\r\n${H}Origin: http://localhost\r\n\r\n`],
    ["GET /%61pi/nope", `GET /%61pi/nope HTTP/1.1\r\n${H}\r\n`],
    ["GET /api/internal/music-worker/%6Aob", `GET /api/internal/music-worker/%6Aob HTTP/1.1\r\n${H}Origin: http://localhost\r\n\r\n`],
    ["CONNECT host:port", `CONNECT 127.0.0.1:${port} HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT /", `CONNECT / HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT /api/health", `CONNECT /api/health HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT /api/nope", `CONNECT /api/nope HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT /api/nope with a body", `CONNECT /api/nope HTTP/1.1\r\n${H}Content-Length: 5\r\n\r\nhello`],
    ["GET http://host", `GET http://127.0.0.1:${port} HTTP/1.1\r\n${H}\r\n`],
    ["GET http://host?x=1", `GET http://127.0.0.1:${port}?x=1 HTTP/1.1\r\n${H}\r\n`],
    ["GET http://host/api/nope", `GET http://127.0.0.1:${port}/api/nope HTTP/1.1\r\n${H}\r\n`],
    // Bytes and forms the http crate refuses, or reads otherwise.
    ["GET /api/health#x", `GET /api/health#x HTTP/1.1\r\n${H}\r\n`],
    ["GET /api//health with a raw query", `GET /api//health?a=<\xc3\xbc\xff>"#x HTTP/1.1\r\n${H}\r\n`],
    ["GET /api//<health>[%2f", `GET /api//<health>[%2f HTTP/1.1\r\n${H}\r\n`],
    ["GET /static/landing/blob.bin/ with a raw query", `GET /static/landing/blob.bin/?a=<\xc3\xbc\xff>"#x HTTP/1.1\r\n${H}\r\n`],
    ["GET http:/api/nope", `GET http:/api/nope HTTP/1.1\r\n${H}\r\n`],
    ["GET http:///api/nope", `GET http:///api/nope HTTP/1.1\r\n${H}\r\n`],
    ["GET http://a<b/api/nope", `GET http://a<b/api/nope HTTP/1.1\r\n${H}\r\n`],
    ["GET http://h:99999?<", `GET http://h:99999?< HTTP/1.1\r\n${H}\r\n`],
    ["GET mailto:x", `GET mailto:x HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT a:1/api/nope", `CONNECT a:1/api/nope HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT *", `CONNECT * HTTP/1.1\r\n${H}\r\n`],
    ["CONNECT a:1?x", `CONNECT a:1?x HTTP/1.1\r\n${H}\r\n`],
  ]) out.targets[name] = await run(raw);
  // r.Host is an absolute target's host (CheckOrigin compares it).
  const upgrade = `Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n`;
  for (const origin of ["h.test", `127.0.0.1:${port}`]) {
    const { status } = await run(`GET http://h.test/ws?token=${h.users.alice.token} HTTP/1.1\r\n${H}Origin: http://${origin}\r\n${upgrade}\r\n`);
    out.targets[`GET http://h.test/ws from ${origin.replace(/:.*/, "")}`] = status;
  }
  // Every byte value in a path and in a query.
  out.bytes = {};
  for (const [name, target] of [["path", (c) => `/api/n${c}x`], ["query", (c) => `/api/nope?a=${c}x`]]) {
    const got = {};
    await Promise.all(Array.from({ length: 16 }, async (_, w) => {
      for (let i = w; i < 256; i += 16) {
        const { status, connection } = await run(`GET ${target(String.fromCharCode(i))} HTTP/1.1\r\n${H}\r\n`, { quiet: 500 });
        (got[`${status}, ${connection}`] ??= []).push(i);
      }
    }));
    out.bytes[name] = Object.fromEntries(Object.entries(got).sort().map(([k, v]) => [k, v.sort((a, b) => a - b).join(" ")]));
  }

  // ---- several requests in one packet: Go reads one at a time, so every
  // answer is the one to its own request, in order, and a refusal comes
  // after the answers owed.
  {
    const lines = Array.from({ length: 150 }, (_, i) => `X-H${i}: v\r\n`).join("");
    const get = (path, id, extra = "") => `GET ${path} HTTP/1.1\r\n${H}${extra}X-Request-Id: ${id}\r\n\r\n`;
    const bad = `G(T / HTTP/1.1\r\n${H}\r\n`;
    const plain = get("/api/bots", "plain");
    const large = get("/api/bots", "large", lines + auth);
    const login = `POST /api/auth/login HTTP/1.1\r\n${H}Content-Type: application/json\r\n`;
    const file = "/static/landing/blob.bin";
    out.pipelined = {};
    for (const [name, raw, opts] of [
      ["no login, then 150 lines with one", plain + large],
      ["150 lines with a login, then none", large + plain],
      ["no login, then a 1000000-byte head with one", plain + get("/api/bots", "big", `X-Big: ${"b".repeat(1000000)}\r\n${auth}`)],
      ["POST with a body, then 150 lines with a login", `${login}Content-Length: 2\r\n\r\n{}${large}`],
      ["chunked POST, then 150 lines with a login", `${login}Transfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n${large}`],
      ["empty path, then 404", get(`http://127.0.0.1:${port}`, "a") + get("/api/nope", "b")],
      ["404, then empty path", get("/api/nope", "a") + get(`http://127.0.0.1:${port}`, "b")],
      ["raw query, then none", get("/api//health?<", "a") + get("/api//health?b", "b")],
      ["good, good, bad", get("/api/n1", "a") + get("/api/n2", "b") + bad],
      ["good, good with a login, bad", get("/api/n1", "a") + get("/api/bots", "b", auth) + bad],
      ["five good with a login, bad", ["a", "b", "c", "d", "e"].map((i) => get("/api/bots", i, auth)).join("") + bad],
      // The next head waits for the end of each kind of answer.
      ["a streamed file, then 404", get(file, "a") + get("/api/nope", "b")],
      ["HEAD of a file, then 404", get(file, "a").replace("GET", "HEAD") + get("/api/nope", "b")],
      ["a range, then 404", get(file, "a", "Range: bytes=10-19\r\n") + get("/api/nope", "b")],
      ["a preflight, then 404", get("/api/bots", "a", "Origin: http://localhost\r\nAccess-Control-Request-Method: GET\r\n").replace("GET", "OPTIONS") + get("/api/nope", "b")],
      ["OPTIONS *, then 404", `OPTIONS * HTTP/1.1\r\n${H}\r\n${get("/api/nope", "b")}`],
      ["an unread body, then 404", `POST /api/bots HTTP/1.1\r\n${H}X-Request-Id: a\r\nContent-Length: 20000\r\n\r\n${"x".repeat(20000)}${get("/api/nope", "b")}`],
      ["Connection: close, then 404", get("/api/nope", "a", "Connection: close\r\n") + get("/api/nope", "b")],
      ["half a head, the rest later", [get("/api/nope", "a") + "GET /api/n", `ope2 HTTP/1.1\r\n${H}X-Request-Id: b\r\n\r\n`], { gap: 500 }],
      ["half a head, then the end", `${get("/api/nope", "a")}GET /api/n`, { halfClose: true }],
      ["three bytes, then the end", `${get("/api/nope", "a")}GET`, { halfClose: true }],
      ["POST, CRLF, then the end", `${login}Content-Length: 2\r\n\r\n{}\r\n`, { halfClose: true }],
    ]) out.pipelined[name] = await runAll(raw, opts);
    // The bytes of a next head end the idle wait: 15 s from the answer. A
    // line that is cut short is judged as it is, a whole one gets silence.
    const began = Date.now();
    await Promise.all([
      ["half a request line", "GET /api/n"],
      ["a request line", "GET /api/n HTTP/1.1"],
      ["half a header name", `GET /api/n HTTP/1.1\r\n${H}X-`],
      ["half a header value", `GET /api/n HTTP/1.1\r\n${H}X-A: b`],
      ["a bad header line, its end not known", `GET /api/n HTTP/1.1\r\n${H}X(: b\r\n`],
    ].flatMap(([name, part]) => [["first: ", ""], ["next: ", get("/api/nope", "a")]].map(async ([which, before]) => {
      out.pipelined[`${which}${name}, never finished`] = null; // the order of the cases
      const got = await runAll(before + part, { quiet: 25000, limit: 25000 });
      out.pipelined[`${which}${name}, never finished`] = [...got, `after ${Math.round((Date.now() - began) / 1000)} s`];
    })));
    // A connection that is reused after each kind of answer.
    out.pipelined["one after another"] = await runAll([get(file, "a"), get("/api/bots", "b", auth), get(file, "c").replace("GET", "HEAD"), large, get("/api/nope", "e")], { gap: 200 });
  }

  // ---- a body nobody reads, on a connection that closes anyway: Go
  // answers at once, and an HTTP/1.0 answer has no `Connection: close`.
  {
    const post = (version, extra) => `POST /api/nope HTTP/${version}\r\n${H}${extra}\r\n`;
    const expect = "Expect: 100-continue\r\nContent-Length: 2\r\n";
    const quick = async (raw) => {
      const began = Date.now();
      const answers = await runAll(raw, { quiet: 4000 });
      // Go drops the socket of a request that says close with its body
      // unread, and the client may see a reset; here it is always a FIN.
      if (answers.at(-1) === "error ECONNRESET") answers[answers.length - 1] = "closed";
      return [...answers, Date.now() - began < 3000 || answers.at(-1) === "open" ? "at once" : "late"];
    };
    out.closing = {
      "1.0 Expect with its body": await quick(post("1.0", expect) + "ab"),
      "1.0 Expect without its body": await quick(post("1.0", expect)),
      // (Go keeps this connection to the read deadline, for the body.)
      "1.1 Expect without its body": (await quick(post("1.1", expect))).slice(0, 1),
      "1.0 body held back": await quick(post("1.0", "Content-Length: 2\r\n")),
      "1.0 Content-Length 300000": await quick(post("1.0", "Content-Length: 300000\r\n") + "x".repeat(300000)),
      "1.1 close, body held back": await quick(post("1.1", "Connection: close\r\nContent-Length: 2\r\n")),
      "1.1 close, Content-Length 300000": await quick(post("1.1", "Connection: close\r\nContent-Length: 300000\r\n") + "x".repeat(300000)),
      "1.0 keep-alive, a body, then 404": await quick(`${post("1.0", "Connection: keep-alive\r\nContent-Length: 2\r\n")}ab${post("1.0", "Connection: keep-alive\r\n")}`),
    };
  }

  // ---- the connection after the answer
  out.after = {};
  const twice = (a, b) => run([a, b], { gap: 300 });
  out.after["404 then 404"] = await twice(`GET /api/nope HTTP/1.1\r\n${H}\r\n`, `GET /api/nope2 HTTP/1.1\r\n${H}\r\n`);
  // A body past a handler's MaxBytesReader, sent in full: client-log's
  // 16 KiB (413), then the next request on the same connection.
  const overLimit = `{"level":"info","message":"${"m".repeat(20000)}"}`;
  out.after["client-log over 16 KiB, then 404"] = await twice(`POST /api/client-log HTTP/1.1\r\n${H}${auth}Content-Type: application/json\r\nContent-Length: ${overLimit.length}\r\n\r\n${overLimit}`, `GET /api/nope HTTP/1.1\r\n${H}\r\n`);
  // Past the global 8 MiB BodyLimit: the rest is over 256 KiB.
  const huge = `{"email":"${"a".repeat((8 << 20) + 300000)}"}`;
  out.after["login over 8 MiB"] = await run(`POST /api/auth/login HTTP/1.1\r\n${H}Content-Type: application/json\r\nContent-Length: ${huge.length}\r\n\r\n${huge}`);
  // Two faults in one head: Go's check order decides the answer.
  out.after["no Host and a bad header name"] = await run(`GET /api/nope HTTP/1.1\r\nBad Name: x\r\n\r\n`);
  out.after["two Host and TE gzip"] = await run(`POST /api/nope HTTP/1.1\r\n${H}${H}Transfer-Encoding: gzip\r\n\r\n`);
  out.after["HTTP/2.0 without Host"] = await run(`GET /api/nope HTTP/2.0\r\n\r\n`);
  out.after["bad CL and bad header name"] = await run(`POST /api/nope HTTP/1.1\r\n${H}Content-Length: x\r\nBad Name: y\r\n\r\n`);
  // A pipelined second request in the same packet as the first.
  out.after["pipelined 404 then bad method"] = await run(`GET /api/nope HTTP/1.1\r\n${H}\r\nG(T /api/nope HTTP/1.1\r\n${H}\r\n`);
  out.after["POST, then CRLF and a GET"] = await run(`POST /api/nope HTTP/1.1\r\n${H}Content-Length: 2\r\n\r\nab\r\nGET /api/nope2 HTTP/1.1\r\n${H}\r\n`);
  out.after["unread body 300000"] = await run(`POST /api/nope HTTP/1.1\r\n${H}Content-Length: 300000\r\n\r\n${"x".repeat(300000)}`);
  out.after["unread body 1000"] = await twice(`POST /api/nope HTTP/1.1\r\n${H}Content-Length: 1000\r\n\r\n${"x".repeat(1000)}`, `GET /api/nope HTTP/1.1\r\n${H}\r\n`);
  out.after["authenticated 404"] = await run(`GET /api/users/me/nope HTTP/1.1\r\n${H}${auth}\r\n`);
  // A whole JSON value, then a body that never ends (Content-Length is 10
  // more): the handler's second Decode waits for io.EOF and gets the read
  // deadline's error instead, a 400 at 15 s. (The end of the head comes a
  // second late, so the answer is inside the write deadline; see
  // timeouts.mjs.) Without the second Decode it would be the 409 for the
  // wrong expected_user_id.
  {
    const json = `{"expected_user_id":"someone-else","password":"x","confirm":true}`;
    out.after["stalled body after a whole value (second Decode)"] = await run([`POST /api/users/me/disable HTTP/1.1\r\n${H}${auth}Content-Type: application/json\r\nContent-Length: ${json.length + 10}\r\n`, `\r\n${json}`], { gap: 1000, limit: 25000 });
  }

  // The same stall on the other handlers that read to io.EOF: a second
  // Decode, or ParseForm (email unsubscribe). Every value is one the handler
  // would act on or refuse with another answer, so a 400 "bad request" or
  // "invalid request body" comes from the failed read alone, and the rows
  // show that nothing was done.
  {
    const id = h.users.alice.id;
    const secret = Buffer.alloc(32, 7);
    // A user no gate has read yet: the auth cache keeps a user for 30 s.
    await h.register(["root"]);
    h.q(`UPDATE users SET is_platform_admin=1 WHERE username='root'`);
    h.q(`UPDATE users SET email_verified_at=1700000000 WHERE id='${id}'`);
    h.q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S','${id}')`);
    h.q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id}')`);
    h.q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default) VALUES ('r1','s1','all','#000000',0,2147483647,1)`);
    h.q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id}','r1','s1')`);
    h.q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0)`);
    h.q(`INSERT INTO messages(id,channel_id,user_id,content) VALUES ('m1','t1','${id}','hi')`);
    h.q(`INSERT INTO email_unsubscribe_tokens(token_hash,user_id,category,email_generation,issued_at,expires_at) SELECT '${createHash("sha256").update(secret).digest("hex")}',id,'tips',email_generation,extract(epoch from now())::bigint-10,extract(epoch from now())::bigint+86400 FROM users WHERE id='${id}'`);
    const ref = { source_kind: "channel", channel_id: "nowhere", message_id: "m1", revision: "original" };
    const day = (n) => new Date(Date.now() + n * 86_400_000).toISOString().replace(/\.\d+/, "");
    const cases = {
      "group create": ["POST", "/api/group-dms", { name: "stalled", user_ids: ["nobody"] }],
      preferences: ["PATCH", "/api/users/me/preferences", { expected_user_id: "someone-else", data: {} }],
      spam: ["POST", "/api/users/me/spam", { ...ref, reasons: ["credential-link"] }],
      manifest: ["PUT", "/api/bots/nobot/manifest", {}],
      "game identity": ["POST", "/api/bots/nobot/game-identity", {}],
      "bot create": ["POST", "/api/bots", { username: "stalledbot" }],
      "transfer request": ["POST", "/api/bots/nobot/transfer-requests", { recipient_username: "alice" }],
      "verify email": ["POST", "/api/auth/verify-email", { token: "x" }],
      campaign: ["POST", "/api/admin/email-campaigns", { category: "tips", subject: "s", body: "b", expires_at: day(2) }, "root"],
      "media label": ["PUT", "/api/users/me/media-label", { ...ref, fingerprint: "a".repeat(64), label: "sexual", expected_version: "" }],
      event: ["POST", "/api/servers/s1/events", { name: "Stalled", starts_at: day(2) }],
      unsubscribe: ["POST", "/api/email/unsubscribe", `token=${secret.toString("base64url")}`],
    };
    const stall = async ([method, path, value, user = "alice"]) => {
      const form = typeof value === "string";
      const body = form ? value : JSON.stringify(value);
      const type = form ? "application/x-www-form-urlencoded" : "application/json";
      const r = await run([`${method} ${path} HTTP/1.1\r\n${H}Authorization: Bearer ${h.users[user].token}\r\nContent-Type: ${type}\r\nContent-Length: ${body.length + 10}\r\n`, `\r\n${body}`], { gap: 1000, limit: 25000 });
      return { status: r.status, close: r.headers.includes("connection: close"), body: r.body, connection: r.connection };
    };
    const got = await Promise.all(Object.values(cases).map(stall));
    out.stalled = Object.fromEntries(Object.keys(cases).map((k, i) => [k, got[i]]));
    out.stalledRows = h.q(`SELECT (SELECT count(*) FROM group_dm_channels),(SELECT count(*) FROM spam_inbox),(SELECT count(*) FROM users WHERE is_bot=1),(SELECT count(*) FROM email_campaigns),(SELECT count(*) FROM server_events),(SELECT count(*) FROM email_unsubscribe_tokens WHERE used_at IS NOT NULL)`);
  }

  // ---- RequestLogger's access line ("http request"), one per request
  // that reaches the middleware. Its fields and their order, the level,
  // and whether the duration stayed under a second: the trickled body is
  // read by the server after the handler answered (finishRequest), which
  // is not part of the duration.
  await run(`GET /api/access-probe HTTP/1.1\r\n${H}\r\n`);
  await run(`HEAD /api/access-probe HTTP/1.1\r\n${H}\r\n`);
  await run(`GET /api/version HTTP/1.1\r\n${H}\r\n`);
  await run(`GET /api/users/me HTTP/1.1\r\n${H}${auth}X-Forwarded-For: 203.0.113.9\r\n\r\n`);
  await run(`GET /api/%61ccess-escaped/invite/secret HTTP/1.1\r\n${H}\r\n`);
  await run(`GET * HTTP/1.1\r\n${H}\r\n`);
  await run(`CONNECT * HTTP/1.1\r\n${H}X-Request-Id: no-path\r\n\r\n`);
  await run(`GET http://127.0.0.1:${port} HTTP/1.1\r\n${H}X-Request-Id: no-path\r\n\r\n`);
  await run([`POST /api/access-trickle HTTP/1.1\r\n${H}Content-Length: 200000\r\n\r\n`, ...Array(10).fill("x".repeat(20000))], { gap: 200 });
  await run([`POST /api/servers HTTP/1.1\r\n${H}Content-Type: application/json\r\nContent-Length: 200000\r\n\r\n`, ...Array(10).fill("x".repeat(20000))], { gap: 200 });
  // A streamed file: its bytes are counted, and none for a HEAD.
  await run(`GET /static/landing/blob.bin HTTP/1.1\r\n${H}\r\n`);
  await run(`HEAD /static/landing/blob.bin HTTP/1.1\r\n${H}\r\n`);
  await run(`GET /static/landing/blob.bin HTTP/1.1\r\n${H}Range: bytes=10-99\r\n\r\n`);
  // Text that slog quotes.
  await run(`GET /api/access-quoted/%22a%20b%5C%C3%BC%01%E2%80%8B HTTP/1.1\r\n${H}\r\n`);
  // A client that leaves while the session gate's query waits for a lock:
  // Go's query is cancelled, nothing is written, and the line says 499.
  {
    const db = h.q("SELECT current_database()");
    const psql = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At"], { stdio: ["pipe", "pipe", "inherit"] });
    const ended = new Promise((r) => psql.on("close", r));
    const locked = new Promise((r) => psql.stdout.on("data", (d) => String(d).includes("locked") && r()));
    psql.stdin.end("BEGIN; LOCK TABLE auth_sessions IN ACCESS EXCLUSIVE MODE; SELECT 'locked'; SELECT pg_sleep(4); COMMIT;\n");
    await locked;
    const sock = net.connect(Number(port), "127.0.0.1");
    sock.on("error", () => {});
    sock.write(`GET /api/bots HTTP/1.1\r\n${H}${auth}X-Request-Id: gone\r\n\r\n`);
    await sleep(700);
    sock.destroy();
    await ended;
  }
  await sleep(500);
  // strconv.Quote's form is JSON's but for \x01 and the like: those stay as
  // written.
  const unquote = (v) => { try { return v.startsWith('"') ? JSON.parse(v) : v; } catch { return v; } };
  // slog's JSON or text form, as a list of [key, value].
  const fields = (line) => {
    const t = line.trim();
    if (t.startsWith("{")) return Object.entries(JSON.parse(t)).map(([k, v]) => [k, String(v)]);
    const out = [];
    const re = /([A-Za-z_]+)=("(?:[^"\\]|\\.)*"|\S*)/g;
    let m;
    while ((m = re.exec(t))) out.push([m[1], unquote(m[2])]);
    return out;
  };
  const wanted = new Set(["/api/access-probe", "/api/version", "/api/users/me", "/api/access-escaped/invite/{code}", "*", "/api/access-trickle", "/api/servers", "/static/landing/blob.bin", "/api/bots"]);
  out.access = h.log().split(/\r?\n/).filter((l) => l.includes("http request")).map(fields)
    .filter((f) => f.some(([k, v]) => k === "msg" && v === "http request") && f.some(([k, v]) => k === "path" && (wanted.has(v) || f.some(([, id]) => id === "no-path") || v.includes("/api/access-quoted"))))
    .map((f) => f.map(([k, v]) => {
      if (k === "time") return "time";
      if (k === "duration_ms") return `duration_ms ${Number(v) < 1000 ? "under 1 s" : "1 s or more"}`;
      // The user's JSON carries timestamps of varying length.
      if (k === "bytes" && f.some(([k2, v2]) => k2 === "path" && v2 === "/api/users/me")) return "bytes";
      return `${k}=${v.replace(UUID, "uuid")}`;
    }).join(" "));
} catch (e) {
  out.error = String(e?.stack ?? e);
}
h.done(out);
