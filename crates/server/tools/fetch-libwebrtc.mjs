#!/usr/bin/env node
// Downloads the prebuilt libwebrtc archive this crate links, checks it
// against the SHA-256 recorded in ../libwebrtc.sha256 and unpacks it. Builds
// then run with LK_CUSTOM_WEBRTC set to the directory this prints, so that
// webrtc-sys' build script never downloads anything by itself (its own
// download has no integrity check, and `cargo --offline` does not stop it).
//
//   node tools/fetch-libwebrtc.mjs [--triple win-x64-release] [--dest <dir>]
//                                  [--zip <file>] [--github-env]
//
//   --triple      the archive to fetch; default: this machine's
//                 (win-x64-release, linux-x64-release)
//   --dest        where to unpack; default crates/server/.libwebrtc/<tag>.
//                 The result is <dest>/<triple>.
//   --zip         use this already downloaded archive instead of the
//                 network (it is verified the same way)
//   --github-env  also append LK_CUSTOM_WEBRTC=<dir> to $GITHUB_ENV
//
// LIBWEBRTC_BASE_URL replaces https://github.com/livekit/rust-sdks/releases/download
// (a mirror; the hash is checked all the same).
//
// A directory that this script unpacked earlier from the same archive is
// kept as it is. No dependencies: the zip reader below handles what these
// archives contain (stored and deflated files, no zip64, no encryption, no
// links) and refuses anything else.
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { inflateRawSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));
const crate = resolve(here, "..");
const fail = (text) => { console.error(`fetch-libwebrtc: ${text}`); process.exit(1); };

// ---- arguments
const args = process.argv.slice(2);
const opt = { githubEnv: false };
for (let i = 0; i < args.length; i++) {
  const a = args[i];
  if (a === "--github-env") opt.githubEnv = true;
  else if (["--triple", "--dest", "--zip"].includes(a) && i + 1 < args.length) opt[a.slice(2)] = args[++i];
  else fail(`unknown argument ${a}`);
}
const triples = { "win32/x64": "win-x64-release", "linux/x64": "linux-x64-release" };
const triple = opt.triple ?? triples[`${process.platform}/${process.arch}`];
if (!triple) fail(`no default archive for ${process.platform}/${process.arch}; pass --triple`);

// ---- the recorded tag and hashes
const sums = readFileSync(join(crate, "libwebrtc.sha256"), "utf8").replace(/\r\n/g, "\n");
const tag = /^# tag: (\S+)$/m.exec(sums)?.[1];
const builder = /^# webrtc-sys-build: (\S+)$/m.exec(sums)?.[1];
if (!tag || !builder) fail("libwebrtc.sha256 names no tag or no webrtc-sys-build version");
const file = `webrtc-${triple}.zip`;
const want = sums.split("\n").map((l) => /^([0-9a-f]{64})  (\S+)$/.exec(l.trim())).find((m) => m && m[2] === file)?.[1];
if (!want) fail(`libwebrtc.sha256 has no hash for ${file}: measure one before using this archive`);
// The tag belongs to one webrtc-sys-build release.
const lock = readFileSync(join(crate, "Cargo.lock"), "utf8").replace(/\r\n/g, "\n");
const locked = /\[\[package\]\]\nname = "webrtc-sys-build"\nversion = "([^"]+)"/.exec(lock)?.[1];
if (locked !== builder) fail(`Cargo.lock has webrtc-sys-build ${locked}, libwebrtc.sha256 is for ${builder}: renew the tag and the hashes`);

const dest = resolve(opt.dest ?? join(crate, ".libwebrtc", tag));
const dir = join(dest, triple);
const stamp = join(dir, ".archive-sha256");
const done = () => {
  if (opt.githubEnv) {
    if (!process.env.GITHUB_ENV) fail("--github-env needs GITHUB_ENV");
    appendFileSync(process.env.GITHUB_ENV, `LK_CUSTOM_WEBRTC=${dir}\n`);
  }
  console.log(dir);
  process.exit(0);
};
if (existsSync(stamp) && readFileSync(stamp, "utf8").trim() === want) {
  console.error(`fetch-libwebrtc: ${dir} is already unpacked from ${file} (${want})`);
  done();
}
if (existsSync(dir)) fail(`${dir} exists but was not unpacked by this script from ${file}; remove it or choose another --dest`);

