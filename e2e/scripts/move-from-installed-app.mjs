/**
 * A step of scripts/verify-desktop-move.ps1: the installed bridge gets data to
 * carry over and is told to install the new version, as its button does.
 *
 *   node move-from-installed-app.mjs <HiChat.exe> <marker> <log of the release address>
 */
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { _electron as electron } from "@playwright/test";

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

const [executablePath, marker, log] = process.argv.slice(2);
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
process.exit(0);
