import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import * as fs from "node:fs";
import Module from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { type TestContext } from "node:test";
import { MoveWriter, readMove, removeMove } from "./desktop-move-file";
import { encode, isDerived, resealPending } from "./desktop-move-preload";
import { replaceInstallation, requestUpdateInstallation } from "./update-installation";

const seal = { encryptString: (plain: string) => Buffer.from(plain).reverse(), decryptString: (sealed: Buffer) => Buffer.from(sealed).reverse().toString() };

function folder(context: TestContext): string {
  const made = fs.mkdtempSync(path.join(tmpdir(), "hichat-move-"));
  context.after(() => fs.rmSync(made, { recursive: true, force: true }));
  return made;
}

test("a move file opens only when whole and in order", context => {
  const file = path.join(folder(context), "move.bin");
  const writer = new MoveWriter(file, seal, "RFBBUEk=", "2.0.0");
  writer.add("secret one");
  writer.add("two".repeat(100_000));
  assert.equal(fs.existsSync(file), false, "not under its name before it is complete");
  writer.finish();
  const pieces: string[] = [];
  assert.equal(readMove(file, seal, piece => pieces.push(piece)), 3);
  assert.deepEqual(pieces, ["secret one", "two".repeat(100_000), '{"k":"end"}']);
  const whole = fs.readFileSync(file);
  assert.equal(whole.includes("secret one"), false);
  const last = whole.length - (4 + 12 + 16 + '{"k":"end"}'.length);
  for (const cut of [last, whole.length - 1]) {
    fs.writeFileSync(file, whole.subarray(0, cut));
    assert.throws(() => readMove(file, seal));
  }
  const changed = Buffer.from(whole);
  changed[whole.indexOf(10) + 40] ^= 1;
  fs.writeFileSync(file, changed);
  assert.throws(() => readMove(file, seal));
  removeMove(file);
  assert.equal(fs.existsSync(file), false);
});

test("an aborted move file leaves nothing", context => {
  const made = folder(context);
  const writer = new MoveWriter(path.join(made, "move.bin"), seal, "", "");
  writer.add("x");
  writer.abort();
  assert.deepEqual(fs.readdirSync(made), []);
});

test("values keep their type, and unknown ones stop the export", async () => {
  assert.deepEqual(await encode({ a: undefined, b: -0, c: [1n, new Date(5)], d: new Map([["x", new Set([true])]]) }), ["o", [
    ["a", ["u"]], ["b", ["n", "-0"]], ["c", ["a", [["i", "1"], ["d", 5]]]], ["d", ["m", [["x", ["s", [true]]]]]],
  ]]);
  assert.deepEqual(await encode(new Uint8Array([1, 2, 3]).subarray(1)), ["b", "Uint8Array", "AgM="]);
  for (const value of [() => 1, new Error("x"), /x/, new Array(2), Symbol("x")]) await assert.rejects(encode(value), /move_unknown_type/);
  const circle: { self?: unknown } = {};
  circle.self = circle;
  await assert.rejects(encode(circle), /move_value_too_deep/);
  const locked = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt"]);
  await assert.rejects(encode(locked), /move_key_not_readable/);
  assert.deepEqual([isDerived("mqvi_e2ee.account.v1.ab"), isDerived("mqvi_e2ee.account.v1.ab.search.v1")], [false, true]);
});

test("a pending send that does not open is moved as it is", async () => {
  const key = () => crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
  const part = { iv: Array.from(randomBytes(12)), ciphertext: new ArrayBuffer(32) };
  const record = { version: 1, manifest: part, files: [], encryptedFiles: [] };
  assert.equal(await resealPending('group_pending:v1:["a","d"]:["g","id"]', record, await key(), await key()), record);
  assert.equal(await resealPending("group_pending:v1:broken", record, await key(), await key()), record);
});

test("the bridge takes over every install entry point, and gives it back", () => {
  const calls: string[] = [];
  replaceInstallation(() => { calls.push("bridge"); });
  requestUpdateInstallation(() => { calls.push("direct"); });
  replaceInstallation(null);
  requestUpdateInstallation(() => { calls.push("direct"); });
  assert.deepEqual(calls, ["bridge", "direct"]);
});

type Load = (request: string, parent: unknown, isMain: boolean) => unknown;

