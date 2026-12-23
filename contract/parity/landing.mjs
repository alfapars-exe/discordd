// GET /static/landing/... (routes_static.go landingHandler: StripPrefix,
// the "/" and "\" refusal, Cache-Control, then http.FileServer on
// <UPLOAD_DIR>/../landing): content types by extension and by sniffing,
// Last-Modified and the conditional headers, single and multipart ranges,
// 416s, HEAD, the index.html and directory redirects, the directory
// listing (with and without index.html), the names Go's http.Dir refuses
// on this OS, and the mux redirects around the prefix.
// Usage: node contract/parity/landing.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { mkdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const dir = join(h.runDir, "data", "landing");
const MTIME = new Date("2025-12-21T10:00:00.250Z");
const DIR_MTIME = new Date("2025-12-20T08:30:00.000Z");

const put = (name, bytes) => {
  const p = join(dir, name);
  writeFileSync(p, bytes);
  utimesSync(p, MTIME, MTIME);
};

// Raw requests: the path goes out exactly as written.
const raw = (method, path, headers = {}) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path, method, headers, agent: false }, (res) => {
    const chunks = [];
    res.on("data", (c) => chunks.push(c));
    res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
  });
  req.on("error", reject);
  req.end();
});

const SKIP = new Set(["date", "connection", "keep-alive", "content-security-policy"]);
const get = async (path, headers = {}, method = "GET") => {
  const r = await raw(method, path, headers);
  const hs = {};
  let boundary = null;
  for (const k of Object.keys(r.headers).sort()) {
    if (SKIP.has(k)) continue;
    let v = r.headers[k];
    if (k === "content-type" && typeof v === "string" && v.startsWith("multipart/byteranges; boundary=")) {
      boundary = v.slice(31);
      v = "multipart/byteranges; boundary=B";
    }
    if (k === "x-request-id" || k === "x-correlation-id") v = "<id>";
    hs[k] = v;
  }
  let body = r.body.toString("latin1");
  if (boundary) body = body.split(boundary).join("B");
  if (body.length > 1500) body = `${r.body.length} bytes sha256 ${createHash("sha256").update(r.body).digest("hex").slice(0, 16)}`;
  return [r.status, hs, body];
};

