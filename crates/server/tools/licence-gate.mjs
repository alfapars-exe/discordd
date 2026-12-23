#!/usr/bin/env node
/**
 * Licence gate for the shipped server binary (plan-v2 section 15.4).
 *
 *   node tools/licence-gate.mjs                  # the gate (CI runs this)
 *   node tools/licence-gate.mjs --offline        # the same, without network
 *   node tools/licence-gate.mjs --list           # also print every licence expression and its verdict
 *   node tools/licence-gate.mjs --self-test      # rules against fake metadata; runs no cargo
 *   node tools/licence-gate.mjs --metadata-dir D # read D/<triple>.json instead of running cargo
 *   node tools/licence-gate.mjs --offline --notices [OUT]
 *                                                # write the notice file (THIRD-PARTY-NOTICES), or list the
 *                                                # crates whose licence texts are missing and write nothing
 *   node tools/licence-gate.mjs --offline --check
 *                                                # only rule 4
 *
 * For each shipped triple it runs
 *   cargo metadata --locked [--offline] --format-version 1 --filter-platform <triple>
 * in crates/server and walks resolve.nodes from the root package along edges
 * that have a dep_kinds entry of kind null (normal). Dev and build edges are
 * not followed: they are not linked into the binary. The root package itself
 * (hichat-server, AGPL-3.0-only) is not checked. Proc-macro crates reached by
 * normal edges are counted although they run only at compile time: this errs
 * on the side of checking too much.
 *
 * It fails (exit 1) on:
 *  1. a shipped crate whose licence expression is not satisfied by ALLOWED.
 *     Expressions are SPDX: OR, AND, WITH and parentheses; WITH binds tightest,
 *     then AND, then OR. The legacy slash form `MIT/Apache-2.0` means OR.
 *     Operators must be upper case; anything that does not parse fails.
 *  2. a shipped crate with no `license` field, unless it is listed in
 *     third-party/licence-overrides.toml with a reviewed licence (which is then
 *     checked like rule 1) and a source for its text.
 *  3. a FORBIDDEN crate name, or a crate with a `links` key outside
 *     REVIEWED_LINKS, anywhere in the normal or build graph of a shipped
 *     triple. Build edges count here, which is stricter than "shipped": a
 *     build-only aws-lc-sys would still compile C on the build machine.
 *  4. a THIRD-PARTY-NOTICES that is not what --notices writes now: a crate
 *     was added, removed or updated, or a text is missing. (Not checked with
 *     --metadata-dir, whose paths may be another machine's.)
 */
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const crateDir = join(here, "..");

export const TRIPLES = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"];

// Permissive licences only. Copyleft (GPL, LGPL, AGPL, MPL, EPL, CDDL, ...)
// and anything unknown fail; an OR group that also offers one of these passes
// on that alternative.
export const ALLOWED = new Set([
  "MIT",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Zlib",
  "Unicode-3.0",
  "CDLA-Permissive-2.0",
  "BSL-1.0",
  "0BSD",
]);

export const FORBIDDEN = new Set([
  "aws-lc-sys",
  "aws-lc-rs",
  "openssl-sys",
  "openssl",
  "native-tls",
  "webrtc-sys",
  "livekit",
  "libwebrtc",
  "opus",
  "audiopus_sys",
  "opus2",
]);

// `links` keys that were reviewed: ring's C and assembly (already in the
// server), and wasm-bindgen-shared (reachable on wasm targets only).
export const REVIEWED_LINKS = new Map([
  ["ring", "ring_core_0_17_14_"],
  ["wasm-bindgen-shared", "wasm_bindgen"],
]);

// ---------------------------------------------------------------- SPDX ----

function tokenize(expr) {
  const out = [];
  const re = /\s*(\(|\)|\/|[A-Za-z0-9.+:_-]+)\s*/y;
  let pos = 0;
  while (pos < expr.length) {
    re.lastIndex = pos;
    const m = re.exec(expr);
    if (!m) throw new Error(`unexpected character at ${pos} in ${JSON.stringify(expr)}`);
    out.push(m[1]);
    pos = re.lastIndex;
  }
  return out;
}

const OPS = new Set(["OR", "AND", "WITH", "/"]);

