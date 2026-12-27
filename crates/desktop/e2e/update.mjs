/**
 * The updater against a release address on 127.0.0.1, with a throwaway key.
 * Nothing is installed: the shell writes down what it would have run.
 */
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { check, crate, exited, finish, home, hooks, hooksFile, listen, runStopped, start, temp, until } from "./harness.mjs";

const script = resolve(crate, "../../scripts/update-signing.mjs");
const version = JSON.parse(readFileSync(resolve(crate, "../../package.json"), "utf8")).version;
const keys = join(temp, "keys");
const release = join(temp, "release");
const installer = join(release, "hichat-setup.exe");
const updates = join(home, "updates");
const sign = (number, key = keys) => execFileSync(process.execPath,
  [script, "sign", installer, number, join(key, "hichat-update-private.pem")], { stdio: "pipe" });

mkdirSync(release);
writeFileSync(installer, randomBytes(3_000_000));
for (const folder of [keys, join(temp, "stranger")]) execFileSync(process.execPath, [script, "keygen", folder], { stdio: "pipe" });
const publicKey = readFileSync(join(keys, "hichat-update-public.txt"), "utf8").trim();

// The storage behind the release address, on another port, as in real life.
let served = {};
const asked = [];
const storage = await listen((request, answer) => {
  asked.push(request.url);
  const body = served[request.url.slice(1)];
  answer.writeHead(body ? 200 : 404, body && { "content-length": body.length });
  answer.end(body);
});
let away = false;
const front = await listen((request, answer) => {
  const place = away ? "http://example.invalid" : storage.origin;
  answer.writeHead(302, { location: `${place}${request.url.replace("/desktop", "")}` });
  answer.end();
});
const publish = () => {
  served = { "update.json": readFileSync(join(release, "update.json")), "hichat-setup.exe": readFileSync(installer) };
};

const listeners = `
  window.news = [];
  electronAPI.onUpdateAvailable((info) => news.push(["available", info.version]));
  electronAPI.onUpdateProgress((progress) => news.push(["progress", progress]));
  electronAPI.onUpdateDownloaded((info) => news.push(["downloaded", info.version]));
  electronAPI.onUpdateError((message) => news.push(["error", message]));`;
const news = async (page, type) => until(type, async () => {
  const all = await page.run("return window.news");
  return all.find(([name]) => name === type) && all;
}, 15_000);
const open = async (extra = {}) => {
  rmSync(hooksFile, { force: true });
  const run = await start(undefined, {
    HICHAT_DESKTOP_UPDATES: `${front.origin}/desktop/`, HICHAT_DESKTOP_UPDATE_KEY: publicKey, ...extra,
  });
  await run.page.run(listeners);
  return run;
};
const installs = () => hooks().filter((line) => line.startsWith("install "));
const stop = async ({ child, page }) => {
  await page.quit();
  await exited(child);
};

try {
  await check("an update is downloaded, announced and installed with a restart", async () => {
    sign("99.0.0");
    publish();
    const { child, page } = await open();
    const all = await news(page, "downloaded");
    assert.deepEqual(all.filter(([type]) => type !== "progress"), [["available", "99.0.0"], ["downloaded", "99.0.0"]]);
    assert.equal(await page.run("return electronAPI.wasUpdateChecked()"), true);
    assert.deepEqual(await page.run("return electronAPI.checkUpdate()"), { version: "99.0.0" });
    assert.equal(await page.run("return electronAPI.downloadUpdate()"), true);
    assert.equal(asked.filter((url) => url === "/hichat-setup.exe").length, 1, "downloaded once");
    assert.equal(hooks().filter((line) => line === "notify-update 99.0.0").length, 1);
    // Twice at the same time is one installation.
    await page.run("void electronAPI.installUpdate(); void electronAPI.installUpdate();").catch(() => {});
    assert.equal(await exited(child), 0, child.log);
    const file = join(updates, "hichat-setup-99.0.0.exe");
    assert.deepEqual(installs(), [`install ${file} --updated /S --force-run`]);
    assert.deepEqual(readFileSync(file), readFileSync(installer));
  });

  await check("closing the window installs without a restart, and keeps the download", async () => {
    asked.length = 0;
    const { child, page } = await open();
    await news(page, "downloaded");
    assert.ok(!asked.includes("/hichat-setup.exe"));
    // Close-to-tray is on: only the waiting update makes this an exit.
    assert.equal(await page.run("return (await electronAPI.getAppSettings()).closeToTray"), true);
    await page.run("void electronAPI.closeWindow()").catch(() => {});
    assert.equal(await exited(child), 0, child.log);
    assert.deepEqual(installs(), [`install ${join(updates, "hichat-setup-99.0.0.exe")} --updated /S`]);
  });

  await check("a file changed after the download is not run", async () => {
    const run = await open();
    await news(run.page, "downloaded");
    writeFileSync(join(updates, "hichat-setup-99.0.0.exe"), "something else");
    await assert.rejects(run.page.run("return electronAPI.installUpdate()"), /damaged or was changed/);
    await news(run.page, "error");
    assert.equal(run.child.exitCode, null, "the shell goes on");
    await stop(run);
    assert.deepEqual(installs(), []);
  });

  await check("the same version is no update, and old downloads go", async () => {
    sign(version);
    publish();
    const run = await open();
    assert.equal(await run.page.run("return electronAPI.checkUpdate()"), null);
    await until("an empty folder", () => readdirSync(updates).length === 0);
    assert.equal(await run.page.run("return electronAPI.downloadUpdate()"), false);
    await assert.rejects(run.page.run("return electronAPI.installUpdate()"), /No update/);
    await stop(run);
    assert.deepEqual(installs(), []);
  });

  const refused = async (reason, extra) => {
    const run = await open(extra);
    // The first check can fail before the page listens.
    await run.page.run("await electronAPI.checkUpdate()");
    const [, message] = (await news(run.page, "error")).find(([type]) => type === "error");
    assert.match(message, reason);
    await assert.rejects(run.page.run("return electronAPI.installUpdate()"));
    await stop(run);
    assert.deepEqual(installs(), []);
    assert.deepEqual(existsSync(updates) ? readdirSync(updates).filter((name) => name.endsWith(".exe")) : [], []);
  };

  await check("another key's signature is refused", async () => {
    sign("99.0.0", join(temp, "stranger"));
    publish();
    await refused(/not signed/);
  });

  await check("an installer that is not the signed one is refused", async () => {
    sign("99.0.0");
    publish();
    const other = Buffer.from(served["hichat-setup.exe"]);
    other[1_000_000] ^= 1;
    served["hichat-setup.exe"] = other;
    await refused(/not the one HiChat signed/);
    served["hichat-setup.exe"] = Buffer.concat([readFileSync(installer), Buffer.from("more")]);
    await refused(/not the one HiChat signed/);
  });

  await check("a redirect to a place that is not allowed is not followed", async () => {
    publish();
    away = true;
    await refused(/wrong address/);
    away = false;
  });

  await check("without a key nothing is installed, and the page is told", async () => {
    asked.length = 0;
    await refused(/no update key/, { HICHAT_DESKTOP_UPDATE_KEY: "" });
    assert.deepEqual(asked, []);
  });
} catch (error) {
  runStopped(error);
} finally {
  await finish(storage.server, front.server);
}
const { failures } = await import("./harness.mjs");
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