const out = {};
try {
  mkdirSync(dir, { recursive: true });
  const png = Buffer.concat([Buffer.from("89504e470d0a1a0a0000000d49484452", "hex"), Buffer.alloc(40, 7)]);
  put("img.png", png);
  put("UPPER.PNG", png);
  put("video.mp4", Buffer.concat([Buffer.from("000000186674797069736f6d", "hex"), Buffer.alloc(30, 3)]));
  put("clip.webm", Buffer.concat([Buffer.from("1a45dfa3", "hex"), Buffer.alloc(30, 4)]));
  put("shot.webp", Buffer.concat([Buffer.from("RIFF\x10\x00\x00\x00WEBPVP8 "), Buffer.alloc(16, 5)]));
  put("shot.jpg", Buffer.concat([Buffer.from("ffd8ffe0", "hex"), Buffer.alloc(16, 6)]));
  put("logo.svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
  put("page.html", "<p>hi</p>");
  put("style.css", "body{color:red}");
  put("app.js", "console.log(1)");
  put("data.json", "{\"a\":1}");
  put("notes.txt", "0123456789abcdefghij");
  put("noext", "<html><body>sniffed</body></html>");
  put("blob.zzz", Buffer.from([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]));
  put("empty", "");
  put("a b&c'd.txt", "spaces");
  put("100%(x)!.txt", "percent");
  put("#hash;x=1.txt", "hash");
  put("\u00e7ok.txt", "unicode");
  // Binary bytes: the type comes from the extension table, or sniffing
  // says application/octet-stream.
  const EXTS = ["txt", "ico", "mp3", "ogg", "oga", "wav", "gif", "avif", "woff", "woff2", "ttf", "pdf", "xml", "htm", "mjs", "wasm", "md", "csv", "zip", "mov", "m4a", "flac", "jpeg", "apng", "bmp", "tif", "map", "webmanifest", "Mp4"];
  for (const e of EXTS) put(`bin.${e}`, Buffer.from([0, 1, 2, 3]));
  mkdirSync(join(dir, "sub"), { recursive: true });
  put("sub/inner.txt", "inner");
  utimesSync(dir, DIR_MTIME, DIR_MTIME);

  const LM = "Sun, 21 Dec 2025 10:00:00 GMT";
  const cases = {
    listing: ["/static/landing/"],
    listingHead: ["/static/landing/", {}, "HEAD"],
    listingIMS: ["/static/landing/", { "If-Modified-Since": "Sat, 20 Dec 2025 08:30:00 GMT" }],
    listingIMSOld: ["/static/landing/", { "If-Modified-Since": "Sat, 20 Dec 2025 08:29:59 GMT" }],
    listingQuery: ["/static/landing/?x=1"],
    png: ["/static/landing/img.png"],
    upper: ["/static/landing/UPPER.PNG"],
    upperCase: ["/static/landing/upper.png"],
    mp4: ["/static/landing/video.mp4"],
    webm: ["/static/landing/clip.webm"],
    webp: ["/static/landing/shot.webp"],
    jpg: ["/static/landing/shot.jpg"],
    svg: ["/static/landing/logo.svg"],
    html: ["/static/landing/page.html"],
    css: ["/static/landing/style.css"],
    js: ["/static/landing/app.js"],
    json: ["/static/landing/data.json"],
    txt: ["/static/landing/notes.txt"],
    noext: ["/static/landing/noext"],
    zzz: ["/static/landing/blob.zzz"],
    empty: ["/static/landing/empty"],
    spaces: ["/static/landing/a%20b&c'd.txt"],
    percent: ["/static/landing/100%25(x)!.txt"],
    hash: ["/static/landing/%23hash;x=1.txt"],
    unicode: ["/static/landing/%C3%A7ok.txt"],
    head: ["/static/landing/notes.txt", {}, "HEAD"],
    query: ["/static/landing/notes.txt?v=2"],
    rangeFirst: ["/static/landing/notes.txt", { Range: "bytes=0-3" }],
    rangeSuffix: ["/static/landing/notes.txt", { Range: "bytes=-3" }],
    rangeOpen: ["/static/landing/notes.txt", { Range: "bytes=15-" }],
    rangeMulti: ["/static/landing/notes.txt", { Range: "bytes=0-1,4-5" }],
    rangeNoOverlap: ["/static/landing/notes.txt", { Range: "bytes=100-" }],
    rangeInvalid: ["/static/landing/notes.txt", { Range: "bytes=x" }],
    rangeOtherUnit: ["/static/landing/notes.txt", { Range: "items=0-1" }],
    rangeEmptyFile: ["/static/landing/empty", { Range: "bytes=0-1" }],
    rangeHead: ["/static/landing/notes.txt", { Range: "bytes=0-3" }, "HEAD"],
    ifRangeMatch: ["/static/landing/notes.txt", { Range: "bytes=0-3", "If-Range": LM }],
    ifRangeOld: ["/static/landing/notes.txt", { Range: "bytes=0-3", "If-Range": "Sat, 20 Dec 2025 10:00:00 GMT" }],
    ifRangeEtag: ["/static/landing/notes.txt", { Range: "bytes=0-3", "If-Range": "\"x\"" }],
    imsSame: ["/static/landing/notes.txt", { "If-Modified-Since": LM }],
    imsOld: ["/static/landing/notes.txt", { "If-Modified-Since": "Sun, 21 Dec 2025 09:59:59 GMT" }],
    imsBad: ["/static/landing/notes.txt", { "If-Modified-Since": "yesterday" }],
    inmStar: ["/static/landing/notes.txt", { "If-None-Match": "*" }],
    inmTag: ["/static/landing/notes.txt", { "If-None-Match": "\"abc\"", "If-Modified-Since": LM }],
    imStar: ["/static/landing/notes.txt", { "If-Match": "*" }],
    imTag: ["/static/landing/notes.txt", { "If-Match": "\"abc\"" }],
    iusOld: ["/static/landing/notes.txt", { "If-Unmodified-Since": "Sat, 20 Dec 2025 10:00:00 GMT" }],
    iusNew: ["/static/landing/notes.txt", { "If-Unmodified-Since": LM }],
    index: ["/static/landing/index.html"],
    indexQuery: ["/static/landing/index.html?a=b"],
    subDir: ["/static/landing/sub"],
    subDirQuery: ["/static/landing/sub?z=9"],
    subSlash: ["/static/landing/sub/"],
    subFile: ["/static/landing/sub/inner.txt"],
    encodedSlash: ["/static/landing/sub%2Finner.txt"],
    backslash: ["/static/landing/sub%5Cinner.txt"],
    missing: ["/static/landing/nope.png"],
    con: ["/static/landing/CON"],
    conTxt: ["/static/landing/con.txt"],
    nul: ["/static/landing/NUL"],
    com1: ["/static/landing/COM1.log"],
    lptSup: ["/static/landing/lpt%C2%B9"],
    conin: ["/static/landing/CONIN$"],
    colon: ["/static/landing/a%3Ab"],
    nulByte: ["/static/landing/a%00b"],
    lt: ["/static/landing/a%3Cb"],
    pipe: ["/static/landing/a%7Cb"],
    quote: ["/static/landing/a%22b"],
    star: ["/static/landing/a*b"],
    ctl: ["/static/landing/a%01b"],
    longName: ["/static/landing/" + "n".repeat(300)],
    invalidUtf8: ["/static/landing/%FF.txt"],
    trailingDot: ["/static/landing/notes.txt."],
    trailingSpace: ["/static/landing/notes.txt%20"],
    dots: ["/static/landing/..."],
    dotDot: ["/static/landing/.."],
    dot: ["/static/landing/."],
    encDotDot: ["/static/landing/%2e%2e"],
    noSlash: ["/static/landing"],
    doubleSlash: ["/static/landing//notes.txt"],
    post: ["/static/landing/notes.txt", {}, "POST"],
    put: ["/static/landing/notes.txt", {}, "PUT"],
  };
  for (const [name, [path, headers, method]] of Object.entries(cases)) out[name] = await get(path, headers, method);
  for (const e of EXTS) out[`ext_${e}`] = (await get(`/static/landing/bin.${e}`))[1]["content-type"];

  // An index.html makes the directory serve it.
  put("index.html", "<!doctype html><title>landing</title>");
  utimesSync(dir, DIR_MTIME, DIR_MTIME);
  out.withIndex = await get("/static/landing/");
  out.withIndexHead = await get("/static/landing/", {}, "HEAD");
  out.withIndexRange = await get("/static/landing/", { Range: "bytes=2-5" });
  out.withIndexIMS = await get("/static/landing/", { "If-Modified-Since": LM });
  out.withIndexDirIMS = await get("/static/landing/", { "If-Modified-Since": "Sat, 20 Dec 2025 08:30:00 GMT" });
  out.indexStill = await get("/static/landing/index.html");
  // A listing longer than net/http's 2048-byte buffer goes out chunked.
  rmSync(join(dir, "index.html"));
  for (let i = 0; i < 60; i++) put(`a-rather-long-landing-file-name-${String(i).padStart(2, "0")}.txt`, "x");
  utimesSync(dir, DIR_MTIME, DIR_MTIME);
  out.longListing = await get("/static/landing/");
  out.longListingHead = await get("/static/landing/", {}, "HEAD");
} catch (e) {
  out.error = String(e.stack || e);
}
await new Promise((r) => setTimeout(r, 300));
out.accessLog = h.accessLog(/\/static\//);
h.done(out);