/** Parses an SPDX expression into {op, args} / {id} / {with: [id, exc]}. Throws on anything else. */
export function parseLicence(expr) {
  if (typeof expr !== "string" || expr.trim() === "") throw new Error("empty licence expression");
  const t = tokenize(expr);
  let i = 0;
  const peek = () => t[i];
  const isId = (s) => s !== undefined && !OPS.has(s) && s !== "(" && s !== ")";
  const lower = /^(or|and|with)$/i;
  function atom() {
    const s = t[i];
    if (s === "(") {
      i++;
      const e = orExpr();
      if (t[i] !== ")") throw new Error(`missing ')' in ${JSON.stringify(expr)}`);
      i++;
      return e;
    }
    if (!isId(s)) throw new Error(`expected a licence id at token ${i} in ${JSON.stringify(expr)}`);
    if (lower.test(s)) throw new Error(`operator must be upper case: ${JSON.stringify(s)} in ${JSON.stringify(expr)}`);
    i++;
    return { id: s };
  }
  function withExpr() {
    const a = atom();
    if (peek() === "WITH") {
      i++;
      const exc = t[i];
      if (!isId(exc) || !a.id) throw new Error(`bad WITH in ${JSON.stringify(expr)}`);
      i++;
      return { with: [a.id, exc] };
    }
    return a;
  }
  function andExpr() {
    const args = [withExpr()];
    while (peek() === "AND") {
      i++;
      args.push(withExpr());
    }
    return args.length === 1 ? args[0] : { op: "AND", args };
  }
  function orExpr() {
    const args = [andExpr()];
    while (peek() === "OR" || peek() === "/") {
      i++;
      args.push(andExpr());
    }
    return args.length === 1 ? args[0] : { op: "OR", args };
  }
  const e = orExpr();
  if (i !== t.length) throw new Error(`unexpected ${JSON.stringify(t[i])} in ${JSON.stringify(expr)}`);
  return e;
}

/** True when the expression is satisfied by the allowed set. Throws when it does not parse. */
export function licenceAllowed(expr, allowed = ALLOWED) {
  const ev = (n) => {
    if (n.id) return allowed.has(n.id);
    if (n.with) return allowed.has(`${n.with[0]} WITH ${n.with[1]}`);
    if (n.op === "AND") return n.args.every(ev);
    return n.args.some(ev);
  };
  return ev(parseLicence(expr));
}

// ---------------------------------------------------------- the graph ----

function isNormal(dep) {
  return (dep.dep_kinds || []).some((k) => k.kind === null);
}
function isNormalOrBuild(dep) {
  return (dep.dep_kinds || []).some((k) => k.kind === null || k.kind === "build");
}

function reach(meta, follow) {
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  const root = meta.resolve.root;
  if (!root) throw new Error("cargo metadata has no resolve.root");
  const seen = new Set([root]);
  const queue = [root];
  while (queue.length) {
    const n = nodes.get(queue.shift());
    if (!n) continue;
    for (const d of n.deps) {
      if (follow(d) && !seen.has(d.pkg)) {
        seen.add(d.pkg);
        queue.push(d.pkg);
      }
    }
  }
  seen.delete(root);
  return seen;
}

/** The ids of the packages linked into the binary for this (platform-filtered) metadata. */
export function shippedIds(meta) {
  return reach(meta, isNormal);
}

/** Parses the minimal TOML of licence-overrides.toml: [name] tables with licence = "..." and source = "...". */
export function parseOverrides(text) {
  const out = new Map();
  let cur = null;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.replace(/#.*$/, "").trim();
    if (!line) continue;
    let m = line.match(/^\[\s*"?([A-Za-z0-9_.-]+)"?\s*\]$/);
    if (m) {
      cur = { licence: null, source: null };
      out.set(m[1], cur);
      continue;
    }
    m = line.match(/^(licence|source)\s*=\s*"([^"]*)"$/);
    if (m && cur) {
      cur[m[1]] = m[2];
      continue;
    }
    throw new Error(`licence-overrides.toml: cannot read line ${JSON.stringify(raw)}`);
  }
  return out;
}

/**
 * Checks one triple's metadata. Returns {shipped, failures, expressions}:
 * shipped is the list of packages, failures a list of texts, expressions a
 * Map expression -> {ok, crates}.
 */
