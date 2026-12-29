/**
 * Writes the licences of everything the desktop program contains.
 *
 *   node scripts/third-party-notices.mjs <output file>
 *
 * Rust crates come from cargo's own list of what is linked for Windows, the
 * client's packages from its lock file, everything else from the lists below.
 * A licence that is not in ACCEPTED, or a missing text, ends the script.
 */
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(import.meta.dirname, "..");
const crate = join(root, "crates", "desktop");
const client = join(root, "client");
const extra = join(crate, "notices");
const text = (path) => readFileSync(path, "utf8").replaceAll("\r\n", "\n").trim();

const ACCEPTED = new Set([
  "MIT", "MIT-0", "Apache-2.0", "ISC", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "Zlib", "Unicode-3.0",
  "Unlicense", "CC0-1.0", "MPL-2.0", "BSL-1.0",
]);
/** Part of the client for years, under terms of its maker and not a free licence. */
const TERMS = { "@livekit/krisp-noise-filter": "https://livekit.io/legal/terms-of-service" };

/** Parts whose text comes in under another title. */
const COVERED = {
  "@bufbuild/protobuf": ["BSD-3-Clause"], // Google's varint code, google-protobuf.txt
  "victory-vendor": ["ISC"], // the d3 packages, which are in the list
};

const isNotice = (name) => /^(licen[cs]e|copying|notice|unlicense|copyright)/i.test(name);

/** True when one choice of the expression needs only accepted licences. */
export function accepted(expression) {
  const tokens = expression.replaceAll("/", " OR ").match(/\(|\)|[^\s()]+/g) ?? [];
  let at = 0;
  const one = () => {
    if (tokens[at] !== "(") return ACCEPTED.has(tokens[at++]);
    at += 1;
    const inner = any();
    if (tokens[at++] !== ")") throw new Error(`Unreadable licence: ${expression}`);
    return inner;
  };
  const all = () => {
    let good = one();
    while (tokens[at] === "AND") { at += 1; good = one() && good; }
    return good;
  };
  const any = () => {
    let good = all();
    while (tokens[at] === "OR") { at += 1; good = all() || good; }
    return good;
  };
  const good = any();
  if (at !== tokens.length) throw new Error(`Unreadable licence: ${expression}`);
  return good;
}

function ownTexts(folder) {
  return readdirSync(folder)
    .filter((name) => isNotice(name) && statSync(join(folder, name)).isFile())
    .sort()
    .map((name) => text(join(folder, name)));
}

/** For packages that name a licence but ship no text. */
function standardTexts(name, folder, licence, authors) {
  const readme = readdirSync(folder).find((file) => /^readme(\.md)?$/i.test(file));
  const inReadme = readme && text(join(folder, readme)).match(/Copyright[^\n]*\n+Permission is hereby granted[\s\S]*$/);
  if (inReadme) return [inReadme[0]];
  const mit = text(join(extra, "webview2-com.txt")).split("\n").filter((line) => !line.startsWith("Copyright")).join("\n");
  const known = {
    "MIT": () => `Copyright (c) ${authors}\n\n${mit}`,
    "Apache-2.0": () => text(join(extra, "Apache-2.0.txt")),
    "MPL-2.0": () => text(join(extra, "MPL-2.0.txt")),
  };
  const ids = licence.match(/[\w.-]+/g).filter((id) => ACCEPTED.has(id) && !COVERED[name]?.includes(id));
  const texts = ids.map((id) => {
    if (!known[id]) throw new Error(`No ${id} text for ${name}`);
    return known[id]();
  });
  return texts;
}

function crates() {
  const metadata = JSON.parse(execFileSync("cargo", [
    "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc",
  ], { cwd: crate, encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "ignore"] }));
  const packages = new Map(metadata.packages.map((entry) => [entry.id, entry]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const linked = (id) => !packages.get(id).targets.some((target) => target.kind.includes("proc-macro"));
  const seen = new Set();
  const waiting = [metadata.resolve.root];
  while (waiting.length) {
    const id = waiting.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const { pkg, dep_kinds: kinds } of nodes.get(id).deps) {
      if (kinds.some(({ kind }) => kind === null) && linked(pkg)) waiting.push(pkg);
    }
  }
  seen.delete(metadata.resolve.root);
  return [...seen].map((id) => {
    const { name, version, license, manifest_path: manifest, repository, authors } = packages.get(id);
    return {
      name, version, licence: license, folder: dirname(manifest), authors: authors.join(", ") || `the ${name} authors`,
      source: license.includes("MPL-2.0") ? `unmodified; source: https://crates.io/crates/${name}/${version}` : repository,
      texts: name.startsWith("webview2-com") ? [text(join(extra, "webview2-com.txt"))] : undefined,
    };
  });
}

