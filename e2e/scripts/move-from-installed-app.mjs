/**
 * Two steps of scripts/verify-desktop-move.ps1:
 *
 *   start <HiChat.exe> <marker> <server log>  the installed bridge gets data and is told to update
 *   read <port> <marker>                      the installed Tauri shell must have that data
 */
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { _electron as electron, chromium } from "@playwright/test";

const KEY = "hichatMoveProbe";
const isClient = (page) => page.url().startsWith("app://hichat/index.html");

async function until(what, test, limit) {
  const end = Date.now() + limit;
  for (;;) {
    const value = await test();
    if (value) return value;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await sleep(250);
  }
}

async function start(executablePath, marker, log) {
  assert.ok(path.isAbsolute(executablePath));
  const app = await electron.launch({ executablePath, timeout: 45_000 });
  const exited = new Promise((resolve) => app.process().once("exit", () => resolve(true)));
  const page = await until("the client", () => app.windows().find(isClient), 60_000);
  await page.waitForLoadState("load");
  await page.evaluate(([key, value]) => new Promise((resolve, reject) => {
    localStorage.setItem(key, value);
    const request = indexedDB.open(key, 1);
    request.onupgradeneeded = () => request.result.createObjectStore("values");
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const transaction = request.result.transaction("values", "readwrite", { durability: "strict" });
      transaction.objectStore("values").put({ value, bytes: new Uint8Array([1, 2, 3]) }, "record");
      transaction.oncomplete = () => { request.result.close(); resolve(); };
      transaction.onerror = () => reject(transaction.error);
    };
  }), [KEY, marker]);
  await until("the download of the new version", async () => {
    if (existsSync(log) && readFileSync(log, "utf8").includes("200 desktop/hichat-setup.exe")) return true;
    await page.evaluate(() => window.electronAPI.checkUpdate());
    return false;
  }, 120_000);
  // The updater still compares the checksum after the last byte.
  await sleep(10_000);
  await page.evaluate(() => window.electronAPI.installUpdate()).catch((error) => {
    console.log(`Closed while asking: ${error.message.split("\n")[0]}`);
  });
  assert.ok(await Promise.race([exited, sleep(120_000).then(() => false)]), "The bridge did not end");
  console.log("The bridge exported its data and started the installer");
}

async function read(port, marker) {
  const browser = await until("the shell's browser", () => chromium.connectOverCDP(`http://127.0.0.1:${port}`).catch(() => null), 60_000);
  const page = await until("the client", () => browser.contexts().flatMap((context) => context.pages()).find(isClient), 60_000);
  const found = await page.evaluate((key) => new Promise((resolve, reject) => {
    const request = indexedDB.open(key);
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains("values")) return resolve(null);
      const get = database.transaction("values").objectStore("values").get("record");
      get.onerror = () => reject(get.error);
      get.onsuccess = () => resolve({
        local: localStorage.getItem(key), value: get.result?.value, bytes: [...(get.result?.bytes ?? [])],
      });
    };
  }), KEY);
  assert.deepEqual(found, { local: marker, value: marker, bytes: [1, 2, 3] });
  console.log("The data of the Electron version is in the new program");
}

const [step, ...args] = process.argv.slice(2);
assert.ok(["start", "read"].includes(step));
await (step === "start" ? start(...args) : read(...args));
process.exit(0);