export function checkMetadata(meta, overrides = new Map()) {
  const pkgs = new Map(meta.packages.map((p) => [p.id, p]));
  const failures = [];
  const expressions = new Map();
  const shipped = [...shippedIds(meta)].map((id) => pkgs.get(id)).filter(Boolean);
  for (const p of shipped) {
    const tag = `${p.name} ${p.version}`;
    let expr = p.license;
    if (expr === null || expr === undefined || expr === "") {
      const o = overrides.get(p.name);
      if (!o || !o.licence || !o.source) {
        failures.push(`${tag}: no licence field${p.license_file ? ` (license-file ${p.license_file})` : ""} and no reviewed entry in third-party/licence-overrides.toml`);
        continue;
      }
      expr = o.licence;
    }
    let ok;
    try {
      ok = licenceAllowed(expr);
    } catch (e) {
      ok = false;
      failures.push(`${tag}: licence ${JSON.stringify(expr)} does not parse: ${e.message}`);
    }
    if (ok === false && !failures.some((f) => f.startsWith(`${tag}: licence`))) {
      failures.push(`${tag}: licence ${JSON.stringify(expr)} is not satisfied by the allowed set`);
    }
    const e = expressions.get(expr) || { ok, crates: [] };
    e.crates.push(tag);
    expressions.set(expr, e);
  }
  for (const id of reach(meta, isNormalOrBuild)) {
    const p = pkgs.get(id);
    if (!p) continue;
    const tag = `${p.name} ${p.version}`;
    if (FORBIDDEN.has(p.name)) failures.push(`${tag}: forbidden crate in the graph`);
    if (p.links && REVIEWED_LINKS.get(p.name) !== p.links) failures.push(`${tag}: links = ${JSON.stringify(p.links)} is not in the reviewed set`);
  }
  return { shipped, failures, expressions };
}

function cargoMetadata(triple, offline) {
  const args = ["metadata", "--locked", "--format-version", "1", "--filter-platform", triple];
  if (offline) args.splice(2, 0, "--offline");
  const r = spawnSync("cargo", args, { cwd: crateDir, encoding: "utf8", maxBuffer: 512 * 1024 * 1024 });
  if (r.error) throw r.error;
  if (r.status !== 0) throw new Error(`cargo ${args.join(" ")} failed:\n${r.stderr}`);
  return JSON.parse(r.stdout);
}

function loadOverrides() {
  const f = join(crateDir, "third-party", "licence-overrides.toml");
  return existsSync(f) ? parseOverrides(readFileSync(f, "utf8")) : new Map();
}

// ------------------------------------------------------------- notices ----

const LICENCE_FILE = /^((un)?licen[cs]e|copying|notice|copyright|authors)([-._].*)?$/i;
const NOTICES = join(crateDir, "THIRD-PARTY-NOTICES");
const byCode = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

// Crates that ship no licence text and are parts of a repository whose main
// crate does. sameVersion: released together with it.
export const PARENTS = new Map([
  ...["crypto", "datachannel", "dtls", "ice", "interceptor", "mdns", "media", "rtcp", "rtp", "sctp", "sdp", "shared", "srtp", "stun", "turn"].map((n) => [`rtc-${n}`, { parent: "rtc", sameVersion: true }]),
  // A proc-macro: it runs at compile time and is not in the binary.
  ["asn1-rs-impl", { parent: "asn1-rs", sameVersion: false }],
]);

/** Licence and notice files below a directory, those of code vendored inside a crate included, as sorted paths; with `all`, every file. */
function textsIn(dir, all = false) {
  if (!existsSync(dir)) return [];
  const files = [];
  const walk = (d) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      if (e.isDirectory()) {
        if (e.name !== "target" && e.name !== ".git") walk(join(d, e.name));
        // REUSE layout (crc-catalog): one text per licence under LICENSES/.
      } else if (e.isFile() && (all || /[\\/]LICENSES$/.test(d) || (LICENCE_FILE.test(e.name) && !/\.(rs|go|js|py|sh)$/i.test(e.name)))) files.push(relative(dir, join(d, e.name)).replace(/\\/g, "/"));
    }
  };
  walk(dir);
  return files.sort(byCode);
}

/** {dir, files} of a crate: from its source, else from third-party/<name>-<version>/ or third-party/<name>/. */
function licenceFiles(p) {
  for (const dir of [dirname(p.manifest_path), join(crateDir, "third-party", `${p.name}-${p.version}`), join(crateDir, "third-party", p.name)]) {
    const files = textsIn(dir);
    // The crate's own: AUTHORS, a NOTICE or the licence of code vendored
    // deeper inside is not one.
    if (files.some((f) => /^((un)?licen[cs]e|copying)[^/]*$/i.test(f) || /^LICENSES\/[^/]+$/.test(f))) return { dir, files };
  }
  return null;
}

