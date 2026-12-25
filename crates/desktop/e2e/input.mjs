/**
 * Hotkeys, game detection and Counter-Strike 2 joining in the real shell,
 * debug build. Run like check.mjs, whose rules hold here too:
 *
 *   cargo build --manifest-path crates/desktop/Cargo.toml
 *   node crates/desktop/e2e/input.mjs
 *
 * No key is ever sent to Windows. In a test run the shell does not listen to
 * the keyboard; it reads key events from a file. The one exception, "probe",
 * registers for a moment, asks Windows about it and lets go.
 */
import assert from "node:assert/strict";
import { appendFileSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";
import { check, exited, failures, finish, hooks, hooksFile, runStopped, start, until } from "./harness.mjs";

const keys = async (...lines) => {
  appendFileSync(`${hooksFile}.keys`, `${lines.join("\n")}\n`);
  await sleep(200);
};
const listening = () => hooks().filter((line) => line.startsWith("hotkey-listener")).at(-1) === "hotkey-listener on";

/** Failures come back as their message. */
const FAIL = "const fail = (p) => p.then(() => 'done', (e) => e.message);";

try {
  let { child, page } = await start();

  await check("a push-to-talk lease hears its key, down and up, and nothing else", async () => {
    assert.equal(listening(), false);
    await page.run(`window.heard = [];
      electronAPI.onPTTLeaseSignal((s) => heard.push([s.leaseId === window.lease, s.pressed]));
      window.lease = await electronAPI.acquirePTTLease({ kind: "guild", source: "s", keyCode: "KeyV" });`);
    assert.match(await page.run("return lease"), /^[0-9a-f-]{36}$/);
    assert.equal(listening(), true);
    await keys("down KeyA", "up KeyA", "down KeyV", "down KeyV", "up KeyV");
    assert.deepEqual(await page.run("return heard.splice(0)"), [[true, true], [true, false]]);
    assert.deepEqual(await page.run(`return [
      await electronAPI.acquirePTTLease({ kind: "group", source: "s", keyCode: "KeyB" }),
      await electronAPI.acquirePTTLease({ kind: "guild", source: "s", keyCode: "ArrowUp" }),
      await electronAPI.registerPTTShortcut("KeyB")]`), [null, null, false]);
  });

  await check("a lost release closes the microphone", async () => {
    await keys("down KeyV", "lost");
    assert.deepEqual(await page.run("return heard.splice(0)"), [[true, true], [true, false]]);
    await page.run("await electronAPI.releasePTTLease(lease)");
    await page.run("heard.length = 0");
    assert.equal(listening(), false);
  });

  await check("the shortcuts without a lease, and mute", async () => {
    assert.deepEqual(await page.run(`window.plain = [];
      electronAPI.onPTTGlobalDown(() => plain.push("down"));
      electronAPI.onPTTGlobalUp(() => plain.push("up"));
      electronAPI.onMuteHotkeyGlobal(() => plain.push("mute"));
      return [await electronAPI.registerPTTShortcut("Space"), await electronAPI.registerMuteHotkeyShortcut("KeyM"),
        await electronAPI.registerMuteHotkeyShortcut("Mouse4")]`), [true, true, false]);
    await keys("down Space", "down KeyM", "down KeyM", "up KeyM", "up Space", "down KeyM", "up KeyM");
    assert.deepEqual(await page.run("return plain.splice(0)"), ["down", "mute", "up", "mute"]);
    await page.run("await electronAPI.unregisterPTTShortcut()");
    assert.equal(listening(), true);
    await page.run("await electronAPI.unregisterMuteHotkeyShortcut()");
    assert.equal(listening(), false);
  });

  await check("hotkey commands check their input", async () => {
    assert.deepEqual(await page.run(`${FAIL} return [
      await fail(electronAPI.acquirePTTLease({ kind: "admin", source: "s", keyCode: "KeyV" })),
      await fail(electronAPI.releasePTTLease("")),
      await fail(electronAPI.registerPTTShortcut(5)),
      await fail(electronAPI.registerMuteHotkeyShortcut("K".repeat(65)))]`), [
      "Invalid PTT lease.",
      "Invalid PTT lease.",
      "PTT keyCode must be a string, got number",
      "mute hotkey keyCode exceeds max length 64",
    ]);
  });

  await check("a new document ends the old one's hotkeys; moves within it do not", async () => {
    await page.run(`await electronAPI.acquirePTTLease({ kind: "p2p", source: "s", keyCode: "KeyV" });
      await electronAPI.registerMuteHotkeyShortcut("KeyM"); history.pushState(null, "", "/channels/1");`);
    await sleep(200);
    assert.equal(listening(), true);
    await page.open("app://hichat/index.html?new");
    await until("the listener to stop", () => !listening());
  });

  await check("Windows confirms a real registration, and that it is gone after", async () => {
    await keys("probe");
    const line = await until("the probe", () => hooks().find((text) => text.startsWith("raw-input")));
    // Before the first: the one tao makes, which hears only its own windows.
    assert.equal(line, "raw-input [Some(false), Some(true), None]");
  });

  await check("no key is named in the log", () => {
    assert.match(child.log, /keyboard listener started/);
    assert.doesNotMatch(child.log, /Key[A-Z]|Space|F12/);
  });

  await check("the shell still ends cleanly", async () => {
    await page.quit();
    assert.equal(await exited(child), 0);
    assert.doesNotMatch(child.log, /\[shutdown\]|panicked/);
  });
} catch (error) {
  runStopped(error);
} finally {
  await finish();
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
