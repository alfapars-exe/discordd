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
  sock.on("error", (e) => finish(`error ${e.code}`));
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

const out = {};
try {
  await h.register(["alice"]);
  const auth = `Authorization: Bearer ${h.users.alice.token}\r\n`;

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
    ["header of 8000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(8000)}\r\n\r\n`],
    ["header of 500000 bytes", `GET /api/nope HTTP/1.1\r\n${H}X-Big: ${"b".repeat(500000)}\r\n\r\n`],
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
  ]) out.targets[name] = await run(raw);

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
  await run([`POST /api/access-trickle HTTP/1.1\r\n${H}Content-Length: 200000\r\n\r\n`, ...Array(10).fill("x".repeat(20000))], { gap: 200 });
  await run([`POST /api/servers HTTP/1.1\r\n${H}Content-Type: application/json\r\nContent-Length: 200000\r\n\r\n`, ...Array(10).fill("x".repeat(20000))], { gap: 200 });
  await sleep(500);
  // slog's JSON or text form, as a list of [key, value].
  const fields = (line) => {
    const t = line.trim();
    if (t.startsWith("{")) return Object.entries(JSON.parse(t)).map(([k, v]) => [k, String(v)]);
    const out = [];
    const re = /([A-Za-z_]+)=("(?:[^"\\]|\\.)*"|\S*)/g;
    let m;
    while ((m = re.exec(t))) out.push([m[1], m[2].startsWith('"') ? JSON.parse(m[2]) : m[2]]);
    return out;
  };
  const wanted = new Set(["/api/access-probe", "/api/version", "/api/users/me", "/api/access-escaped/invite/{code}", "*", "/api/access-trickle", "/api/servers"]);
  out.access = h.log().split(/\r?\n/).filter((l) => l.includes("http request")).map(fields)
    .filter((f) => f.some(([k, v]) => k === "msg" && v === "http request") && f.some(([k, v]) => k === "path" && wanted.has(v)))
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