/** The crate whose texts cover `p` by PARENTS, or null. Throws when the pairing no longer holds. */
export function parentOf(p, shipped) {
  const rule = PARENTS.get(p.name);
  if (!rule) return null;
  const repo = (x) => (x.repository || "").replace(/(\.git)?\/*$/, "");
  const of = shipped.filter((x) => x.name === rule.parent && repo(x) && repo(x) === repo(p) && (!rule.sameVersion || x.version === p.version));
  const ids = (x) => (x.license || "").split(/\s+OR\s+|\//).sort().join();
  if (of.length !== 1 || ids(of[0]) !== ids(p)) throw new Error(`${p.name} ${p.version}: its parent crate ${rule.parent} has another repository, version or licence now`);
  return of[0];
}

/** The text of the notice file, or null when a crate has no licence text. */
export function noticesText(metas, overrides, components = []) {
  const all = new Map();
  for (const meta of metas) {
    const pkgs = new Map(meta.packages.map((p) => [p.id, p]));
    for (const id of shippedIds(meta)) all.set(id, pkgs.get(id));
  }
  const list = [...all.values()].sort((a, b) => byCode(a.name, b.name) || byCode(a.version, b.version));
  const own = new Map(list.map((p) => [p, licenceFiles(p)]));
  const parents = new Map(list.filter((p) => !own.get(p)).map((p) => [p, parentOf(p, list)]));
  const missing = [...parents].filter(([, parent]) => !parent || !own.get(parent)).map(([p]) => p);
  if (missing.length) {
    console.error(`licence-gate: no licence text for ${missing.length} shipped crate(s); put the upstream texts in crates/server/third-party/<name>/ and run again:`);
    for (const p of missing) console.error(`  ${p.name} ${p.version} (${p.license}) ${p.repository || ""}`);
    return null;
  }
  // Many crates ship the same text to the letter: each is printed once.
  const texts = new Map();
  const number = (file) => {
    const t = readFileSync(file, "utf8").replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n").replace(/[ \t]+$/gm, "").replace(/^\n+|\n+$/g, "");
    if (!texts.has(t)) texts.set(t, texts.size + 1);
    return texts.get(t);
  };
  const entry = (title, licence, source, dir, files, note) => {
    let e = `\n${title}\n  Licence: ${licence}\n`;
    if (source) e += `  Source: ${source}\n`;
    if (note) e += `  ${note}\n`;
    for (const f of files) e += `  ${f}: text ${number(dir ? join(dir, f) : f)}\n`;
    return e;
  };
  let s = `THIRD-PARTY NOTICES

hichat-server is linked from the software below, for ${TRIPLES.join(" and ")}.
Each entry names its licence files; their texts follow the list, each once.
Crates that only run while the server is compiled (procedural macros) are
listed as well. Generated by crates/server/tools/licence-gate.mjs --notices
and checked by it in CI; do not edit.

==== Not crates ====
`;
  for (const c of components) {
    const at = resolve(crateDir, c.texts);
    const isDir = statSync(at).isDirectory();
    s += entry(c.name, c.licence, c.source, isDir ? at : dirname(at), isDir ? textsIn(at, true) : [relative(dirname(at), at)]);
  }
  s += "\n==== Crates ====\n";
  for (const p of list) {
    const parent = own.get(p) ? null : parents.get(p);
    const { dir, files } = own.get(parent || p);
    s += entry(`${p.name} ${p.version}`, p.license || overrides.get(p.name)?.licence, p.repository, dir, files, parent && `The crate ships no licence file: these are ${parent.name} ${parent.version}'s, of the same repository.`);
  }
  s += "\n==== Texts ====\n";
  for (const [t, n] of texts) s += `\n---- text ${n} ----\n\n${t}\n`;
  return s;
}

function writeNotices(out, metas, overrides, components) {
  const text = noticesText(metas, overrides, components);
  if (text === null) return false;
  writeFileSync(out, text);
  return true;
}

/** Rule 4. Returns the failure, or null. */
export function checkNotices(file, metas, overrides, components) {
  const text = noticesText(metas, overrides, components);
  if (text === null) return "a licence text is missing";
  const have = existsSync(file) ? readFileSync(file, "utf8").replace(/\r\n/g, "\n") : null;
  if (have === text) return null;
  if (have === null) return `${file} does not exist`;
  const [a, b] = [have.split("\n"), text.split("\n")];
  const i = b.findIndex((l, n) => l !== a[n]);
  return `THIRD-PARTY-NOTICES is out of date (line ${i + 1}: ${JSON.stringify(a[i] ?? null)}, now ${JSON.stringify(b[i] ?? null)}); run node tools/licence-gate.mjs --offline --notices`;
}

/** The recorded standard library texts are those of the toolchain that builds the image. */
export function stdVersionFailure(dockerfile, copyright) {
  const image = /^FROM (?:--\S+ )*rust:(\d+\.\d+\.\d+)-/m.exec(dockerfile)?.[1];
  const texts = /rustc (\d+\.\d+\.\d+) /.exec(copyright)?.[1];
  return image && image === texts ? null : `Dockerfile.rust builds with Rust ${image}, third-party/rust-std has the texts of ${texts}`;
}

// ----------------------------------------------------------- self-test ----

function fakeMeta(pkgs, edges) {
  // pkgs: [name, licence, extra?]; edges: [from, to, kinds]; "root" is the root package.
  const id = (n) => `fake#${n}@1.0.0`;
  const all = [["root", "AGPL-3.0-only"], ...pkgs];
  return {
    packages: all.map(([n, l, extra]) => ({ id: id(n), name: n, version: "1.0.0", license: l, license_file: null, links: null, manifest_path: `/fake/${n}/Cargo.toml`, ...(extra || {}) })),
    resolve: {
      root: id("root"),
      nodes: all.map(([n]) => ({
        id: id(n),
        deps: edges.filter((e) => e[0] === n).map(([, to, kinds]) => ({ name: to, pkg: id(to), dep_kinds: kinds.map((k) => (typeof k === "string" || k === null ? { kind: k, target: null } : k)) })),
      })),
    },
  };
}

function selfTest() {
  const results = [];
  const t = (name, fn) => {
    try {
      fn();
      results.push([true, name]);
    } catch (e) {
      results.push([false, `${name}: ${e.message}`]);
    }
  };
  const eq = (a, b, msg) => {
    if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${msg || ""} expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
  };
  const throws = (fn) => {
    let threw = false;
    try {
      fn();
    } catch {
      threw = true;
    }
    if (!threw) throw new Error("expected an error");
  };

  // Expressions.
  t("'MIT/Apache-2.0' passes", () => eq(licenceAllowed("MIT/Apache-2.0"), true));
  t("'Apache-2.0 AND ISC' passes (ring)", () => eq(licenceAllowed("Apache-2.0 AND ISC"), true));
  t("'(MIT OR Apache-2.0) AND Unicode-3.0' passes", () => eq(licenceAllowed("(MIT OR Apache-2.0) AND Unicode-3.0"), true));
  t("'Unlicense OR MIT' passes on MIT", () => eq(licenceAllowed("Unlicense OR MIT"), true));
  t("'MIT OR Apache-2.0 OR LGPL-2.1-or-later' passes on MIT", () => eq(licenceAllowed("MIT OR Apache-2.0 OR LGPL-2.1-or-later"), true));
  t("'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT' passes", () => eq(licenceAllowed("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"), true));
  t("'Apache-2.0 WITH LLVM-exception' alone passes", () => eq(licenceAllowed("Apache-2.0 WITH LLVM-exception"), true));
  t("'GPL-2.0 WITH Classpath-exception-2.0' fails", () => eq(licenceAllowed("GPL-2.0 WITH Classpath-exception-2.0"), false));
  t("'GPL-3.0' fails", () => eq(licenceAllowed("GPL-3.0"), false));
  t("'MPL-2.0' fails", () => eq(licenceAllowed("MPL-2.0"), false));
  t("'MIT AND GPL-3.0' fails", () => eq(licenceAllowed("MIT AND GPL-3.0"), false));
  t("'MIT AND (GPL-3.0 OR Apache-2.0)' passes", () => eq(licenceAllowed("MIT AND (GPL-3.0 OR Apache-2.0)"), true));
  t("AND binds tighter than OR: 'GPL-3.0 OR MIT AND ISC' passes", () => eq(licenceAllowed("GPL-3.0 OR MIT AND ISC"), true));
  t("AND binds tighter than OR: 'MIT AND GPL-3.0 OR LGPL-3.0' fails", () => eq(licenceAllowed("MIT AND GPL-3.0 OR LGPL-3.0"), false));
  t("WITH binds tighter than AND", () => eq(parseLicence("ISC AND Apache-2.0 WITH LLVM-exception"), { op: "AND", args: [{ id: "ISC" }, { with: ["Apache-2.0", "LLVM-exception"] }] }));
  t("lower-case 'MIT or Apache-2.0' is refused", () => throws(() => parseLicence("MIT or Apache-2.0")));
  t("unbalanced parentheses are refused", () => throws(() => parseLicence("(MIT OR Apache-2.0")));
  t("empty expression is refused", () => throws(() => parseLicence("")));
  t("dangling operator is refused", () => throws(() => parseLicence("MIT OR")));

  // Graphs.
  const base = [["a", "MIT/Apache-2.0"], ["ring", "Apache-2.0 AND ISC", { links: "ring_core_0_17_14_" }]];
  const baseEdges = [["root", "a", [null]], ["a", "ring", [null]]];
  t("a clean graph passes", () => {
    const r = checkMetadata(fakeMeta(base, baseEdges));
    eq(r.failures, []);
    eq(r.shipped.map((p) => p.name).sort(), ["a", "ring"]);
  });
  t("the root package (AGPL) is not counted", () => eq(checkMetadata(fakeMeta(base, baseEdges)).shipped.some((p) => p.name === "root"), false));
  t("an aws-lc-sys dependency fails", () => {
    const r = checkMetadata(fakeMeta([...base, ["aws-lc-sys", "ISC AND (Apache-2.0 OR ISC) AND OpenSSL", { links: "aws_lc_0_30_0" }]], [...baseEdges, ["a", "aws-lc-sys", [null]]]));
    eq(r.failures.some((f) => f.startsWith("aws-lc-sys 1.0.0: forbidden")), true, "forbidden:");
  });
  t("a build-only aws-lc-sys still fails (forbidden names cover build edges)", () => {
    const r = checkMetadata(fakeMeta([...base, ["aws-lc-sys", "ISC"]], [...baseEdges, ["a", "aws-lc-sys", ["build"]]]));
    eq(r.failures.some((f) => f.includes("forbidden")), true);
  });
  t("a GPL-3.0 crate fails", () => {
    const r = checkMetadata(fakeMeta([...base, ["gpl", "GPL-3.0"]], [...baseEdges, ["root", "gpl", [null]]]));
    eq(r.failures, ["gpl 1.0.0: licence \"GPL-3.0\" is not satisfied by the allowed set"]);
  });
  t("a crate without a licence fails", () => {
    const r = checkMetadata(fakeMeta([...base, ["nolic", null]], [...baseEdges, ["a", "nolic", [null]]]));
    eq(r.failures.length, 1);
    eq(r.failures[0].startsWith("nolic 1.0.0: no licence field"), true);
  });
  t("a crate without a licence passes with a reviewed override", () => {
    const o = parseOverrides('[nolic]\nlicence = "MIT"\nsource = "upstream LICENSE at tag v1"\n');
    eq(checkMetadata(fakeMeta([...base, ["nolic", null]], [...baseEdges, ["a", "nolic", [null]]]), o).failures, []);
  });
  t("an override with a GPL licence still fails", () => {
    const o = parseOverrides('[nolic]\nlicence = "GPL-3.0"\nsource = "x"\n');
    eq(checkMetadata(fakeMeta([...base, ["nolic", null]], [...baseEdges, ["a", "nolic", [null]]]), o).failures.length, 1);
  });
  t("a build-only GPL crate is not counted as shipped", () => {
    const r = checkMetadata(fakeMeta([...base, ["gplbuild", "GPL-3.0"]], [...baseEdges, ["a", "gplbuild", ["build"]]]));
    eq(r.failures, []);
    eq(r.shipped.some((p) => p.name === "gplbuild"), false);
  });
  t("a dev-only GPL crate is not counted as shipped", () => {
    const r = checkMetadata(fakeMeta([...base, ["gpldev", "GPL-3.0"]], [...baseEdges, ["root", "gpldev", ["dev"]]]));
    eq(r.failures, []);
  });
  t("a normal dependency of a build-only crate is not counted", () => {
    const r = checkMetadata(fakeMeta([...base, ["b", "MIT"], ["gplofbuild", "GPL-3.0"]], [...baseEdges, ["a", "b", ["build"]], ["b", "gplofbuild", [null]]]));
    eq(r.failures, []);
  });
  t("a crate on both a build and a normal edge is counted", () => {
    const r = checkMetadata(fakeMeta([...base, ["gplboth", "GPL-3.0"]], [...baseEdges, ["a", "gplboth", ["build"]], ["root", "gplboth", [null]]]));
    eq(r.failures.length, 1);
  });
  t("an other-target crate (in packages, no edge after --filter-platform) is not counted", () => {
    // cargo metadata --filter-platform drops the edge to a crate of another
    // target; the package may still be listed. Model: listed, unreachable.
    const r = checkMetadata(fakeMeta([...base, ["winapi-x86_64-pc-windows-gnu", "GPL-3.0", { links: "x" }]], baseEdges));
    eq(r.failures, []);
    eq(r.shipped.length, 2);
  });
  t("an unreviewed links key fails", () => {
    const r = checkMetadata(fakeMeta([...base, ["csys", "MIT", { links: "foo" }]], [...baseEdges, ["a", "csys", [null]]]));
    eq(r.failures, ['csys 1.0.0: links = "foo" is not in the reviewed set']);
  });
  t("ring with another links value fails", () => {
    const r = checkMetadata(fakeMeta([["ring", "Apache-2.0 AND ISC", { links: "ring_core_9" }]], [["root", "ring", [null]]]));
    eq(r.failures.length, 1);
  });
  t("an unparsable licence fails", () => {
    const r = checkMetadata(fakeMeta([["x", "MIT or Apache-2.0"]], [["root", "x", [null]]]));
    eq(r.failures.length, 1);
    eq(r.failures[0].includes("does not parse"), true);
  });

  // The notice writer refuses when a crate ships no licence text.
  t("--notices writes nothing while a licence text is missing", () => {
    const dir = mkdtempSync(join(tmpdir(), "licence-gate-"));
    try {
      mkdirSync(join(dir, "a"));
      writeFileSync(join(dir, "a", "LICENSE-MIT"), "MIT text");
      mkdirSync(join(dir, "b"));
      const meta = fakeMeta([["a", "MIT", { manifest_path: join(dir, "a", "Cargo.toml") }], ["b", "MIT", { manifest_path: join(dir, "b", "Cargo.toml") }]], [["root", "a", [null]], ["root", "b", [null]]]);
      const out = join(dir, "NOTICES.md");
      const err = console.error;
      console.error = () => {};
      let ok;
      try {
        ok = writeNotices(out, [meta], new Map());
      } finally {
        console.error = err;
      }
      eq(ok, false);
      eq(existsSync(out), false);
      writeFileSync(join(dir, "b", "LICENSE"), "b text");
      eq(writeNotices(out, [meta], new Map()), true);
      eq(readFileSync(out, "utf8").includes("\nb 1.0.0\n"), true);
      // The check accepts what was written, with either line ending, and
      // refuses a missing, changed or outdated file.
      eq(checkNotices(out, [meta], new Map()), null);
      writeFileSync(out, readFileSync(out, "utf8").replace(/\n/g, "\r\n"));
      eq(checkNotices(out, [meta], new Map()), null);
      eq(checkNotices(join(dir, "none"), [meta], new Map()).includes("does not exist"), true);
      writeFileSync(join(dir, "b", "LICENSE"), "another text");
      eq(checkNotices(out, [meta], new Map()).includes("out of date"), true);
      // Code vendored inside a crate brings its own text; equal texts are printed once.
      mkdirSync(join(dir, "b", "src", "inner"), { recursive: true });
      writeFileSync(join(dir, "b", "src", "inner", "LICENSE"), "MIT text\r\n");
      const both = noticesText([meta], new Map());
      eq(both.includes("src/inner/LICENSE: text 1"), true);
      eq(both.split("MIT text").length, 2);
      // Every file of a component counts, whatever its name.
      mkdirSync(join(dir, "std"));
      writeFileSync(join(dir, "std", "dep-LICENSE-MIT"), "a text of dep alone");
      eq(noticesText([meta], new Map(), [{ name: "std", licence: "MIT", source: "x", texts: join(dir, "std") }]).includes("a text of dep alone"), true);
      // A NOTICE, or the licence of vendored code, is not the crate's own.
      rmSync(join(dir, "b", "LICENSE"));
      writeFileSync(join(dir, "b", "NOTICE"), "b notice");
      console.error = () => {};
      try {
        eq(noticesText([meta], new Map()), null);
      } finally {
        console.error = err;
      }
      // A crate with only a REUSE LICENSES/ directory (crc-catalog) has its texts.
      mkdirSync(join(dir, "c", "LICENSES"), { recursive: true });
      writeFileSync(join(dir, "c", "LICENSES", "MIT.txt"), "c mit text");
      const meta2 = fakeMeta([["c", "MIT", { manifest_path: join(dir, "c", "Cargo.toml") }]], [["root", "c", [null]]]);
      eq(writeNotices(out, [meta2], new Map()), true);
      eq(readFileSync(out, "utf8").includes("c mit text"), true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  t("a crate of PARENTS takes the parent's texts only while both match", () => {
    const x = (name, version, repository, license = "MIT/Apache-2.0") => ({ name, version, repository, license });
    const rtc = x("rtc", "0.21.5", "https://github.com/webrtc-rs/rtc");
    const ice = x("rtc-ice", "0.21.5", "https://github.com/webrtc-rs/rtc.git", "Apache-2.0 OR MIT");
    eq(parentOf(ice, [ice, rtc]), rtc);
    eq(parentOf(x("other", "1.0.0", "r"), [rtc]), null);
    throws(() => parentOf({ ...ice, version: "0.22.0" }, [rtc]));
    throws(() => parentOf({ ...ice, repository: "https://github.com/a/fork" }, [rtc]));
    throws(() => parentOf({ ...ice, license: "ISC" }, [rtc]));
    throws(() => parentOf(ice, [ice]));
  });
  t("the standard library's texts must be the image toolchain's", () => {
    eq(stdVersionFailure("FROM node:26\nFROM rust:1.99.1-bookworm AS backend\n", "of rustc 1.99.1 (abc)"), null);
    eq(stdVersionFailure("FROM rust:2.0.0-bookworm\n", "of rustc 1.99.1 (abc)") !== null, true);
    eq(stdVersionFailure("", "") !== null, true);
  });

  let failed = 0;
  for (const [ok, name] of results) {
    console.log(`${ok ? "ok  " : "FAIL"} ${name}`);
    if (!ok) failed++;
  }
  console.log(`self-test: ${results.length - failed} passed, ${failed} failed`);
  return failed === 0;
}

// ---------------------------------------------------------------- main ----

function main(argv) {
  if (argv.includes("--self-test")) return selfTest() ? 0 : 1;
  const offline = argv.includes("--offline");
  const list = argv.includes("--list");
  const mdIdx = argv.indexOf("--metadata-dir");
  const metaDir = mdIdx >= 0 ? resolve(argv[mdIdx + 1]) : null;
  const nIdx = argv.indexOf("--notices");
  const noticesOut = nIdx < 0 ? null : argv[nIdx + 1] && !argv[nIdx + 1].startsWith("--") ? resolve(argv[nIdx + 1]) : NOTICES;
  const checkOnly = argv.includes("--check");
  const overrides = loadOverrides();
  let failed = false;
  const metas = [];
  for (const triple of TRIPLES) {
    const meta = metaDir ? JSON.parse(readFileSync(join(metaDir, `${triple}.json`), "utf8")) : cargoMetadata(triple, offline);
    metas.push(meta);
    if (checkOnly) continue;
    const r = checkMetadata(meta, overrides);
    console.log(`licence-gate: ${triple}: ${r.shipped.length} shipped crates, ${r.expressions.size} distinct licence expressions, ${r.failures.length} failure(s)`);
    if (list) {
      for (const [expr, e] of [...r.expressions].sort((a, b) => a[0].localeCompare(b[0]))) {
        console.log(`  ${e.ok ? "allow" : "DENY "} ${JSON.stringify(expr)} (${e.crates.length}): ${e.crates.join(", ")}`);
      }
    }
    for (const f of r.failures) console.log(`  FAIL ${f}`);
    if (r.failures.length) failed = true;
  }
  if (!failed && !metaDir) {
    const components = JSON.parse(readFileSync(join(crateDir, "third-party", "components.json"), "utf8"));
    if (noticesOut && !writeNotices(noticesOut, metas, overrides, components)) failed = true;
    const std = stdVersionFailure(readFileSync(join(crateDir, "..", "..", "Dockerfile.rust"), "utf8"), readFileSync(join(crateDir, "third-party", "rust-std", "COPYRIGHT.txt"), "utf8"));
    for (const f of [std, noticesOut ? null : checkNotices(NOTICES, metas, overrides, components)]) {
      if (!f) continue;
      console.log(`  FAIL ${f}`);
      failed = true;
    }
    if (!failed) console.log(`licence-gate: THIRD-PARTY-NOTICES ${noticesOut ? "written" : "is current"}`);
  }
  console.log(failed ? "licence-gate: FAILED" : "licence-gate: passed");
  return failed ? 1 : 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