// ---- the archive
let zip;
if (opt.zip) {
  zip = readFileSync(opt.zip);
} else {
  const base = (process.env.LIBWEBRTC_BASE_URL ?? "https://github.com/livekit/rust-sdks/releases/download").replace(/\/+$/, "");
  const url = `${base}/${tag}/${file}`;
  console.error(`fetch-libwebrtc: downloading ${url}`);
  let res = null;
  for (let attempt = 1; attempt <= 3 && res === null; attempt++) {
    try {
      const r = await fetch(url, { redirect: "follow" });
      if (r.ok) res = r;
      else if (r.status < 500 && r.status !== 429) fail(`${url}: HTTP ${r.status}`);
      else console.error(`fetch-libwebrtc: HTTP ${r.status}, attempt ${attempt}`);
    } catch (e) {
      console.error(`fetch-libwebrtc: ${e?.cause?.message ?? e?.message ?? e}, attempt ${attempt}`);
    }
    if (res === null && attempt < 3) await new Promise((r) => setTimeout(r, 5000));
  }
  if (res === null) fail(`could not download ${url}`);
  zip = Buffer.from(await res.arrayBuffer());
}
const got = createHash("sha256").update(zip).digest("hex");
if (got !== want) fail(`${file}: SHA-256 is ${got}, expected ${want}. Nothing was unpacked.`);
console.error(`fetch-libwebrtc: ${file} verified (${zip.length} bytes, sha256 ${got})`);

// ---- unpack
const table = new Uint32Array(256).map((_, n) => { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
const crc32 = (buf) => { let c = 0xffffffff; for (let i = 0; i < buf.length; i++) c = table[(c ^ buf[i]) & 0xff] ^ (c >>> 8); return (c ^ 0xffffffff) >>> 0; };
let eocd = -1;
for (let i = zip.length - 22; i >= Math.max(0, zip.length - 22 - 65535); i--) if (zip.readUInt32LE(i) === 0x06054b50) { eocd = i; break; }
if (eocd < 0) fail("not a zip archive");
const count = zip.readUInt16LE(eocd + 10), cdSize = zip.readUInt32LE(eocd + 12), cdAt = zip.readUInt32LE(eocd + 16);
if (count === 0xffff || cdSize === 0xffffffff || cdAt === 0xffffffff) fail("zip64 archives are not supported");
const tmp = join(dest, `.${triple}.tmp`);
rmSync(tmp, { recursive: true, force: true });
mkdirSync(tmp, { recursive: true });
const made = new Set();
let at = cdAt, files = 0;
for (let n = 0; n < count; n++) {
  if (zip.readUInt32LE(at) !== 0x02014b50) fail("damaged zip directory");
  const flags = zip.readUInt16LE(at + 8), method = zip.readUInt16LE(at + 10), crc = zip.readUInt32LE(at + 16);
  const csize = zip.readUInt32LE(at + 20), usize = zip.readUInt32LE(at + 24);
  const nameLen = zip.readUInt16LE(at + 28), extraLen = zip.readUInt16LE(at + 30), commentLen = zip.readUInt16LE(at + 32);
  const mode = zip.readUInt32LE(at + 38) >>> 16, local = zip.readUInt32LE(at + 42);
  const name = zip.toString("utf8", at + 46, at + 46 + nameLen);
  at += 46 + nameLen + extraLen + commentLen;
  if (flags & 1) fail(`${name}: encrypted`);
  if (csize === 0xffffffff || usize === 0xffffffff || local === 0xffffffff) fail(`${name}: zip64 entry`);
  const parts = name.split("/");
  if (name.startsWith("/") || name.includes("\\") || name.includes(":") || parts.includes("..") || parts[0] !== triple) fail(`${name}: unexpected path`);
  const type = mode & 0xf000;
  if (type !== 0 && type !== 0x8000 && type !== 0x4000) fail(`${name}: not a file or directory`);
  const target = join(tmp, ...parts);
  if (!target.startsWith(tmp + sep)) fail(`${name}: outside the destination`);
  if (name.endsWith("/")) { mkdirSync(target, { recursive: true }); made.add(target); continue; }
  if (zip.readUInt32LE(local) !== 0x04034b50) fail(`${name}: damaged entry`);
  const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
  const packed = zip.subarray(start, start + csize);
  const data = method === 0 ? packed : method === 8 ? inflateRawSync(packed) : fail(`${name}: compression method ${method}`);
  if (data.length !== usize || crc32(data) !== crc) fail(`${name}: damaged`);
  const parent = dirname(target);
  if (!made.has(parent)) { mkdirSync(parent, { recursive: true }); made.add(parent); }
  writeFileSync(target, data);
  files++;
}
if (!existsSync(join(tmp, triple, "lib")) || !existsSync(join(tmp, triple, "webrtc.ninja"))) fail("the archive does not hold a libwebrtc build");
writeFileSync(join(tmp, triple, ".archive-sha256"), `${want}\n`);
renameSync(join(tmp, triple), dir);
rmSync(tmp, { recursive: true, force: true });
console.error(`fetch-libwebrtc: unpacked ${files} files into ${dir}`);
done();
