/**
 * The move from Electron: a throwaway Electron profile with keys made by the
 * client's own code, the bridge's own export, and the shell's first start,
 * also when that is cut off in the middle.
 *
 *   npm ci && npm ci --prefix client
 *   cargo build --manifest-path crates/desktop/Cargo.toml
 *   node crates/desktop/e2e/move.mjs
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { Page, check, crate, children, dist, exited, finish, home, hooks, launch, listen, runStopped, start, temp, until } from "./harness.mjs";

const root = resolve(crate, "../..");
const made = join(temp, "made");
const old = join(temp, "HiChat!");
const file = join(old, "desktop-move.bin");
const stateFile = join(home, "move.json");
const state = () => (existsSync(stateFile) ? JSON.parse(readFileSync(stateFile, "utf8")).state : null);
const hash = () => createHash("sha256").update(readFileSync(file)).digest("hex");
// Beside node_modules, so that the compiled files find their packages.
const compiled = mkdtempSync(join(root, ".electron-tests-"));

const requests = [];
const server = await listen(async (request, response) => {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  requests.push({ url: request.url, cookie: request.headers.cookie, body: Buffer.concat(chunks).toString() });
  response.writeHead(200, { "Content-Type": "application/json" }).end("{}");
});

function reset(exported = true) {
  // Left by a check that failed.
  for (const child of children) if (child.exitCode === null) child.kill();
  for (const folder of [home, old, `${old}.moved`]) rmSync(folder, { recursive: true, force: true, maxRetries: 20, retryDelay: 300 });
  cpSync(made, old, { recursive: true, filter: (path) => exported || !path.endsWith("desktop-move.bin") });
}
const extra = (more = {}) => ({ HICHAT_DESKTOP_OLD_PROFILE: old, ...more });
const cut = async (point) => {
  const child = launch(undefined, extra({ HICHAT_DESKTOP_MOVE_STOP: point }));
  children.push(child);
  try {
    assert.equal(await exited(child), 9, child.log);
  } catch (error) {
    const page = await Page.connect();
    child.kill();
    throw new Error(`${point}: ${error.message}\n${await text(page)}`);
  }
};
const client = (page) => until("the client", () => page.run("return location.pathname === '/index.html' && document.readyState === 'complete'").catch(() => false), 40_000);
const text = (page) => page.run("return document.body.innerText");
const overlay = (page) => page.run("return electronAPI.sendVoiceOverlaySnapshot(args[0])", {
  enabled: true, participants: [], speakingOpacity: 100, idleOpacity: 35, scale: 100, position: "bottom-left", speakingOnly: false,
});
const press = (page, label) => page.run("[...document.querySelectorAll('button')].find((b) => b.textContent === args[0]).click()", label);

async function usable(page, messages) {
  const result = await page.run(`return (await import("/assets/move-client.js")).use(args[0])`, messages);
  assert.deepEqual(result, {
    late: "on its way during the move", answered: "reply", received: "after the move", bobKeys: result.bobKeys, cached: 250, found: true, failed: [],
    pending: [{ content: "not sent yet", file: "file bytes", name: "a.txt" }], hidden: true,
  });
  assert.ok(result.bobKeys > 10);
  assert.deepEqual(await page.run(`
    const names = (await indexedDB.databases()).map((d) => d.name);
    const db = await new Promise((done) => { const r = indexedDB.open("types"); r.onsuccess = () => done(r.result); });
    const read = (r) => new Promise((done) => { r.onsuccess = () => done(r.result); });
    const auto = db.transaction("auto").objectStore("auto"), path = db.transaction("path").objectStore("path");
    const [v, keys, row] = await Promise.all([read(auto.get(1)), read(auto.getAllKeys()), read(path.index("many").get("y"))]);
    const unique = db.transaction("path").objectStore("path").index("many").unique;
    const added = await read(db.transaction("auto", "readwrite").objectStore("auto").add(0));
    return { version: db.version, search: names.some((n) => n.endsWith("x.search.v1")), theme: localStorage.getItem("tema \\u{1F319}"),
      u: "u" in v && v.u === undefined, z: Object.is(v.z, -0), n: Number.isNaN(v.n), big: String(v.big), d: v.d.getTime(), bad: Number.isNaN(v.bad.getTime()),
      m: [...v.m.get("a")], f: v.f.constructor.name + v.f, part: v.part.constructor.name + v.part, blob: v.blob.type + await v.blob.text(), file: v.file.name + v.file.lastModified + await v.file.text(),
      key: (await crypto.subtle.exportKey("raw", v.key)).byteLength, list: v.list.length + v.list[1].charCodeAt(0), keys, added, row: row.b.getTime(), unique };
  `), {
    version: 3, search: false, theme: "koyu", u: true, z: true, n: true, big: "5", d: 5, bad: true, m: [1], f: "Float32Array1.5", part: "Uint8Array2,3",
    blob: "text/xb", file: "ş.txt9f", key: 64, list: 3 + 0xD800, keys: [1, 2], added: 3, row: 7, unique: true,
  });
}

async function native(page) {
  const settings = await page.run("return electronAPI.getAppSettings()");
  assert.equal(settings.closeToTray, false);
  assert.equal(settings.startMinimized, true);
  assert.equal(JSON.parse(readFileSync(join(home, "overlay-layout-v2.json"), "utf8")).mark, "overlay");
  assert.ok(existsSync(join(home, "registered-games.json")));
  requests.length = 0;
  await page.run(`for (const path of ["auth/refresh", "uploads/x", "servers"]) await fetch("/api/" + path, { headers: { "x-hichat-upstream": args[0] } })`, server.origin);
  assert.deepEqual(requests.map((r) => r.cookie), ["hichat_refresh=hichat_refresh-value", "hichat_media=hichat_media-value", undefined]);
  await page.run("return electronAPI.loginWithSavedCredentials(args[0])", server.origin);
  assert.deepEqual(JSON.parse(requests.at(-1).body), { username: "alice", password: "gizli-şifre" });
}

try {
  let messages;
  await check("Electron exports a profile made by the client's own code", async () => {
    const vite = await import(pathToFileURL(createRequire(join(root, "client/package.json")).resolve("vite/package.json").replace("package.json", "dist/node/index.js")).href);
    await vite.build({
      root: join(root, "client"), configFile: false, logLevel: "error", publicDir: false, define: { __APP_VERSION__: '"0"' },
      build: { outDir: join(dist, "assets"), emptyOutDir: false, target: "esnext", lib: { entry: join(crate, "e2e/move/client.ts"), formats: ["es"], fileName: () => "move-client.js" } },
    });
    cpSync(join(root, "client/public/robots.txt"), join(dist, "robots.txt"));
    execFileSync(process.execPath, [join(root, "node_modules/typescript/bin/tsc"), "-p", join(root, "electron/tsconfig.json"), "--outDir", compiled]);
    mkdirSync(made);
    const { ELECTRON_RUN_AS_NODE: _, ...env } = process.env;
    const output = execFileSync(join(root, "node_modules/electron/dist/electron.exe"),
      [join(crate, "e2e/move/electron-main.cjs"), compiled, dist, made, server.origin], { encoding: "utf8", env, windowsHide: true, timeout: 90_000 });
    const result = JSON.parse(/^RESULT (.*)$/m.exec(output)[1]);
    messages = result.messages;
    assert.equal(messages.opened, "first");
    assert.equal(result.refused, "move_key_not_readable");
    assert.deepEqual(result.left, []);
    assert.deepEqual(result.leaks, []);
  });
  if (!messages) throw new Error("no export to go on with");

  await check("an import cut off anywhere starts again and loses nothing", async () => {
    reset();
    const before = hash();
    for (const [point, after] of [["piece-3", "importing"], ["piece-6", "importing"], ["written", "importing"], ["imported", "imported"]]) {
      await cut(point);
      assert.equal(state(), after, point);
      assert.equal(hash(), before, point);
      assert.ok(existsSync(join(old, "IndexedDB")), point);
    }
  });
  await check("the next start confirms it, and the old profile is put aside", async () => {
    const { child, page } = await start(undefined, extra());
    await client(page);
    await until("the confirmation", () => state() === "done");
    assert.ok(!existsSync(old) && existsSync(join(`${old}.moved`, "IndexedDB")));
    assert.ok(!existsSync(join(`${old}.moved`, "desktop-move.bin")));
    await native(page);
    await usable(page, messages);
    assert.equal(await page.run("return (await fetch('/.move/piece/1')).status"), 404);
    await page.quit();
    await exited(child);
  });
  await check("a stop between confirming and cleaning up is finished later", async () => {
    reset();
    await cut("imported");
    await cut("confirmed");
    assert.equal(state(), "confirmed");
    assert.ok(existsSync(file));
    const { child, page } = await start(undefined, extra());
    assert.equal(state(), "done");
    assert.ok(!existsSync(old));
    await client(page);
    await usable(page, messages);
    await page.quit();
    await exited(child);
  });
  await check("an undisturbed import ends in the same run", async () => {
    reset();
    const { child, page } = await start(undefined, extra({ HICHAT_DESKTOP_MOVE_SETTLED_MS: "500" }));
    await client(page);
    await until("the confirmation", () => state() === "done");
    assert.ok(!existsSync(old));
    await usable(page, messages);
    assert.equal(hooks().filter((line) => line.startsWith("fatal")).length, 0);
    assert.doesNotMatch(child.log, /gizli|eski mesaj|hichat_refresh-value/);
    await page.quit();
    await exited(child);
  });
  await check("without an export the client does not start by itself", async () => {
    reset(false);
    let { child, page } = await start(undefined, extra());
    await until("the message", async () => (await text(page)).includes("Eski veriler hazır değil"));
    assert.equal(state(), "waiting");
    assert.equal(await overlay(page), false, "no overlay before the client is there");
    await press(page, "HiChat'i kapat");
    await exited(child);
    // The WebView2 profile exists now; the question must come again.
    ({ child, page } = await start(undefined, extra()));
    await until("the message again", async () => (await text(page)).includes("Eski veriler hazır değil"));
    await press(page, "Eski veriler olmadan başla");
    await press(page, "Evet, onlar olmadan başla");
    await client(page);
    assert.equal(state(), "skipped");
    assert.equal(await overlay(page), true);
    assert.ok(readdirSync(old).includes("IndexedDB"));
    await page.quit();
    await exited(child);
  });
  await check("a damaged export is refused and left alone", async () => {
    reset();
    const bytes = readFileSync(file);
    bytes[bytes.length - 20] ^= 1;
    writeFileSync(file, bytes);
    const { child, page } = await start(undefined, extra());
    await until("the message", async () => (await text(page)).includes("move_file_damaged"));
    assert.ok(readFileSync(file).equals(bytes));
    await press(page, "HiChat'i kapat");
    await exited(child);
  });
} catch (error) {
  runStopped(error);
} finally {
  rmSync(compiled, { recursive: true, force: true });
  await finish(server.server);
}
const { failures } = await import("./harness.mjs");
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
