// http.ServeContent as both file servers answer it, on files large enough
// that the body is streamed in several chunks: a landing file
// (/static/landing/, http.FileServer) and uploaded files
// (/api/uploads/, UploadDownload.Serve: a public avatar and a channel
// attachment). Each is fetched with a plain GET, HEAD, single ranges
// (first bytes, suffix, open end, across chunk boundaries), multi-ranges,
// unsatisfiable and invalid ranges, If-Range (matching date, stale date,
// etag), If-None-Match, If-Modified-Since, If-Match and
// If-Unmodified-Since. Status, the headers that matter and the body are
// compared; multipart boundaries are masked as B in the header and body.
// Usage: node contract/parity/ranges.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users } = h;
const MTIME = new Date("2025-12-21T10:00:00.250Z");
const LM = "Sun, 21 Dec 2025 10:00:00 GMT";

const put = (root, name, bytes) => {
  const p = join(h.runDir, "data", root, ...name.split("/"));
  mkdirSync(join(p, ".."), { recursive: true });
  writeFileSync(p, bytes);
  utimesSync(p, MTIME, MTIME);
};

// Raw requests, so Transfer-Encoding and a HEAD's headers show as sent.
const raw = (method, path, headers) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path, method, headers, agent: false }, (res) => {
    const chunks = [];
    res.on("data", (c) => chunks.push(c));
    res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
    res.on("error", reject);
  });
  req.on("error", reject);
  req.end();
});

const HEADERS = ["content-type", "content-length", "transfer-encoding", "content-range", "accept-ranges", "last-modified",
  "cache-control", "content-disposition", "x-content-type-options", "content-security-policy", "content-encoding", "etag"];
const get = async (path, headers = {}, method = "GET") => {
  const r = await raw(method, path, headers);
  const hs = {};
  let boundary = null;
  for (const k of HEADERS) {
    let v = r.headers[k] ?? null;
    if (k === "content-type" && typeof v === "string" && v.startsWith("multipart/byteranges; boundary=")) {
      boundary = v.slice(31);
      v = `multipart/byteranges; boundary=B (${boundary.length} chars)`;
    }
    if (k === "content-security-policy" && v && v !== "sandbox") v = "app csp";
    hs[k] = v;
  }
  let body = r.body;
  if (boundary) body = Buffer.from(body.toString("latin1").split(boundary).join("B"), "latin1");
  // Short bodies verbatim; long ones as their length, hash, and the text
  // around each multipart boundary.
  let shown;
  if (body.length <= 400) shown = body.toString("latin1");
  else {
    shown = `${body.length} bytes sha256 ${createHash("sha256").update(body).digest("hex").slice(0, 16)}`;
    if (boundary) shown += " " + JSON.stringify(body.toString("latin1").match(/--B[^\n]*\r\n(?:[^\r]+\r\n)*\r\n/g));
  }
  return [r.status, hs, shown];
};

// Deterministic bytes: a header that sniffs (or not), then a pattern.
const bytes = (n, head = Buffer.alloc(0)) => {
  const b = Buffer.alloc(n);
  for (let i = 0; i < n; i++) b[i] = (i * 31 + (i >> 8)) & 0xff;
  head.copy(b);
  return b;
};
const PNG = Buffer.from("89504e470d0a1a0a0000000d49484452", "hex");

const cases = (size) => ({
  get: [{}],
  head: [{}, "HEAD"],
  first10: [{ Range: "bytes=0-9" }],
  suffix5: [{ Range: "bytes=-5" }],
  from5: [{ Range: "bytes=5-" }],
  across: [{ Range: "bytes=65530-65545" }],
  late: [{ Range: `bytes=${size - 70000}-${size - 1}` }],
  multi: [{ Range: "bytes=0-9,20-29,-5" }],
  multiBig: [{ Range: "bytes=0-99999,131000-140000" }],
  multiHead: [{ Range: "bytes=0-9,20-29" }, "HEAD"],
  multiOverlap: [{ Range: "bytes=0-9, 5-14" }],
  multiTooBig: [{ Range: `bytes=0-${size - 1},0-${size - 1}` }],
  suffixZero: [{ Range: "bytes=-0" }],
  suffixHuge: [{ Range: `bytes=-${size + 10}` }],
  endPast: [{ Range: `bytes=${size - 3}-${size + 100}` }],
  unsatisfiable: [{ Range: `bytes=${size}-` }],
  unsatisfiableMulti: [{ Range: `bytes=${size}-,${size + 5}-${size + 9}` }],
  invalid: [{ Range: "bytes=9-3" }],
  invalidUnit: [{ Range: "items=0-9" }],
  invalidNum: [{ Range: "bytes=a-b" }],
  rangeHead: [{ Range: "bytes=0-9" }, "HEAD"],
  ifRangeMatch: [{ Range: "bytes=0-9", "If-Range": LM }],
  ifRangeStale: [{ Range: "bytes=0-9", "If-Range": "Sat, 20 Dec 2025 10:00:00 GMT" }],
  ifRangeEtag: [{ Range: "bytes=0-9", "If-Range": "\"abc\"" }],
  ifRangeBad: [{ Range: "bytes=0-9", "If-Range": "garbage" }],
  inmStar: [{ "If-None-Match": "*" }],
  inmStarHead: [{ "If-None-Match": "*" }, "HEAD"],
  inmTag: [{ "If-None-Match": "\"abc\"", "If-Modified-Since": LM }],
  inmList: [{ "If-None-Match": "\"a\", W/\"b\"" }],
  imsSame: [{ "If-Modified-Since": LM }],
  imsLater: [{ "If-Modified-Since": "Mon, 22 Dec 2025 10:00:00 GMT" }],
  imsOld: [{ "If-Modified-Since": "Sun, 21 Dec 2025 09:59:59 GMT" }],
  imsRfc850: [{ "If-Modified-Since": "Sunday, 21-Dec-25 10:00:00 GMT" }],
  imsAnsi: [{ "If-Modified-Since": "Sun Dec 21 10:00:00 2025" }],
  imsWithRange: [{ "If-Modified-Since": LM, Range: "bytes=0-9" }],
  imStar: [{ "If-Match": "*" }],
  imTag: [{ "If-Match": "\"abc\"" }],
  imTagHead: [{ "If-Match": "\"abc\"" }, "HEAD"],
  imsSameHead: [{ "If-Modified-Since": LM }, "HEAD"],
  invalidHead: [{ Range: "bytes=9-3" }, "HEAD"],
  iusOld: [{ "If-Unmodified-Since": "Sat, 20 Dec 2025 10:00:00 GMT" }],
  iusSame: [{ "If-Unmodified-Since": LM, Range: "bytes=0-9" }],
});