function clientPackages() {
  const { packages } = JSON.parse(text(join(client, "package-lock.json")));
  return Object.entries(packages)
    .filter(([path, entry]) => path && !entry.dev && !entry.devOptional && !entry.link)
    .flatMap(([path, entry]) => {
      const folder = join(client, path);
      if (!existsSync(folder)) {
        if (entry.optional) return [];
        throw new Error(`${path} is not installed; run npm ci in client/`);
      }
      const own = JSON.parse(text(join(folder, "package.json")));
      const author = own.author?.name ?? own.author ?? `the ${own.name} authors`;
      return [{ name: own.name, version: own.version, licence: entry.license ?? own.license, folder, authors: author }];
    });
}

/** Files the client delivers next to its scripts, with their own notices. */
function clientFiles() {
  const place = join(client, "public");
  return readdirSync(place, { recursive: true })
    .map(String)
    .filter((path) => (isNotice(path.split(/[\\/]/).at(-1)) || /(-LICENSE|-COPYING|OFL\.txt|Notices\.txt|LICENSES\.txt|NOTICE\.md)$/i.test(path))
      && statSync(join(place, path)).isFile())
    .sort()
    .map((path) => ({ title: path.replaceAll("\\", "/"), body: text(join(place, path)) }));
}

export function collect() {
  const bodies = new Map();
  const add = (title, body) => bodies.set(body, [...(bodies.get(body) ?? []), title]);
  const sections = { crates: crates(), packages: clientPackages() };
  for (const entry of [...sections.crates, ...sections.packages]) {
    const { name, version, licence, folder, authors } = entry;
    if (TERMS[name]) {
      entry.licence = `terms of its maker, ${TERMS[name]}`;
      continue;
    }
    if (!licence || !accepted(licence)) throw new Error(`${name} ${version} has the licence ${licence}, which is not accepted.`);
    const own = entry.texts ?? ownTexts(folder);
    for (const body of own.length ? own : standardTexts(name, folder, licence, authors)) add(`${name} ${version}`, body);
  }
  for (const [title, file] of [
    ["Microsoft WebView2 loader", "webview2-loader.txt"],
    ["Google Protocol Buffers", "google-protobuf.txt"],
    ["Manrope", "font-manrope.txt"],
    ["JetBrains Mono", "font-jetbrainsmono.txt"],
    ["Source Code Pro", "font-sourcecodepro.txt"],
  ]) add(title, text(join(extra, file)));
  for (const { title, body } of clientFiles()) add(`client/${title}`, body);
  const sysroot = execFileSync("rustc", ["--print", "sysroot"], { cwd: crate, encoding: "utf8" }).trim();
  const rust = join(sysroot, "share", "doc", "rust", "licenses");
  if (!existsSync(rust)) throw new Error(`Rust's own licences are missing from ${rust}`);
  for (const file of ["Apache-2.0.txt", "MIT.txt"]) add("The Rust standard library", text(join(rust, file)));
  return { ...sections, bodies };
}

function write(output) {
  const { crates: rust, packages, bodies } = collect();
  const line = ({ name, version, licence, source }) => `  ${name} ${version} - ${licence}${source ? ` - ${source}` : ""}`;
  const list = (entries) => [...new Set(entries.map(line))].sort().join("\n");
  const rule = "=".repeat(78);
  const parts = [
    "HiChat! contains the following work of others.",
    `Rust crates:\n\n${list(rust)}`,
    `Packages of the user interface:\n\n${list(packages)}`,
    "Their licences and notices follow.",
    ...[...bodies].map(([body, titles]) => `${rule}\n${[...new Set(titles)].join(", ")}\n${rule}\n\n${body}`),
  ];
  writeFileSync(output, `${parts.join("\n\n")}\n`);
  console.log(`${relative(process.cwd(), output)}: ${rust.length} crates, ${packages.length} packages, ${bodies.size} texts`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (!process.argv[2]) throw new Error("third-party-notices.mjs <output file>");
  write(resolve(process.argv[2]));
}