/** desktop-bridge.ts with everything around it replaced. */
function bridge(context: TestContext, packageJson: object) {
  const made = folder(context);
  fs.writeFileSync(path.join(made, "package.json"), JSON.stringify(packageJson));
  fs.writeFileSync(path.join(made, "app-update.yml"), "provider: generic\nurl: https://updates.example/releases/\n");
  fs.writeFileSync(path.join(made, "desktop-move.bin"), "stale");
  const calls: string[] = [];
  const listeners = new Map<string, (value?: unknown) => void>();
  const on = (name: string, listener: () => void) => { listeners.set(`main ${name}`, listener); };
  class NsisUpdater {
    autoDownload = false;
    autoInstallOnAppQuit = true;
    constructor(options: { url: string }) { calls.push(`feed ${options.url}`); }
    on(name: string, listener: () => void) { listeners.set(name, listener); }
    once(name: string, listener: () => void) { listeners.set(`once ${name}`, listener); }
    checkForUpdates() { calls.push(`check ${this.autoDownload} ${this.autoInstallOnAppQuit}`); return Promise.resolve(null); }
    quitAndInstall(silent: boolean, run: boolean) { calls.push(`install ${silent} ${run}`); }
  }
  const window = { webContents: { send: (channel: string) => { calls.push(`page ${channel}`); }, once: (_: string, listener: () => void) => listener() } };
  const fakes: Record<string, unknown> = {
    electron: { app: { isPackaged: true, getAppPath: () => made, getPath: () => made, getVersion: () => "2.0.0" } },
    "electron-updater": { autoUpdater: { on }, NsisUpdater },
    "./tray": { setTrayUpdateReady: (version: string) => calls.push(`tray ${version}`) },
    "./window": { getMainWindow: () => window, createMainWindow: () => { calls.push("window"); return window; }, setQuitting: (value: boolean) => calls.push(`quitting ${value}`) },
    "./credentials": {},
  };
  const loader = Module as unknown as { _load: Load };
  const load = loader._load;
  loader._load = (request, parent, isMain) => fakes[request] ?? load(request, parent, isMain);
  const target = require.resolve("./desktop-bridge");
  delete require.cache[target];
  Object.defineProperty(process, "resourcesPath", { value: made, configurable: true });
  const platform = Object.getOwnPropertyDescriptor(process, "platform")!;
  Object.defineProperty(process, "platform", { value: "win32", configurable: true });
  let module: typeof import("./desktop-bridge");
  try {
    module = require(target) as typeof import("./desktop-bridge");
    module.setupDesktopBridge();
  } finally {
    loader._load = load;
    Object.defineProperty(process, "platform", platform);
  }
  context.after(() => replaceInstallation(null));
  return { module, calls, listeners, export: path.join(made, "desktop-move.bin") };
}

test("without its build flag the bridge touches nothing", context => {
  for (const contents of [{}, { desktopBridge: false }, { desktopBridge: "true" }]) {
    const { calls, listeners, export: file } = bridge(context, contents);
    assert.deepEqual(calls, []);
    assert.equal(listeners.size, 0);
    assert.equal(fs.existsSync(file), true);
  }
});

test("this repository's package.json leaves the bridge off", () => {
  const contents = fs.readFileSync(path.join(__dirname, "../package.json"), "utf8");
  assert.equal(contents.includes("desktopBridge"), false);
});

test("the bridge looks at its own address only when the ordinary one has nothing", context => {
  const { calls, listeners, export: file } = bridge(context, { desktopBridge: true });
  assert.equal(fs.existsSync(file), false, "a stale export is deleted at the start");
  assert.deepEqual(calls, ["feed https://updates.example/releases/desktop/"]);
  listeners.get("main update-not-available")!();
  assert.equal(calls[calls.length - 1], "check true false");
  listeners.get("update-downloaded")!({ version: "3.0.0" });
  assert.deepEqual(calls.slice(-2), ["page update-downloaded", "tray 3.0.0"]);
  const before = calls.length;
  listeners.get("main update-not-available")!();
  assert.equal(calls.length, before);
});

test("a failed export or installer brings the window back and installs nothing", async context => {
  const { module, calls, listeners, export: file } = bridge(context, { desktopBridge: true });
  const updater = {
    quitAndInstall: () => { calls.push("install"); },
    once: (name: string, listener: () => void) => { listeners.set(name, listener); return updater; },
    removeListener: () => updater,
  } as unknown as Parameters<typeof module.moveAndInstall>[0];
  calls.length = 0;
  fs.writeFileSync(file, "half");
  assert.equal(await module.moveAndInstall(updater, () => Promise.reject(new Error("move_stalled"))), false);
  assert.deepEqual(calls, ["quitting false", "window", "page update-error"]);
  assert.equal(fs.existsSync(file), false);
  calls.length = 0;
  let finish = () => {};
  const first = module.moveAndInstall(updater, () => new Promise<void>(resolve => { finish = resolve; }));
  assert.equal(await module.moveAndInstall(updater, () => Promise.resolve()), false, "one at a time");
  finish();
  assert.equal(await first, true);
  assert.deepEqual(calls, ["quitting true", "install"]);
  fs.writeFileSync(file, "export");
  listeners.get("error")!();
  assert.deepEqual(calls.slice(2), ["quitting false", "window", "page update-error"]);
  assert.equal(fs.existsSync(file), false);
});
