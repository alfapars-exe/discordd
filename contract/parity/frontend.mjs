// What the server answers outside /api/ and /static/ (main.go finalHandler):
// the embedded web client (serveFrontend: http.FileServer over the client
// build, the cache headers, the SPA fallback, the refusal of unsafe paths),
// the invite page for crawlers (serveInviteOG), and the /debug/ pprof routes
// with HICHAT_PPROF unset and set.
//
// Usage: node contract/parity/frontend.mjs <server-exe> <port> [big|small|none] [embedded]
//
//   big, small  the server has the client build of frontend-fixture.mjs.
//               Go embeds its client at compile time, so the Go binary must
//               have been built with that fixture in server/static/dist
//               (the commands are in frontend-fixture.mjs); the Rust server
//               gets the same files through HICHAT_FRONTEND_DIR, which this
//               script sets (Go ignores it). The script checks
//               /fixture-id.txt and stops when the build is not the fixture.
//   none        no client build: the plain Go binary, and the Rust server
//               without HICHAT_FRONTEND_DIR. Every request below then goes
//               to the API mux.
//   embedded    (after big or small) HICHAT_FRONTEND_DIR is not set: the
//               server has to carry the fixture in its binary. For a Rust
//               server built with HICHAT_EMBED_FRONTEND_DIR naming the
//               fixture directory; its output must equal the directory run.
//
// Requests go out over a raw socket, so the request line is sent exactly as
// written and the answer's framing shows: Content-Length against the bytes
// received, Transfer-Encoding with each chunk's size, and a HEAD's headers.
// Header names are compared in lower case (Go sends canonical case, hyper
// lower case) and Date is left out. What differs, all of it in
// crates/server/parity-notes/w8-frontend.md:
//   - `pprofAdmin`: Go runtime profiles (by design);
//   - the 400 for a malformed path escape, in `paths`: Go writes it raw, to
//     the close; hyper adds a Content-Length;
//   - `notMatched`: two answers hyper gives itself;
//   - `muxTargets`: request targets that web.rs decides (not this area).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import net from "node:net";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { open } from "./harness.mjs";
import { write as writeFixture } from "./frontend-fixture.mjs";

const [exe, port, mode = "big", source = "directory"] = process.argv.slice(2);
if (!["big", "small", "none"].includes(mode)) throw new Error("mode: big | small | none");
if (!["directory", "embedded"].includes(source) || (source === "embedded" && mode === "none")) throw new Error("source: embedded, after big or small");
const h = await open(exe, port);
const { q, users } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// The app_logs writer batches for up to a second: rows of the requests so
// far are in the table once this has passed.
const logsWritten = () => sleep(2500);
const now = () => q("SELECT now()");
const logRows = (since) => q(`SELECT level, category, message, COALESCE(substring(metadata from '"event_code":"([^"]*)"'), '-'),
  COALESCE(substring(metadata from '"status":"?([0-9]*)'), '-'), COALESCE(substring(metadata from '"path":"([^"]*)"'), '-')
  FROM app_logs WHERE created_at > '${since}'::timestamptz ORDER BY created_at, message`);

let fixtureDir = null;
// An empty value is "not set" for the Rust server; the script's own
// environment must not name a directory for the embedded run.
const frontendEnv = { HICHAT_FRONTEND_DIR: "" };
if (mode !== "none" && source === "directory") {
  fixtureDir = mkdtempSync(join(tmpdir(), "hichat-frontend-"));
  writeFixture(fixtureDir, mode);
  frontendEnv.HICHAT_FRONTEND_DIR = fixtureDir;
  process.on("exit", () => rmSync(fixtureDir, { recursive: true, force: true }));
}

// One request on its own connection. The answer is read as HTTP/1.1 frames
// it: to the Content-Length, to the last chunk, or to the close. The
// connection is kept alive from this side, so a `Connection: close` in the
// answer is the server's own decision.
// `raw` is written after the head as it is (a chunked body).
const send = (method, target, headers = {}, body, raw) => new Promise((resolve) => {
  const sock = net.connect(Number(port), "127.0.0.1");
  let buf = Buffer.alloc(0);
  let done = false;
  const finish = (closed) => {
    if (done) return;
    const r = parse(buf, method, closed);
    if (!r) return;
    done = true;
    sock.destroy();
    resolve(r);
  };
  sock.on("data", (c) => { buf = Buffer.concat([buf, c]); finish(false); });
  sock.on("close", () => finish(true));
  sock.on("error", (e) => {
    // No local port was free: nothing reached the server, ask again.
    if (e.code === "EADDRINUSE" && e.syscall === "connect" && !done) {
      done = true;
      sock.destroy();
      setTimeout(() => resolve(send(method, target, headers, body, raw)), 200);
      return;
    }
    finish(true);
  });
  // A body without framing on a connection the server keeps open.
  sock.setTimeout(10000, () => { buf = Buffer.concat([buf, Buffer.from(" [no close within 10 s]")]); finish(true); });
  let head = `${method} ${target} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\n`;
  for (const [k, v] of Object.entries(headers)) for (const x of [].concat(v)) head += `${k}: ${x}\r\n`;
  const payload = body === undefined ? Buffer.alloc(0) : Buffer.from(body);
  if (body !== undefined) head += `Content-Length: ${payload.length}\r\n`;
  sock.write(Buffer.concat([Buffer.from(`${head}\r\n`, "latin1"), payload, Buffer.from(raw ?? "", "latin1")]));
});