const out = {};
try {
  await h.register(["alice", "bob"]);
  const id = (u) => users[u].id;

  // Landing: a large file without an extension type (sniffed from its
  // first 512 bytes), a large one typed by its extension, an empty one.
  const big = bytes(200_000);
  put("landing", "blob", big);
  put("landing", "movie.mp4", bytes(150_000, Buffer.from("000000186674797069736f6d", "hex")));
  put("landing", "page", bytes(100_000, Buffer.from("<html><body>")));
  put("landing", "empty.txt", "");
  // Uploads: a public avatar (inline PNG), a channel attachment sniffed as
  // octet-stream (attachment + sandbox), an empty file.
  put("uploads", "0123456789abcdef_avatar.png", bytes(180_000, PNG));
  put("uploads", "1111111111111111_data.bin", big);
  put("uploads", "2222222222222222_empty.txt", "");
  q(`UPDATE users SET avatar_url='/api/uploads/0123456789abcdef_avatar.png', banner_url='/api/uploads/2222222222222222_empty.txt' WHERE username='alice'`);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S1','${id("alice")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'), ('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default) VALUES ('r1','s1','@everyone','#000000',0,${(1 << 11) | (1 << 12)},1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("bob")}','r1','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('c1','s1','general','text',0)`);
  q(`INSERT INTO messages(id,channel_id,user_id,content) VALUES ('m1','c1','${id("alice")}','hi')`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url) VALUES ('a1','m1','data.bin','/api/uploads/1111111111111111_data.bin')`);
  const bob = { Authorization: `Bearer ${users.bob.token}` };

  const targets = {
    landingBlob: ["/static/landing/blob", {}, 200_000],
    landingMp4: ["/static/landing/movie.mp4", {}, 150_000],
    avatar: ["/api/uploads/0123456789abcdef_avatar.png", {}, 180_000],
    attachment: ["/api/uploads/1111111111111111_data.bin", bob, 200_000],
  };
  for (const [t, [path, auth, size]] of Object.entries(targets)) {
    for (const [name, [headers, method]] of Object.entries(cases(size))) {
      out[`${t} ${name}`] = await get(path, { ...auth, ...headers }, method);
    }
  }
  out["landingPage get"] = await get("/static/landing/page");
  out["landingPage multi"] = await get("/static/landing/page", { Range: "bytes=0-3,10-12" });
  for (const [t, path] of [["landingEmpty", "/static/landing/empty.txt"], ["uploadEmpty", "/api/uploads/2222222222222222_empty.txt"]]) {
    out[`${t} get`] = await get(path);
    out[`${t} range`] = await get(path, { Range: "bytes=0-9" });
    out[`${t} suffix`] = await get(path, { Range: "bytes=-5" });
    out[`${t} head`] = await get(path, {}, "HEAD");
  }
  // The landing directory listing's own If-Modified-Since check.
  const ldir = join(h.runDir, "data", "landing");
  utimesSync(ldir, MTIME, MTIME);
  out["landingDir imsSame"] = await get("/static/landing/", { "If-Modified-Since": LM });
  out["landingDir imsSameHead"] = await get("/static/landing/", { "If-Modified-Since": LM }, "HEAD");
  out["landingDir imsOldHead"] = await get("/static/landing/", { "If-Modified-Since": "Sat, 20 Dec 2025 10:00:00 GMT" }, "HEAD");
  // The attachment without credentials is refused before any file work.
  out["attachment anon range"] = await get(targets.attachment[0], { Range: "bytes=0-9" });
} catch (e) {
  out.error = String(e.stack || e);
}
await new Promise((r) => setTimeout(r, 300));
out.accessLog = h.accessLog(/\/uploads\//);
h.done(out);
