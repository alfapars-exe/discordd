#!/usr/bin/env node
/**
 * HTTP contract runner. Language-neutral: it speaks only HTTP, so the same suites
 * run against the Go server today and the Rust server later.
 *
 *   node contract/run.mjs --base http://127.0.0.1:9090 --record   # write snapshots
 *   node contract/run.mjs --base http://127.0.0.1:9090            # compare with snapshots
 *
 * Options: --suites surface,auth   --snapshots contract/snapshots
 *          --dump dir (write what the server answered, for inspection)
 * Each suite needs a server on a FRESH database (no accounts yet); the auth suite
 * creates fixed usernames and fails on a database that already has them.
 */
import { mkdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { runSurface } from "./suites/surface.mjs";
import { runAuth } from "./suites/auth.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const opt = (name, fallback) => { const i = args.indexOf(`--${name}`); return i >= 0 ? args[i + 1] : fallback; };
const base = opt("base", "http://127.0.0.1:9090");
const record = args.includes("--record");
const snapshots = resolve(opt("snapshots", join(here, "snapshots")));
const golden = resolve(opt("golden", join(here, "..", "server", "testdata", "routes.golden")));
const suites = opt("suites", "surface,auth").split(",");
const dump = opt("dump", null);

/** Paths (a.b.c) where two records differ, so a diff names the field. */
function differences(a, b, prefix = "") {
  if (isDeepStrictEqual(a, b)) return [];
  if (a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b)) {
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].flatMap((k) => differences(a[k], b[k], prefix ? `${prefix}.${k}` : k));
  }
  return [`${prefix || "(root)"}: expected ${JSON.stringify(a)?.slice(0, 200)} got ${JSON.stringify(b)?.slice(0, 200)}`];
}

const SUITES = { surface: () => runSurface(base, golden), auth: () => runAuth(base) };

let failed = 0;
for (const name of suites) {
  if (!SUITES[name]) throw new Error(`unknown suite ${name}`);
  const actual = await SUITES[name]();
  const file = join(snapshots, `${name}.json`);
  if (dump) {
    mkdirSync(dump, { recursive: true });
    writeFileSync(join(dump, `${name}.json`), `${JSON.stringify(actual, null, 2)}\n`);
  }
  if (record) {
    mkdirSync(snapshots, { recursive: true });
    writeFileSync(file, `${JSON.stringify(actual, null, 2)}\n`);
    console.log(`recorded ${name}: ${Object.keys(actual).length} exchanges -> ${file}`);
    continue;
  }
  if (!existsSync(file)) throw new Error(`no snapshot ${file}; run with --record first`);
  const expected = JSON.parse(readFileSync(file, "utf8"));
  const names = new Set([...Object.keys(expected), ...Object.keys(actual)]);
  let diffs = 0;
  for (const key of names) {
    if (isDeepStrictEqual(expected[key], actual[key])) continue;
    diffs += 1;
    if (diffs <= 25) {
      console.log(`DIFF ${name} :: ${key}`);
      for (const line of differences(expected[key], actual[key]).slice(0, 6)) console.log(`  ${line}`);
    }
  }
  console.log(`${name}: ${names.size - diffs}/${names.size} exchanges match`);
  failed += diffs;
}
process.exitCode = failed ? 1 : 0;