// The answer in `buf`, or null while it is incomplete and the connection
// is still open.
const parse = (buf, method, closed) => {
  const split = buf.indexOf("\r\n\r\n");
  if (split < 0) return closed ? { status: `no answer (${buf.length} bytes)`, headers: {}, body: Buffer.alloc(0), chunks: null } : null;
  const lines = buf.subarray(0, split).toString("latin1").split("\r\n");
  const headers = {};
  for (const line of lines.slice(1)) {
    const i = line.indexOf(":");
    const k = line.slice(0, i).toLowerCase();
    const v = line.slice(i + 1).trim();
    headers[k] = k in headers ? [].concat(headers[k], v) : v;
  }
  const code = Number(lines[0].split(" ")[1]);
  if (code === 100) return parse(buf.subarray(split + 4), method, closed);
  const rest = buf.subarray(split + 4);
  const out = (body, chunks = null, note = null) => ({ status: note ? `${lines[0]} [${note}]` : lines[0], headers, body, chunks });
  if (method === "HEAD" || code === 204 || code === 304) return out(Buffer.alloc(0));
  if (headers["transfer-encoding"] === "chunked") {
    const chunks = [];
    const parts = [];
    let at = 0;
    for (;;) {
      const eol = rest.indexOf("\r\n", at);
      if (eol < 0) break;
      const n = parseInt(rest.subarray(at, eol).toString("latin1"), 16);
      if (Number.isNaN(n)) return out(Buffer.concat(parts), chunks, "bad chunk size");
      if (n === 0) return out(Buffer.concat(parts), chunks);
      if (rest.length < eol + 2 + n + 2) break;
      chunks.push(n);
      parts.push(rest.subarray(eol + 2, eol + 2 + n));
      at = eol + 2 + n + 2;
    }
    return closed ? out(Buffer.concat(parts), chunks, "closed inside the chunked body") : null;
  }
  if ("content-length" in headers) {
    const n = Number(headers["content-length"]);
    if (rest.length >= n) return out(rest.subarray(0, n));
    return closed ? out(rest, null, `closed after ${rest.length} of ${n} bytes`) : null;
  }
  // No framing: the body runs to the close.
  return closed ? out(rest, null, "body to close") : null;
};

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const sha = (b) => createHash("sha256").update(b).digest("hex").slice(0, 16);
let csp = null;
const show = (r, full = false) => {
  const hs = {};
  let boundary = null;
  for (const k of Object.keys(r.headers).sort()) {
    let v = r.headers[k];
    if (k === "date") continue;
    if (k === "x-request-id" && UUID.test(v)) v = "uuid";
    if (k === "content-type" && typeof v === "string" && v.startsWith("multipart/byteranges; boundary=")) {
      boundary = v.slice(31);
      v = `multipart/byteranges; boundary=B (${boundary.length} chars)`;
    }
    // The policy is long and the same on every answer: shown once in full.
    if (k === "content-security-policy" && v !== "sandbox") {
      if (csp === null) csp = v;
      v = v === csp ? "app csp" : v;
    }
    hs[k] = v;
  }
  let body = r.body;
  if (boundary) body = Buffer.from(body.toString("latin1").split(boundary).join("B"), "latin1");
  let shown;
  if (body.length <= (full ? 6000 : 500)) shown = body.toString("utf8");
  else {
    shown = `${body.length} bytes sha256 ${sha(body)}`;
    if (boundary) shown += " " + JSON.stringify(body.toString("latin1").match(/--B[^\n]*\r\n(?:[^\r]+\r\n)*\r\n/g));
  }
  const out = [r.status, hs, shown];
  if (r.chunks) out.push({ chunks: r.chunks });
  return out;
};
const get = async (target, headers = {}, method = "GET", body) => show(await send(method, target, headers, body));
const getFull = async (target, headers = {}, method = "GET") => show(await send(method, target, headers), true);

