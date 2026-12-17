#!/usr/bin/env node
/**
 * HTTP contract runner. Language-neutral: it speaks only HTTP, so the same suites
 * run against the Go server today and the Rust server later.
 *
 *   node contract/run.mjs --base http://127.0.0.1:9090 --record   # write snapshots
 *   node contract/run.mjs --base http://127.0.0.1:9090            # compare with snapshots
 *
 * Options: --suites surface,auth   --snapshots contract/snapshots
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

const SUITES = { surface: () => runSurface(base, golden), auth: () => runAuth(base) };

let failed = 0;
for (const name of suites) {
  if (!SUITES[name]) throw new Error(`unknown suite ${name}`);
  const actual = await SUITES[name]();
  const file = join(snapshots, `${name}.json`);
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
      console.log(`  expected ${JSON.stringify(expected[key])?.slice(0, 600)}`);
      console.log(`  actual   ${JSON.stringify(actual[key])?.slice(0, 600)}`);
    }
  }
  console.log(`${name}: ${names.size - diffs}/${names.size} exchanges match`);
  failed += diffs;
}
process.exitCode = failed ? 1 : 0;
