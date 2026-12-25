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
import { randomUUID } from "node:crypto";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { check, crate, exited, failures, finish, home, hooks, hooksFile, listen, runStopped, start, until } from "./harness.mjs";

const keys = async (...lines) => {
  appendFileSync(`${hooksFile}.keys`, `${lines.join("\n")}\n`);
  await sleep(200);
};
const listening = () => hooks().filter((line) => line.startsWith("hotkey-listener")).at(-1) === "hotkey-listener on";

/** The server that redeems tickets. Each test says what it answers. */
const redeemed = [];
let answer = () => ({});
const api = await listen(async (request, response) => {
  let body = "";
  for await (const chunk of request) body += chunk;
  redeemed.push({ method: request.method, url: request.url, headers: request.headers, body: JSON.parse(body) });
  const data = answer();
  if (data) response.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ success: true, data }));
});
const [lobbyId, inviterId] = ["109212290963734651", "76561197960265851"];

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

  // The one program that certainly runs, and whose file is known: the shell.
  const program = join(crate, "target", "debug", "hichat-desktop.exe");
  const registry = () => JSON.parse(readFileSync(join(home, "registered-games.json"), "utf8"));

  await check("games are picked by the person and found running, without a path", async () => {
    assert.deepEqual(await page.run("return electronAPI.getRegisteredGames()"),
      { detection: "available", overlaySupport: "unavailable", backgroundDetectionEnabled: false, games: [] });
    assert.equal(await page.run("return electronAPI.addRegisteredGame()"), null);
    writeFileSync(`${hooksFile}.pick`, program);
    const game = await page.run("return electronAPI.addRegisteredGame('C:\\\\evil.exe')");
    assert.equal(hooks().filter((line) => line === "open-dialog Select a game executable").length, 2);
    const { id } = game;
    assert.deepEqual(game, {
      id, displayName: "hichat-desktop", executableName: "hichat-desktop.exe", shareAllowed: false,
      joinAdapter: "none", overlayAllowed: false, availability: "available", running: null, lastSeenAt: null,
    });
    const shown = await page.run("return electronAPI.getRegisteredGames()");
    assert.equal(shown.games[0].running, true);
    assert.match(shown.games[0].lastSeenAt, /^\d{4}-\d\d-\d\dT[\d:.]+Z$/);
    assert.doesNotMatch(JSON.stringify(shown), /[\\/]/);
    assert.equal(registry().games[0].executablePath, program);
    assert.deepEqual(await page.run(`const [id] = args; return [
      await electronAPI.setRegisteredGameName(id, " My game "), await electronAPI.setRegisteredGameSharing(id, true),
      await electronAPI.setRegisteredGameJoinAdapter(id, "cs2-steam"), await electronAPI.getRegisteredGameActivity(),
      await electronAPI.setRegisteredGamesBackgroundDetection(true)]`, id),
    [true, true, true, { enabled: false, game: null }, true]);
    const activity = await until("the game", async () => {
      const now = await page.run("return electronAPI.getRegisteredGameActivity()");
      return now.game && now;
    });
    assert.deepEqual(activity, { enabled: true, game: { id, name: "My game", canonicalGameId: "steam:730" } });
  });

  await check("game commands check their input", async () => {
    assert.deepEqual(await page.run(`${FAIL} return [
      await fail(electronAPI.setRegisteredGamesBackgroundDetection("yes")),
      await fail(electronAPI.removeRegisteredGame("x".repeat(65))),
      await fail(electronAPI.setRegisteredGameName("x", "y")),
      await fail(electronAPI.setRegisteredGameName("12345678-1234-1234-1234-123456789012", "a/b")),
      await fail(electronAPI.setRegisteredGameJoinAdapter("x", "steam://run/1")),
      await fail(electronAPI.setRegisteredGameSharing("x", 1)),
      await fail(electronAPI.setRegisteredGameOverlay("x"))]`), [
      "background detection setting must be boolean",
      "game id exceeds max length 64",
      "Invalid registered game id.",
      "A game name of 1 to 80 characters without control characters or path separators is required.",
      "Unsupported game join adapter.",
      "sharing permission must be boolean",
      "overlay permission must be boolean",
    ]);
  });

  const context = { origin: api.origin, ownerId: "owner", generation: 1, nonce: randomUUID() };
  const secret = { ticket: "T".repeat(43), accessToken: "synthetic.token.value" };
  /** A request under this scope, and the answer an honest server gives. */
  const ask = (scopeNonce) => {
    const request = { ...secret, scopeNonce, ticketId: randomUUID(), targetUserId: "friend", offerRevision: 3, requestId: randomUUID() };
    answer = () => ({
      ticket_id: request.ticketId, viewer_user_id: "owner", target_user_id: "friend", offer_revision: 3,
      expires_at: new Date(Date.now() + 30_000).toISOString(), recipe: { adapter: "cs2-steam", lobbyId, inviterId },
    });
    return request;
  };
  const steam = () => hooks().filter((line) => line.startsWith("open-external steam:"));
  const sync = (value) => page.run("return electronAPI.syncGameJoinContext(args[0])", value);
  const go = (request) => page.run("return electronAPI.launchCS2GameJoin(args[0])", request);

  await check("a ticket is redeemed at the page's server and opens Steam once", async () => {
    const { accepted, scopeNonce } = await sync(context);
    assert.equal(accepted, true);
    assert.deepEqual(await sync(context), { accepted, scopeNonce });
    const request = ask(scopeNonce);
    assert.equal(await go(request), "forwarded");
    assert.deepEqual(steam(), [`open-external steam://joinlobby/730/${lobbyId}/${inviterId}`]);
    const [{ method, url, headers, body }] = redeemed;
    assert.deepEqual([method, url, body], ["POST", "/api/game-join/tickets/consume", { ticket: secret.ticket, expected_user_id: "owner" }]);
    assert.equal(headers.authorization, `Bearer ${secret.accessToken}`);
    assert.equal(headers.cookie, undefined);
    assert.equal(await go(request), "denied");
    assert.equal(await go({ ...ask(scopeNonce), uri: "steam://run/1" }), "denied");
    assert.equal(redeemed.length, 1);
    assert.deepEqual(await sync({ ...context, origin: "http://192.168.1.10" }), { accepted: false, scopeNonce: null });
    assert.equal(await go(ask(scopeNonce)), "denied");
    assert.deepEqual(await sync(null), { accepted: true, scopeNonce: null });
  });

  await check("a new document ends the join of the old one", async () => {
    const request = ask((await sync(context)).scopeNonce);
    const honest = answer;
    answer = () => null;
    await page.run("void electronAPI.launchCS2GameJoin(args[0])", request);
    await until("the server", () => redeemed.length === 2);
    await page.open("app://hichat/index.html?later");
    answer = honest;
    assert.equal(await go({ ...request, ticketId: randomUUID(), requestId: randomUUID() }), "denied");
    assert.equal(redeemed.length, 2);
    assert.equal(steam().length, 1);
  });

  await check("no ticket, token or lobby is in the log or the hooks file", () => {
    for (const text of [child.log, hooks().filter((line) => !line.startsWith("open-external")).join("\n")]) {
      for (const word of [secret.ticket, secret.accessToken, lobbyId]) assert.ok(!text.includes(word));
    }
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
  await finish(api.server);
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