const BROWSER = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
// `source` is not printed: the embedded run has to equal the directory run.
const out = { mode };
try {
  await h.register(["owner", "root", "plain"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at,icon_url) VALUES
     ('s1','Main <b>"Srv"</b> & O''Reilly','${id("owner")}',${T},'/api/uploads/icon "a"&b.png'),
     ('s2','Plain','${id("owner")}',${T},NULL),
     ('s3','Empty icon','${id("owner")}',${T},''),
     ('s4','${"\"''<&>".repeat(20)}','${id("owner")}',${T},'/api/uploads/${"i\"".repeat(120)}.png'),
     ('s5','T\u00fcrk\u00e7e \u{1F600} sunucu','${id("owner")}',${T},'https://cdn.example.invalid/x.png')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("root")}'),('s1','${id("plain")}'),('s2','${id("owner")}')`);
  q(`INSERT INTO invites(code,server_id,created_by,max_uses,uses,expires_at,created_at) VALUES
     ('00000000000000a1','s1','${id("owner")}',0,0,NULL,${T}),
     ('00000000000000a2','s2','${id("owner")}',0,0,NULL,${T}),
     ('00000000000000a3','s3','${id("owner")}',0,0,NULL,${T}),
     ('00000000000000a4','s4','${id("owner")}',0,0,NULL,${T}),
     ('00000000000000a5','s5','${id("owner")}',0,0,NULL,${T}),
     ('00000000000000e1','s1','${id("owner")}',0,0,TIMESTAMPTZ '2001-01-01 00:00:00+00',${T}),
     ('00000000000000e2','s1','${id("owner")}',2,2,NULL,${T}),
     ('00000000000000f1','ghost','${id("owner")}',0,0,NULL,${T}),
     ('ABCDEF0123456789','s1','${id("owner")}',0,0,NULL,${T}),
     ('short','s1','${id("owner")}',0,0,NULL,${T})`);

  await h.restart(frontendEnv);
  if (mode !== "none") {
    const idFile = await send("GET", "/fixture-id.txt");
    const want = `hichat-frontend-fixture v1 ${mode}\n`;
    if (idFile.body.toString("utf8") !== want) {
      throw new Error(`this server does not serve the "${mode}" fixture (see frontend-fixture.mjs): /fixture-id.txt answered ${idFile.status}`);
    }
  }

  // ---- the client's own files and directories
  const paths = [
    "/", "/?x=1&y=%20", "/index.html", "/index.html?a=b&c=d", "/index.html/", "/fixture-id.txt", "/robots.txt", "/hlogo.png", "/empty.txt",
    "/assets/index-abc123.js", "/assets/index-abc123.css", "/assets/app.wasm", "/assets/noext", "/assets/plain-noext",
    "/assets/nested/deep.js", "/assets/UPPER.JS", "/assets/upper.js", "/assets/index-abc123.js/", "/assets/index-abc123.js?v=1",
    "/locales/en.json", "/locales/t%C3%BCrk%C3%A7e.json", "/locales/T%C3%9CRK%C3%87E.json", "/fonts/a.woff2",
    "/.well-known/security.txt", "/.hidden", "/_under.txt", "/upper/CASE.txt", "/upper/case.txt", "/UPPER/CASE.txt",
    "/names/a%20b%23c%2525d&e.txt", "/names/a%20b%23c%25d&e.txt", "/names/plus+eq=at@.txt", "/names/(paren)%20[bracket]%20{brace}.txt",
    "/names/%28paren%29%20%5Bbracket%5D%20%7Bbrace%7D.txt", "/names/dot.tar.gz",
    "/sub", "/sub/", "/sub?q=1", "/sub/?q=1", "/sub/index.html", "/sub/index.html?q=1", "/sub/page.html", "/sub/page.html/", "/sub/page.html/?q=1",
    "/assets", "/assets/", "/assets?x", "/assets/nested", "/assets/nested/", "/dironly", "/dironly/", "/dironly/inner/", "/names/", "/upper/",
    "/.well-known", "/.well-known/", "/locales/", "/fonts/", "/debug/", "/debug/info.txt", "/debug/nope", "/debug/pprof/", "/debug/pprof/heap",
    "/invite/static.txt", "/invite/", "/apix/not-api.txt",
    // what go:embed leaves out of the binary
    "/.svn/entries", "/.svn/", "/.hg/store", "/module/inside.txt", "/module/go.mod", "/module/", "/bad;dir/inside.txt", "/bad;dir/",
    "/emptydir", "/emptydir/", "/emptytree/inner/", "/emptytree/",
    // client navigation: the SPA fallback
    "/login", "/channels/s1/c1", "/channels/s1/c1/", "/channels/s1/c1?tab=1", "/settings/profile.html", "/x.js", "/favicon.ico", "/assetsx", "/assets.js",
    "/invite/00000000000000a1", "/invite/nope", "/api", "/static", "/wsx", "/index.htm", "/index.html.bak", "/.", "/./", "/..", "/...", "/.../x",
    // missing bundles fail as resources
    "/assets/missing.js", "/assets/missing.css?version=old", "/assets/nested/missing", "/assets/nested/deep.js/x", "/assets/index-abc123.js/x",
    // unsafe paths
    "/../private", "/assets/../../private", "/assets/../index.html", "/%2e%2e/private", "/assets/%2e%2e/", "/assets/%5c..%5cprivate", "/assets\\index-abc123.js",
    "//private", "//", "///", "/assets//index-abc123.js", "/assets/./index-abc123.js", "/./index.html", "/a//b", "/assets/bad%00.js", "/%00", "/index.html%00",
    "/%2F", "/assets%2Findex-abc123.js", "/assets%2f%2e%2e%2findex.html", "/%2findex.html", "/index.html%2F", "/robots.txt%2f",
    "/%ff", "/assets/%ff%fe.js", "/%c3%28", "/%20", "/robots.txt%20", "/%20robots.txt",
    // names Windows reserves (filepath.IsLocal)
    "/NUL", "/nul.txt", "/CON", "/assets/con", "/assets/COM1.js", "/com1/x", "/LPT9", "/aux.h", "/prn", "/CONIN$", "/conout$", "/nul%20", "/COM0", "/console",
    "/C:/Windows/win.ini", "/c:", "/a:b", "/assets/a:b.js", "/x:/y",
    // malformed escapes
    "/%zz", "/%", "/%a", "/assets/%zz.js", "/ok%2", "/api/%zz", "/api/health%", "/static/%4", "/robots.txt?q=%zz", "/login?%", "/api/nope?x=%zz",
    // API and static paths keep going to the mux
    "/api/health", "/api/nope", "/api/", "/static/", "/static/landing/nope.txt", "/static/nope", "/ws", "/%61pi/nope", "/api%2Fnope", "/%2Fapi/nope",
    "/api/../index.html", "/static/../robots.txt", "/debug/../api/nope", "/x/../api/nope",
  ];
  out.paths = {};
  for (const p of paths) {
    const r = await send("GET", p);
    // The health and version bodies carry times and a start id.
    out.paths[p] = p === "/api/health" ? [r.status, r.headers["content-type"], r.headers["vary"] ?? null] : show(r);
  }
  out.csp = csp;
  // The index document in full: `"./` rewritten for the fallback, kept for "/".
  out.indexAtRoot = await getFull("/");
  out.indexFallback = await getFull("/channels/x");
  out.subIndex = await getFull("/sub/");
  out.listings = {};
  for (const p of ["/assets/", "/names/", "/dironly/", "/.well-known/", "/debug/"]) out.listings[p] = await getFull(p);

  // ---- HEAD and the other methods (http.FileServer does not look at the method)
  out.methods = {};
  const methodTargets = ["/", "/index.html", "/robots.txt", "/assets/index-abc123.js", "/assets/", "/assets", "/sub/", "/login", "/assets/missing.js",
    "/../private", "/empty.txt", "/names/", "/invite/00000000000000a1", "/api/nope", "/debug/pprof/"];
  for (const m of ["HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "FOO"]) {
    for (const p of methodTargets) out.methods[`${m} ${p}`] = await get(p, {}, m);
  }
  out.methods["POST / with a body"] = await get("/", { "Content-Type": "application/json" }, "POST", "{\"a\":1}");
  out.methods["POST /login with a body"] = await get("/login", { "Content-Type": "text/plain" }, "POST", "x".repeat(5000));
  out.methods["POST /robots.txt with a large body"] = await get("/robots.txt", {}, "POST", "y".repeat(300000));
  out.methods["POST /assets/missing.js with a large body"] = await get("/assets/missing.js", {}, "POST", "y".repeat(300000));
  out.methods["POST /login Expect"] = await get("/login", { Expect: "100-continue" }, "POST", "z");

  // ---- CORS applies to the API only
  out.cors = {};
  const ORIGIN = { Origin: "http://localhost" };
  const PREFLIGHT = { ...ORIGIN, "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type" };
  for (const p of ["/", "/robots.txt", "/assets/index-abc123.css", "/login", "/assets/missing.js", "/api/nope", "/static/landing/nope"]) {
    out.cors[`GET ${p}`] = await get(p, ORIGIN);
    out.cors[`OPTIONS ${p}`] = await get(p, PREFLIGHT, "OPTIONS");
  }
  out.cors["GET / foreign origin"] = await get("/", { Origin: "https://evil.example.invalid" });
  out.requestId = {
    kept: await get("/robots.txt", { "X-Request-Id": "abc-123_x.y:z" }),
    fallback: await get("/login", { "X-Request-Id": "trace-1" }),
    refused: await get("/robots.txt", { "X-Request-Id": "bad id" }),
    missingAsset: await get("/assets/missing.js", { "X-Request-Id": "trace-2" }),
  };

  // ---- request targets that are not a path
  // `OPTIONS *` is answered by net/http itself (globalOptionsHandler):
  // no middleware, so no security headers and no request id, with or
  // without a client. It reads up to 4 KiB of a body and closes on more.
  const P = `127.0.0.1:${port}`;
  const name = (m, t, hd, note) => `${m} ${t.replace(P, "HOST")}${Object.keys(hd).length ? ` ${JSON.stringify(Object.keys(hd))}` : ""}${note ? ` ${note}` : ""}`;
  const chunkedBody = (n) => `${n.toString(16)}\r\n${"x".repeat(n)}\r\n0\r\n\r\n`;
  out.targets = {};
  for (const [hd, body, raw, note] of [[{}], [{ Origin: "http://localhost", "Access-Control-Request-Method": "POST" }], [{ "X-Request-Id": "trace-9" }],
    [{ "User-Agent": "Googlebot" }], [{ Connection: "close" }], [{}, "hello", undefined, "body 5"], [{}, "x".repeat(4096), undefined, "body 4096"],
    [{}, "x".repeat(4097), undefined, "body 4097"], [{}, "x".repeat(300000), undefined, "body 300000"],
    [{ "Transfer-Encoding": "chunked" }, undefined, chunkedBody(5), "chunked body 5"], [{ "Transfer-Encoding": "chunked" }, undefined, chunkedBody(4096), "chunked body 4096"]]) {
    out.targets[name("OPTIONS", "*", hd, note)] = show(await send("OPTIONS", "*", hd, body, raw));
  }
  // Not that handler: another method, or a path that only looks like it.
  for (const [m, t] of [["OPTIONS", "/*"], ["OPTIONS", "/"], ["OPTIONS", "/%2A"]]) out.targets[name(m, t, {})] = await get(t, {}, m);
  if (mode !== "none") {
    // With a client `*` is client navigation for the other methods, and an
    // absolute-form target is its path (none at all is the root).
    for (const [m, t, hd] of [["GET", "*", {}], ["HEAD", "*", {}], ["POST", "*", {}], ["DELETE", "*", {}],
      ["GET", `http://${P}`, {}], ["HEAD", `http://${P}`, {}], ["GET", `http://${P}?x=1`, {}], ["GET", `http://${P}/`, {}], ["GET", `http://${P}/robots.txt`, {}],
      ["GET", `http://${P}/sub`, {}], ["GET", `http://${P}/login`, {}], ["GET", `http://other.example.invalid/robots.txt`, {}]]) {
      out.targets[name(m, t, hd)] = await get(t, hd, m);
    }
    // CONNECT: serveFrontend does not look at the method. An
    // authority-form target has an empty path, which is index.html. net/http
    // then frames the answer its own way: a 2xx is a tunnel (no length, the
    // bytes after the head, then the close), anything else closes the
    // connection and says so.
    for (const [t, hd] of [[P, {}], ["example.invalid:443", {}], [P, { Origin: "http://localhost" }], [P, { Range: "bytes=0-9" }], [P, { "If-None-Match": "*" }],
      ["/", {}], ["/robots.txt", {}], ["/empty.txt", {}], ["/assets/index-abc123.js", {}], ["/assets/index-abc123.js", { Range: "bytes=100-199" }],
      ["/assets/index-abc123.js", { Range: "bytes=999999-" }], ["/login", {}], ["/names/", {}], ["/sub", {}], ["/index.html", {}], ["/assets/missing.js", {}],
      ["/../private", {}], ["/invite/00000000000000a1", { "User-Agent": "Discordbot/2.0" }], ["/invite/00000000000000bb", { "User-Agent": "Discordbot/2.0" }]]) {
      out.targets[name("CONNECT", t, hd)] = await get(t, hd, "CONNECT");
    }
  }

  // Answers hyper gives before the server sees the request; see the note.
  out.notMatched = {
    // net/http's 400 has the text "400 Bad Request"; hyper's has no body.
    "OPTIONS *?x=1": await get("*?x=1", {}, "OPTIONS"),
    // Above 4 KiB Go stops reading and closes. With a declared length the
    // Rust server does too (above); a chunked body's length is not known
    // before it is read, so it is read and the connection kept.
    "OPTIONS * chunked body 5000": show(await send("OPTIONS", "*", { "Transfer-Encoding": "chunked" }, undefined, chunkedBody(5000))),
  };

  // Targets the API mux and the layers in front of it decide (web.rs, not
  // this area). The lines that differ are listed in the note under "For
  // web.rs"; they are here so that the change there can be checked.
  out.muxTargets = {};
  for (const [m, t, hd] of [["GET", "/%77s", {}], ["GET", "/%77s", { Origin: "http://localhost" }], ["GET", "/ws", { Origin: "http://localhost" }],
    ["GET", "/api/internal/music-worker/control", {}], ["GET", "/api/internal/music-worker/%6Aob", { Origin: "http://localhost" }],
    ["CONNECT", "/api/health", {}], ["CONNECT", "/api/nope", {}], ["GET", `http://${P}/api/nope`, {}],
    ...(mode === "none" ? [["GET", "*", {}], ["HEAD", "*", {}], ["CONNECT", P, {}], ["CONNECT", "/", {}], ["GET", `http://${P}`, {}], ["GET", `http://${P}?x=1`, {}]] : [])]) {
    out.muxTargets[name(m, t, hd)] = await get(t, hd, m);
  }

  // ---- conditional and range requests (embedded files have no modification time)
  const LM = "Sun, 21 Dec 2025 10:00:00 GMT";
  const cases = (size) => ({
    get: [{}],
    head: [{}, "HEAD"],
    first10: [{ Range: "bytes=0-9" }],
    suffix5: [{ Range: "bytes=-5" }],
    from5: [{ Range: "bytes=5-" }],
    across: [{ Range: "bytes=65530-65545" }],
    late: [{ Range: `bytes=${Math.max(0, size - 70000)}-${size - 1}` }],
    multi: [{ Range: "bytes=0-9,20-29,-5" }],
    multiBig: [{ Range: "bytes=0-99999,131000-140000" }],
    multiHead: [{ Range: "bytes=0-9,20-29" }, "HEAD"],
    multiOverlap: [{ Range: "bytes=0-9, 5-14" }],
    multiTooBig: [{ Range: `bytes=0-${size - 1},0-${size - 1}` }],
    suffixZero: [{ Range: "bytes=-0" }],
    suffixHuge: [{ Range: `bytes=-${size + 10}` }],
    endPast: [{ Range: `bytes=${Math.max(0, size - 3)}-${size + 100}` }],
    unsatisfiable: [{ Range: `bytes=${size}-` }],
    unsatisfiableHead: [{ Range: `bytes=${size}-` }, "HEAD"],
    unsatisfiableMulti: [{ Range: `bytes=${size}-,${size + 5}-${size + 9}` }],
    invalid: [{ Range: "bytes=9-3" }],
    invalidUnit: [{ Range: "items=0-9" }],
    invalidNum: [{ Range: "bytes=a-b" }],
    rangeHead: [{ Range: "bytes=0-9" }, "HEAD"],
    rangePost: [{ Range: "bytes=0-9" }, "POST"],
    ifRangeDate: [{ Range: "bytes=0-9", "If-Range": LM }],
    ifRangeEtag: [{ Range: "bytes=0-9", "If-Range": "\"abc\"" }],
    ifRangeWeak: [{ Range: "bytes=0-9", "If-Range": "W/\"abc\"" }],
    ifRangeBad: [{ Range: "bytes=0-9", "If-Range": "garbage" }],
    inmStar: [{ "If-None-Match": "*" }],
    inmStarHead: [{ "If-None-Match": "*" }, "HEAD"],
    inmStarPost: [{ "If-None-Match": "*" }, "POST"],
    inmTag: [{ "If-None-Match": "\"abc\"", "If-Modified-Since": LM }],
    inmList: [{ "If-None-Match": "\"a\", W/\"b\"" }],
    inmBad: [{ "If-None-Match": "nonsense" }],
    imsSame: [{ "If-Modified-Since": LM }],
    imsFuture: [{ "If-Modified-Since": "Fri, 01 Jan 2100 00:00:00 GMT" }],
    imsEpoch: [{ "If-Modified-Since": "Thu, 01 Jan 1970 00:00:00 GMT" }],
    imsHead: [{ "If-Modified-Since": "Fri, 01 Jan 2100 00:00:00 GMT" }, "HEAD"],
    imsWithRange: [{ "If-Modified-Since": LM, Range: "bytes=0-9" }],
    iusOld: [{ "If-Unmodified-Since": "Thu, 01 Jan 1970 00:00:01 GMT" }],
    iusFuture: [{ "If-Unmodified-Since": "Fri, 01 Jan 2100 00:00:00 GMT" }],
    imStar: [{ "If-Match": "*" }],
    imTag: [{ "If-Match": "\"abc\"" }],
    imTagHead: [{ "If-Match": "\"abc\"" }, "HEAD"],
    imTagPost: [{ "If-Match": "\"abc\"" }, "POST"],
    acceptGzip: [{ "Accept-Encoding": "gzip, br, zstd" }],
  });
  out.conditional = {};
  const targets = { "/assets/index-abc123.js": 150000, "/assets/app.wasm": 70000, "/assets/noext": 600, "/": mode === "small" ? 400 : 2800,
    "/sub/": 58, "/empty.txt": 0, "/robots.txt": 30, "/assets/": 0, "/login": 0, "/assets/missing.js": 0 };
  for (const [target, size] of Object.entries(targets)) {
    out.conditional[target] = {};
    for (const [name, [headers, method]] of Object.entries(cases(size))) out.conditional[target][name] = await get(target, headers, method ?? "GET");
  }

  // ---- the invite page for crawlers (APP_URL is "http://localhost:3030/" here)
  const crawlers = ["WhatsApp/2.23.20.0", "TelegramBot (like TwitterBot)", "Twitterbot/1.0", "facebookexternalhit/1.1 (+http://www.facebook.com/externalhit_uatext.php)",
    "Facebot", "LinkedInBot/1.0 (compatible; Mozilla/5.0)", "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)", "Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com)",
    "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "Mozilla/5.0 (compatible; bingbot/2.0)", "WHATSAPP", "xXgOoGlEbOtXx"];
  const notCrawlers = [BROWSER, "", "curl/8.5.0", "Applebot/0.1", "DuckDuckBot/1.1", "whats app", "bing bot"];
  const invitePaths = ["/invite/00000000000000a1", "/invite/00000000000000a2", "/invite/00000000000000a3", "/invite/00000000000000a4", "/invite/00000000000000a5",
    "/invite/00000000000000e1", "/invite/00000000000000e2", "/invite/00000000000000f1", "/invite/00000000000000bb", "/invite/ABCDEF0123456789", "/invite/short",
    "/invite/00000000000000a1/", "/invite/00000000000000a1?utm=1&x=%22", "/invite/%30%30000000000000a1", "/invite/00000000000000a1%2F", "/invite/00000000000000a", "/invite/00000000000000a1b",
    "/invite", "/invite/", "/invite/static.txt", "/invites/00000000000000a1", "/x/invite/00000000000000a1", "//invite/00000000000000a1", "/INVITE/00000000000000a1",
    "/invite/00000000000000a1%00", "/invite/00000000000000g1", "/robots.txt", "/", "/assets/missing.js", "/api/invites/00000000000000a1/preview"];
  const inviteRun = async () => {
    const res = { byAgent: {}, byPath: {}, methods: {} };
    for (const ua of [...crawlers, ...notCrawlers]) res.byAgent[ua] = await getFull("/invite/00000000000000a1", { "User-Agent": ua });
    res.byAgent["none"] = await getFull("/invite/00000000000000a1");
    res.byAgent["two headers, crawler second"] = await getFull("/invite/00000000000000a1", { "User-Agent": [BROWSER, "Googlebot"] });
    res.byAgent["two headers, crawler first"] = await getFull("/invite/00000000000000a1", { "User-Agent": ["Googlebot", BROWSER] });
    for (const p of invitePaths) res.byPath[p] = await getFull(p, { "User-Agent": "Discordbot/2.0" });
    for (const m of ["HEAD", "POST", "PUT", "DELETE", "OPTIONS"]) {
      for (const p of ["/invite/00000000000000a1", "/invite/00000000000000a4", "/invite/00000000000000bb"]) {
        res.methods[`${m} ${p}`] = await getFull(p, { "User-Agent": "Twitterbot/1.0" }, m);
      }
    }
    res.methods["GET with Origin"] = await getFull("/invite/00000000000000a2", { "User-Agent": "Twitterbot/1.0", Origin: "http://localhost" });
    res.methods["GET with If-None-Match and Range"] = await getFull("/invite/00000000000000a2", { "User-Agent": "Twitterbot/1.0", "If-None-Match": "*", Range: "bytes=0-9" });
    return res;
  };
  const inviteStart = now();
  out.invite = await inviteRun();
  // No row is written and nothing is logged for a crawler's lookup: every
  // app_logs row of this stretch, once the writer has flushed.
  out.inviteRows = q(`SELECT code, uses FROM invites ORDER BY code`);
  await logsWritten();
  out.inviteLogs = logRows(inviteStart);

  // A lookup that fails on the database: serveInviteOG drops GetPreview's
  // error, so the crawler gets the fixed page, nothing is printed and
  // nothing is recorded. The public preview route reports the same failure
  // (500 and a "server error" row), which shows the database did fail.
  {
    const res = {};
    const logged = h.log().length;
    const start = now();
    q(`ALTER TABLE server_members RENAME TO server_members_away`);
    try {
      for (const m of ["GET", "HEAD", "POST"]) res[`${m} crawler`] = await getFull("/invite/00000000000000a1", { "User-Agent": "Discordbot/2.0" }, m);
      res["GET browser"] = (await send("GET", "/invite/00000000000000a1", { "User-Agent": BROWSER })).status;
      await logsWritten();
      // Lines of any level above INFO, in either server's format.
      res.errorLines = h.log().slice(logged).split("\n").filter((l) => /ERROR|WARN/.test(l)).length;
      res.logRows = logRows(start);
      const api = now();
      res["GET /api/invites/{code}/preview"] = (await send("GET", "/api/invites/00000000000000a1/preview")).status;
      await logsWritten();
      res.apiLogRows = logRows(api);
    } finally {
      q(`ALTER TABLE server_members_away RENAME TO server_members`);
    }
    res["GET crawler, table back"] = (await getFull("/invite/00000000000000a1", { "User-Agent": "Discordbot/2.0" }))[2].includes("3 members");
    out.inviteLookupFails = res;
  }

  await h.restart({ ...frontendEnv, APP_URL: "" });
  out.inviteNoAppUrl = await inviteRun();
  await h.restart({ ...frontendEnv, APP_URL: "https://chat.example.invalid" });
  out.inviteAppUrlNoSlash = {};
  for (const p of ["/invite/00000000000000a1", "/invite/00000000000000a2", "/invite/00000000000000a5", "/invite/00000000000000bb"]) {
    out.inviteAppUrlNoSlash[p] = await getFull(p, { "User-Agent": "Slackbot" });
  }

  // ---- /debug/ with HICHAT_PPROF=1: the gate and the mux around the routes
  await h.restart({ ...frontendEnv, HICHAT_PPROF: "1" });
  const plain = h.as("plain");
  const root = h.as("root");
  const pprofRoutes = ["/debug/pprof/", "/debug/pprof/cmdline", "/debug/pprof/profile", "/debug/pprof/symbol", "/debug/pprof/trace", "/debug/pprof/heap",
    "/debug/pprof/goroutine", "/debug/pprof/allocs", "/debug/pprof/block", "/debug/pprof/mutex", "/debug/pprof/threadcreate", "/debug/pprof/nope", "/debug/pprof/heap/x"];
  out.pprofOn = { anonymous: {}, plain: {}, mux: {} };
  for (const p of pprofRoutes) {
    out.pprofOn.anonymous[`GET ${p}`] = await get(p);
    out.pprofOn.anonymous[`POST ${p}`] = await get(p, {}, "POST", "");
    out.pprofOn.anonymous[`HEAD ${p}`] = await get(p, {}, "HEAD");
    out.pprofOn.plain[`GET ${p}`] = await get(p, plain);
    out.pprofOn.plain[`POST ${p}`] = await get(p, plain, "POST", "");
  }
  for (const [m, p] of [["GET", "/debug/pprof"], ["GET", "/debug/pprof?x=1"], ["GET", "/debug/"], ["GET", "/debug"], ["GET", "/debug/info.txt"], ["GET", "/debug/x"],
    ["GET", "/debug/pprof/../info.txt"], ["GET", "/debug//pprof/"], ["PUT", "/debug/pprof/heap"], ["DELETE", "/debug/pprof/"], ["OPTIONS", "/debug/pprof/symbol"],
    ["GET", "/debugx"], ["GET", "/login"], ["GET", "/robots.txt"], ["GET", "/%64ebug/pprof/"], ["GET", "/debug%2Fpprof/"]]) {
    out.pprofOn.mux[`${m} ${p}`] = await get(p, {}, m);
  }
  out.pprofOn.mux["GET /debug/pprof/ with Origin"] = await get("/debug/pprof/", { Origin: "http://localhost" });
  out.pprofOn.mux["OPTIONS /debug/pprof/ preflight"] = await get("/debug/pprof/", { Origin: "http://localhost", "Access-Control-Request-Method": "GET" }, "OPTIONS");
  // The boot logger's record: its line on stderr and, once the log writer
  // has flushed (it batches for up to a second), its app_logs row.
  out.pprofOn.bootLog = h.log().split("\n").filter((l) => /pprof debug endpoints enabled/.test(l))
    .map((l) => [/level=WARN|"level":"WARN"|^WARN/.test(l) ? "WARN" : "other level", /boot/.test(l) ? "boot" : "no component",
      l.replace(/^.*?(pprof debug endpoints enabled[^"]*).*$/, "$1")].join(" | "));
  const bootRows = () => q(`SELECT level, category, message, COALESCE(user_id::text, 'no user'), metadata::text FROM app_logs WHERE message ILIKE '%pprof%' ORDER BY created_at, message`);
  for (let i = 0; i < 50 && !bootRows(); i++) await sleep(100);
  out.pprofOn.bootRows = bootRows();
  await logsWritten();

  // A platform admin gets Go's runtime profiles from Go. The Rust server has
  // no Go runtime to profile; what it answers instead is in the note. This
  // section differs by design: the status, three headers, and the body when
  // it is not profile data (the 501's JSON, the 404's text).
  const adminStart = now();
  out.pprofAdmin = {};
  for (const p of pprofRoutes) {
    if (p.endsWith("/profile") || p.endsWith("/trace")) continue; // 30 s and 1 s of sampling in Go
    const r = await send("GET", p, root);
    out.pprofAdmin[`GET ${p}`] = [r.status, r.headers["content-type"] ?? null, r.headers["x-go-pprof"] ?? null, r.headers["x-content-type-options"] ?? null,
      /^HTTP\/1\.1 200 /.test(r.status) ? "(200: Go runtime data, or the arguments)" : r.body.toString("utf8")];
  }
  for (const [m, p] of [["HEAD", "/debug/pprof/heap"], ["POST", "/debug/pprof/symbol"], ["GET", "/debug/pprof/goroutine?debug=2"]]) {
    const r = await send(m, p, root, m === "POST" ? "" : undefined);
    out.pprofAdmin[`${m} ${p}`] = [r.status, r.headers["content-type"] ?? null];
  }
  // Go answers these 200 and records nothing. The answers above must not
  // leave an error row either (a 5xx nobody reported would: "server
  // error", HTTP_UNREPORTED).
  await logsWritten();
  out.pprofAdminLogRows = logRows(adminStart);
  {
    const r = await send("GET", "/debug/pprof/cmdline", root);
    out.pprofAdminCmdlineArgs = r.body.toString("utf8").split("\0").length;
  }
  // What does not depend on the Go runtime is the same for an admin: the
  // answer for a profile name Go does not know, in full.
  out.pprofAdminUnknown = {};
  for (const [m, p] of [["GET", "/debug/pprof/nope"], ["HEAD", "/debug/pprof/nope"], ["GET", "/debug/pprof/heap/x"], ["GET", "/debug/pprof/nope?debug=1&seconds=1"],
    ["GET", "/debug/pprof/%6eope"], ["POST", "/debug/pprof/nope"], ["GET", "/debug/pprof"], ["GET", "/debug/pprof/../pprof/nope"]]) {
    out.pprofAdminUnknown[`${m} ${p}`] = await get(p, root, m);
  }
} catch (e) {
  out.error = String(e?.stack ?? e);
}
await new Promise((r) => setTimeout(r, 300));
out.accessLog = h.accessLog(/^\S+ "?\/(?!api\/)/);
h.done(out);
