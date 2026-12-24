#!/usr/bin/env node
/**
 * Feature-surface inventory: the "no feature loss" guard for the migration.
 *
 *   node scripts/parity-inventory.mjs --write   # refresh implementation/parity/baseline.json
 *   node scripts/parity-inventory.mjs --check   # fail if a baseline surface disappeared
 *
 * It lists, mechanically from source, every user-visible or contract surface:
 * client routes, settings targets, React components, server HTTP routes,
 * WebSocket ops, Electron IPC channels, mobile native plugins and i18n keys.
 * Each one must either still exist, or be listed in
 * implementation/parity/exceptions.json with where it moved (`movedTo`) or why
 * it was retired (`retired`, which needs the maintainer's approval).
 *
 * A surface still existing does not prove it works: behaviour is covered by
 * tests and by implementation/coverage.json. This only catches silent removal.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const parityDir = path.join(root, "implementation", "parity");
const baselineFile = path.join(parityDir, "baseline.json");
const exceptionsFile = path.join(parityDir, "exceptions.json");
const args = new Set(process.argv.slice(2));

const read = (rel) => fs.readFileSync(path.join(root, rel), "utf8");
const exists = (rel) => fs.existsSync(path.join(root, rel));
const posix = (p) => p.split(path.sep).join("/");

function walk(dir, filter, out = []) {
  const abs = path.join(root, dir);
  if (!fs.existsSync(abs)) return out;
  for (const entry of fs.readdirSync(abs, { withFileTypes: true })) {
    if (entry.name === "node_modules" || entry.name.startsWith(".")) continue;
    const rel = posix(path.join(dir, entry.name));
    if (entry.isDirectory()) walk(rel, filter, out);
    else if (filter(rel)) out.push(rel);
  }
  return out;
}
// Code-unit order, the same as the default sort, written out so it is explicit.
const byCodeUnit = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const uniqueSorted = (values) => [...new Set(values)].sort(byCodeUnit);
const isTest = (rel) => /\.(test|spec)\.[cm]?[jt]sx?$/.test(rel) || rel.includes("/test/") || rel.includes("/__tests__/");

function clientRoutes() {
  return uniqueSorted([...read("client/src/App.tsx").matchAll(/path="([^"]+)"/g)].map((m) => m[1]));
}

function settingsTargets() {
  const src = read("client/src/components/settings/settingsNavigation.ts");
  return uniqueSorted([...src.matchAll(/id: "([a-z0-9-]+)"/g)].map((m) => m[1]));
}

function components() {
  return walk("client/src/components", (rel) => rel.endsWith(".tsx") && !isTest(rel))
    .map((rel) => rel.replace(/^client\/src\/components\//, "").replace(/\.tsx$/, ""))
    .sort(byCodeUnit);
}

function serverRoutes() {
  const golden = read("server/testdata/routes.golden").split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  // Registered outside initRoutes (see server/main.go and routes_static.go);
  // routes.golden does not lock these.
  const outside = ["GET /api/health", "GET /api/ready", "GET /api/version", "GET / (SPA and static)", "music worker sockets", "debug pprof (HICHAT_PPROF)"];
  return uniqueSorted([...golden, ...outside]);
}

function wsOps() {
  const files = walk("server/ws", (rel) => /\/event[^/]*\.go$/.test(rel) && !rel.endsWith("_test.go"));
  return uniqueSorted(files.flatMap((rel) => [...read(rel).matchAll(/\bOp[A-Za-z0-9]+\s*=\s*"([^"]+)"/g)].map((m) => m[1])));
}

function electronIpc() {
  if (!exists("electron/preload.ts")) return [];
  const src = read("electron/preload.ts");
  return uniqueSorted([...src.matchAll(/ipcRenderer\.(?:invoke|send|sendSync|on|once)\(\s*"([^"]+)"/g)].map((m) => m[1]));
}

function electronApi() {
  if (!exists("client/src/platform/desktopApi.ts")) return [];
  const src = read("client/src/platform/desktopApi.ts");
  const start = src.indexOf("interface DesktopAPI");
  if (start < 0) return [];
  const body = src.slice(start, src.indexOf("\n}", start));
  return uniqueSorted([...body.matchAll(/^\s{2}([a-zA-Z0-9_]+)\??\s*[:(]/gm)].map((m) => m[1]));
}

function mobileNative() {
  const android = walk("client/android/app/src/main", (rel) => /\.(java|kt)$/.test(rel));
  const ios = walk("client/ios/App", (rel) => rel.endsWith(".swift") && !rel.includes("/Pods/") && !rel.includes("Tests/"));
  return uniqueSorted([...android, ...ios].map((rel) => rel.replace(/^client\//, "")));
}

function i18nKeys() {
  const out = {};
  for (const lang of ["en", "tr"]) {
    const dir = `client/src/i18n/locales/${lang}`;
    const keys = [];
    for (const rel of walk(dir, (r) => r.endsWith(".json"))) {
      const ns = path.basename(rel, ".json");
      const flatten = (obj, prefix) => {
        for (const [k, v] of Object.entries(obj)) {
          const key = prefix ? `${prefix}.${k}` : k;
          if (v && typeof v === "object") flatten(v, key);
          else keys.push(`${ns}:${key}`);
        }
      };
      flatten(JSON.parse(read(rel)), "");
    }
    out[lang] = keys.sort(byCodeUnit);
  }
  return out;
}

function inventory() {
  const i18n = i18nKeys();
  return {
    schema: 1,
    note: "Generated by scripts/parity-inventory.mjs. Do not edit by hand.",
    surfaces: {
      clientRoutes: clientRoutes(),
      settingsTargets: settingsTargets(),
      components: components(),
      serverRoutes: serverRoutes(),
      wsOps: wsOps(),
      electronIpc: electronIpc(),
      electronApi: electronApi(),
      mobileNative: mobileNative(),
      i18nEn: i18n.en,
      i18nTr: i18n.tr,
    },
  };
}

function counts(inv) {
  return Object.fromEntries(Object.entries(inv.surfaces).map(([k, v]) => [k, v.length]));
}

const current = inventory();
if (args.has("--write")) {
  fs.mkdirSync(parityDir, { recursive: true });
  fs.writeFileSync(baselineFile, `${JSON.stringify({ ...current, generatedFrom: process.env.PARITY_SOURCE || "working tree" }, null, 1)}\n`);
  if (!fs.existsSync(exceptionsFile)) {
    fs.writeFileSync(exceptionsFile, `${JSON.stringify({
      note: "Baseline surfaces that are allowed to be missing. Each entry: { \"<kind>:<name>\": { \"movedTo\": \"...\" } } or { \"retired\": \"reason\", \"approvedBy\": \"maintainer\" }.",
      entries: {},
    }, null, 2)}\n`);
  }
  console.log(JSON.stringify(counts(current)));
  console.log(`wrote ${posix(path.relative(root, baselineFile))}`);
} else if (args.has("--check")) {
  const baseline = JSON.parse(fs.readFileSync(baselineFile, "utf8"));
  const exceptions = JSON.parse(fs.readFileSync(exceptionsFile, "utf8")).entries || {};
  const missing = [];
  const bad = [];
  for (const [kind, names] of Object.entries(baseline.surfaces)) {
    const now = new Set(current.surfaces[kind] || []);
    for (const name of names) {
      if (now.has(name)) continue;
      const exception = exceptions[`${kind}:${name}`];
      if (!exception) missing.push(`${kind}:${name}`);
      else if (!exception.movedTo && !(exception.retired && exception.approvedBy)) bad.push(`${kind}:${name}`);
    }
  }
  const added = Object.fromEntries(Object.entries(current.surfaces).map(([kind, names]) => {
    const before = new Set(baseline.surfaces[kind] || []);
    return [kind, names.filter((n) => !before.has(n)).length];
  }));
  console.log(JSON.stringify({ baseline: counts(baseline), current: counts(current), added }));
  if (bad.length) console.error(`Exceptions without movedTo or approved retirement:\n  ${bad.join("\n  ")}`);
  if (missing.length) console.error(`${missing.length} baseline surface(s) missing with no exception:\n  ${missing.slice(0, 200).join("\n  ")}`);
  if (missing.length || bad.length) process.exit(1);
  console.log("parity: every baseline surface is present or has an exception");
} else {
  console.log(JSON.stringify(counts(current)));
}
