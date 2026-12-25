// The fixed client build that frontend.mjs compares the two servers on.
//
// Go embeds its client at compile time (server/static/static.go,
// `//go:embed all:dist`), so the Go side of the comparison is a binary built
// with this directory in server/static/dist; the Rust server reads the same
// directory at startup from HICHAT_FRONTEND_DIR.
//
//   node contract/parity/frontend-fixture.mjs <dir> [big|small]
//
// writes the build into <dir> (created; must be empty or absent). "big"
// (the default) has an index.html above net/http's 2048-byte buffer, as the
// real client has, so the SPA fallback goes out chunked; "small" has one
// below it, which is sent with a Content-Length.
//
// The Go binary for the comparison (run from the repository root; the
// module cache must already hold the dependencies):
//
//   node contract/parity/frontend-fixture.mjs server/static/dist big
//   (cd server && GOFLAGS=-mod=mod GOPROXY=off go build -o <out>/hichat-go-frontend.exe .)
//   git clean -fdxq server/static/dist      # .gitkeep is tracked and stays
//
// Besides the files a client build has, the directory holds what
// `all:dist` leaves out of the binary, so that the Rust loader is shown to
// leave it out too: version-control directories, a directory with a
// go.mod, a directory whose name go:embed refuses, and an empty directory.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Deterministic bytes: a head that decides what DetectContentType says,
// then a pattern.
const bytes = (n, head = Buffer.alloc(0)) => {
  const b = Buffer.alloc(n);
  for (let i = 0; i < n; i++) b[i] = (i * 37 + (i >> 7)) & 0xff;
  head.copy(b);
  return b;
};
const text = (n, line) => Buffer.from(line.repeat(Math.ceil(n / line.length)).slice(0, n), "utf8");
const PNG = Buffer.from("89504e470d0a1a0a0000000d49484452", "hex");
const WASM = Buffer.from("0061736d01000000", "hex");

const indexHtml = (variant) => {
  const head = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>HiChat parity fixture (${variant})</title>
<link rel="icon" href="./hlogo.png">
<link rel="stylesheet" href="./assets/index-abc123.css">
<script type="module" src="./assets/index-abc123.js"></script>
<script>window.rel = './single-quoted'; window.up = "../up"; window.dot = "./";</script>
</head>
<body>
<div id="root"></div>
`;
  // The real index.html is above 2048 bytes; "small" stays below.
  const pad = variant === "big" ? `<!-- ${"padding ".repeat(300)}-->\n` : "";
  return Buffer.from(`${head}${pad}</body>\n</html>\n`, "utf8");
};

export const files = (variant = "big") => ({
  "index.html": indexHtml(variant),
  "fixture-id.txt": Buffer.from(`hichat-frontend-fixture v1 ${variant}\n`),
  "hlogo.png": bytes(5000, PNG),
  "robots.txt": Buffer.from("User-agent: *\nDisallow: /api/\n"),
  "empty.txt": Buffer.alloc(0),
  "assets/index-abc123.js": text(150000, "export const fixture = \"./kept\"; // 0123456789 abcdefghijklmnopqrstuvwxyz\n"),
  "assets/index-abc123.css": text(3000, ".root{display:flex}\n"),
  "assets/app.wasm": bytes(70000, WASM),
  "assets/noext": bytes(600, PNG),
  "assets/plain-noext": text(300, "just text without an extension\n"),
  "assets/nested/deep.js": Buffer.from("export default 1;\n"),
  "assets/UPPER.JS": Buffer.from("export const upper = true;\n"),
  "locales/en.json": Buffer.from("{\"hello\":\"Hello\"}\n"),
  "locales/t\u00fcrk\u00e7e.json": Buffer.from("{\"hello\":\"Merhaba\"}\n"),
  "fonts/a.woff2": bytes(900, Buffer.from("wOF2")),
  ".well-known/security.txt": Buffer.from("Contact: mailto:security@example.invalid\n"),
  ".hidden": Buffer.from("a dot file\n"),
  "_under.txt": Buffer.from("an underscore file\n"),
  "sub/index.html": Buffer.from("<!doctype html><title>sub index</title><a href=\"./x\">x</a>\n"),
  "sub/page.html": Buffer.from("<!doctype html><title>sub page</title>\n"),
  "dironly/x.txt": Buffer.from("x\n"),
  "dironly/inner/y.txt": Buffer.from("y\n"),
  "names/a b#c%25d&e.txt": Buffer.from("odd name\n"),
  "names/plus+eq=at@.txt": Buffer.from("more punctuation\n"),
  "names/(paren) [bracket] {brace}.txt": Buffer.from("brackets\n"),
  "names/dot.tar.gz": bytes(64, Buffer.from("1f8b08", "hex")),
  "upper/CASE.txt": Buffer.from("case sensitive\n"),
  "debug/info.txt": Buffer.from("a client file under /debug/\n"),
  "invite/static.txt": Buffer.from("a client file under /invite/\n"),
  "apix/not-api.txt": Buffer.from("not under /api/\n"),
  // Left out by go:embed (cmd/go load.resolveEmbed), so never served:
  ".svn/entries": Buffer.from("version control\n"),
  ".hg/store": Buffer.from("version control\n"),
  "module/go.mod": Buffer.from("module example.invalid/nested\n"),
  "module/inside.txt": Buffer.from("inside a nested module\n"),
  "bad;dir/inside.txt": Buffer.from("inside a directory go:embed refuses\n"),
});
export const emptyDirs = ["emptydir", "emptytree/inner"];

export const write = (dir, variant = "big") => {
  if (existsSync(dir) && readdirSync(dir).some((n) => n !== ".gitkeep")) throw new Error(`${dir} is not empty`);
  const all = files(variant);
  for (const [name, data] of Object.entries(all)) {
    const p = join(dir, ...name.split("/"));
    mkdirSync(dirname(p), { recursive: true });
    writeFileSync(p, data);
  }
  for (const d of emptyDirs) mkdirSync(join(dir, ...d.split("/")), { recursive: true });
  return all;
};
export const sha = (b) => createHash("sha256").update(b).digest("hex").slice(0, 16);

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const [dir, variant = "big"] = process.argv.slice(2);
  if (!dir || !["big", "small"].includes(variant)) {
    console.error("usage: node frontend-fixture.mjs <dir> [big|small]");
    process.exit(2);
  }
  const all = write(dir, variant);
  console.error(`wrote ${Object.keys(all).length} files (${variant}) to ${dir}`);
}
