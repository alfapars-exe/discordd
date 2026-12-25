/**
 * The in-game overlay in the real shell, debug build. Run like check.mjs,
 * whose rules hold here too:
 *
 *   cargo build --manifest-path crates/desktop/Cargo.toml
 *   npm run build --prefix client
 *   node crates/desktop/e2e/overlay.mjs
 *
 * The overlay's windows are really made, but never shown: the shell writes
 * down what it would have done. The game in front, the pointer and the
 * shortcut come from a file, see src/overlay/rehearsal.rs; no key is
 * registered and no other program is looked at.
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import {
  Page, check, clientDist, crate, exited, failures, finish, home, hooks, hooksFile, listen, ownBrowsers, runStopped, start, temp,
  until,
} from "./harness.mjs";

const play = async (...lines) => {
  appendFileSync(`${hooksFile}.overlay`, `${lines.join("\n")}\n`);
  await sleep(250);
};
const numbers = (text) => text.split(" ").map(Number);

/** Each window of the overlay as Windows has it, by the name of its surface. */
async function windows() {
  const ends = () => hooks().filter((line) => line === "overlay-state end").length;
  const before = ends();
  await play("state");
  await until("the state of the windows", () => ends() > before);
  const lines = hooks();
  const last = lines.lastIndexOf("overlay-state end");
  const first = lines.lastIndexOf("overlay-state end", last - 1) + 1;
  const found = {};
  for (const line of lines.slice(first, last)) {
    if (!line.startsWith("overlay-state ")) continue;
    const state = JSON.parse(line.slice("overlay-state ".length));
    found[state.surface] = { ...state, wanted: numbers(state.wanted), real: numbers(state.real) };
  }
  return found;
}
/** Whether the shell would show this window now. */
const shown = (id) => {
  const news = hooks().filter((line) => new RegExp(`^overlay-(show|focus|hide|close) ${id}$`).test(line));
  return /-(show|focus) /.test(news.at(-1) ?? "");
};
const near = (one, other, by = 1.5) => one.every((value, at) => Math.abs(value - other[at]) <= by);
const surface = (name) => (url) => new URL(url).pathname === "/overlay.html"
  && new URL(url).searchParams.get("surface") === (name === "hud" ? null : name);
const last = (page) => page.run("return updates.at(-1)");

const person = (id, name = "Ada") => ({ id, name, avatarUrl: "/api/uploads/avatars/ada.png", speaking: true, muted: false, deafened: false });
const BASE = {
  enabled: true, participants: [person("user-1")], speakingOpacity: 100, idleOpacity: 35, scale: 100,
  position: "bottom-left", speakingOnly: false, voiceOverlayAvatarSize: "small", voiceOverlayNameDisplay: "always",
  voiceOverlayMaxParticipants: 25,
};
/** The browser process of this run, not one of its children. */
function browserProcess() {
  const script = "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | Where-Object { $_.CommandLine -and "
    + "$_.CommandLine.Contains($env:E2E_TEMP) -and -not $_.CommandLine.Contains('--type=') } | ForEach-Object { $_.ProcessId }";
  const found = execFileSync("powershell", ["-NoProfile", "-Command", script], {
    env: { ...process.env, E2E_TEMP: temp }, encoding: "utf8", windowsHide: true,
  }).split(/\s+/).filter(Boolean);
  assert.equal(found.length, 1);
  return Number(found[0]);
}
const FAIL = "const fail = (p) => p.then((v) => v, (e) => e.message);";
const program = join(crate, "target", "debug", "hichat-desktop.exe");

const asked = [];
const api = await listen((request, response) => {
  asked.push(request.url);
  response.writeHead(401, { "Content-Type": "application/json" }).end("{}");
});

try {
  let { child, page } = await start();
  const send = (patch) => page.run("return electronAPI.sendVoiceOverlaySnapshot(args[0])", { ...BASE, ...patch });
  let hud;

  await check("nothing exists before the page asks for it, and a wrong snapshot is refused", async () => {
    assert.deepEqual(await windows(), {});
    assert.equal(await page.run("return electronAPI.sendVoiceOverlaySnapshot({ enabled: true })"), false);
    assert.equal(await page.run("return electronAPI.sendVoiceOverlaySnapshot()"), false);
    assert.deepEqual(await windows(), {});
  });

  await check("a snapshot opens the overlay, which gets it and would be shown", async () => {
    assert.equal(await send(), true);
    hud = await Page.connect(surface("hud"));
    await until("the first update", () => hud.run("return updates.length > 0"));
    const update = await last(hud);
    assert.equal(update.participants[0].id, "user-1");
    const state = (await windows()).hud;
    await until("the overlay to be shown", () => shown(state.id));
  });

  await check("its window lets clicks through, takes no focus, is on top, and was not shown here", async () => {
    const state = (await windows()).hud;
    assert.deepEqual(
      [state.visible, state.topmost, state.noActivate, state.clickThrough], [false, true, true, true], JSON.stringify(state));
    assert.ok(near(state.wanted, state.real), JSON.stringify(state));
  });

  await check("large updates arrive too, and in order", async () => {
    const many = Array.from({ length: 64 }, (_, at) => person(`user-${at}`, `Name ${at} ${"x".repeat(80)}`));
    await hud.run("updates.length = 0");
    for (const scale of [90, 110, 120]) {
      await send({ participants: many, scale, voiceOverlayMaxParticipants: 25 });
      await send({ scale });
    }
    await until("the updates", async () => {
      const update = await last(hud);
      return update?.scale === 120 && update.participants.length === 1;
    });
    const sizes = await hud.run("return updates.map((u) => [JSON.stringify(u).length, u.scale])");
    assert.deepEqual(sizes.map(([, scale]) => scale), sizes.map(([, scale]) => scale).sort((a, b) => a - b));
    console.log(`      largest update: ${Math.max(...sizes.map(([size]) => size))} characters`);
  });

  await check("an overlay page reaches nothing of the main window", async () => {
    const answers = await hud.run(`${FAIL}
      const invoke = (name, args) => fail(__TAURI_INTERNALS__.invoke(name, args).then((v) => ["answered", v], (e) => String(e)));
      const out = {};
      for (const [name, given] of args[0]) out[name] = await invoke(name, given);
      return out;`, [
      ["load_credentials"], ["store_credentials", { credentials: {} }], ["get_app_settings"], ["close_window"],
      ["get_registered_games"], ["open_external", { url: "https://example.invalid" }], ["subscribe_hotkeys", {}],
      ["voice_overlay_snapshot", { snapshot: null }], ["set_overlay_shortcut", { binding: null }],
      ["open_overlay_media_lease", { lease: null }], ["resolve_overlay_chat_send", { request: null }],
      ["confirm_overlay_open_chat", { session: null }], ["get_desktop_sources", {}], ["open_display_capture", {}],
      ["plugin:window|show"], ["plugin:event|emit", { event: "x" }],
    ]);
    for (const [name, answer] of Object.entries(answers)) assert.match(String(answer), /not allowed|not found/, `${name}: ${answer}`);
  });

  await check("the main page cannot act as the overlay", async () => {
    const answers = await page.run(`${FAIL} return [
      await fail(electronAPI.sendOverlayVoiceAction("toggle-mute", "s")), await fail(electronAPI.sendOverlayOpenChat("s")),
      await fail(electronAPI.sendOverlayChatMessage({})), await fail(electronAPI.setOverlayMediaReceiverReady(true))]`);
    for (const answer of answers) assert.match(String(answer), /not allowed|Untrusted/);
  });

  await check("an overlay window goes nowhere else and opens nothing", async () => {
    await hud.run("location.href = 'app://hichat/index.html'; window.open('app://hichat/index.html')").catch(() => {});
    await sleep(500);
    assert.equal(await hud.run("return location.pathname"), "/overlay.html");
    assert.equal(Object.keys(await windows()).length, 1);
  });

  await check("a request belongs to the window that made it", async () => {
    const reserved = `app://hichat/api/reserved`;
    const id = await page.run(`return electronAPI.reserveApiRequest({ url: args[0], method: "GET", upstream: args[1] })`, reserved, api.origin);
    const ask = (one, url, headers = {}) => one.run(`return fetch(args[0], { headers: args[1] }).then((r) => r.status, () => "refused")`,
      url, { "X-HiChat-Upstream": api.origin, "X-HiChat-Client": "electron", ...headers });
    // The overlay's own request goes through; with the main page's number it does not.
    assert.equal(await ask(hud, "app://hichat/api/mine"), 401);
    const answer = await hud.run("return __TAURI_INTERNALS__.invoke('cancel_api_request', { id: args[0] }).then(() => 'answered', String)", id);
    assert.match(answer, /not allowed/);
    const numbered = { "X-HiChat-Request-Id": id };
    assert.equal(await ask(hud, reserved, numbered), "refused");
    assert.equal(await ask(page, reserved, numbered), 401);
    assert.deepEqual(asked.filter((url) => /mine|reserved/.test(url)), ["/api/mine", "/api/reserved"]);
  });

  const quick = { voiceOverlayQuickActions: true, voiceOverlayClickableActions: true, voiceActionSession: "voice-1", selfMuted: false, selfDeafened: false };

  await check("the voice buttons work where the pointer is, once for each click", async () => {
    await page.run("window.actions = []; electronAPI.onOverlayVoiceAction((a) => actions.push(a))");
    await send(quick);
    const buttons = await Page.connect(surface("actions"));
    await until("the buttons to be shown", async () => shown((await windows()).actions?.id));
    const all = await windows();
    assert.deepEqual([all.actions.visible, all.actions.topmost, all.actions.noActivate, all.actions.clickThrough, all.actions.shaped],
      [false, true, true, false, true], JSON.stringify(all.actions));
    assert.ok(near(all.actions.wanted, all.actions.real), JSON.stringify(all.actions));
    const [x, y] = all.actions.wanted;
    const act = (action, session = "voice-1") => buttons.run("return electronAPI.sendOverlayVoiceAction(...args)", action, session);
    const names = (await last(buttons));
    assert.equal(names.voiceActionSession, "voice-1");
    await play("cursor 1 1");
    assert.equal(await act("toggle-mute"), false);
    await play(`cursor ${x + 20} ${y + 20}`);
    assert.equal(await act("toggle-mute", "voice-2"), false);
    assert.equal(await act("toggle-deafen"), false);
    assert.deepEqual([await act("toggle-mute"), await act("toggle-mute")], [true, false]);
    await play(`cursor ${x + 68} ${y + 20}`);
    await sleep(300);
    assert.equal(await act("toggle-deafen"), true);
    await until("the actions", () => page.run("return actions.length === 2"));
    assert.deepEqual(await page.run("return actions.map((a) => [a.action, a.session])"),
      [["toggle-mute", "voice-1"], ["toggle-deafen", "voice-1"]]);
  });

  await check("the shortcut unlocks the overlay, which can then be dragged and is remembered", async () => {
    assert.equal(await page.run(`return electronAPI.setOverlayShortcut({ code: "KeyO", ctrl: true, alt: false, shift: true, meta: false })`)
      .catch((error) => error.message), true);
    await play("press");
    await until("the unlocked update", async () => (await last(hud)).unlocked === true);
    assert.equal((await windows()).hud.clickThrough, false);
    await play("drag 300 200");
    const moved = (await windows()).hud;
    assert.ok(near(moved.real.slice(0, 2), [300, 200], 2), JSON.stringify(moved));
    const buttons = (await windows()).actions;
    assert.ok(near(buttons.wanted.slice(0, 2), [300 + moved.real[2] - 96, 200 + moved.real[3] - 48], 2), JSON.stringify(buttons));
    await play("press");
    await until("the locked update", async () => (await last(hud)).unlocked === false);
    assert.equal((await windows()).hud.clickThrough, true);
    const layout = JSON.parse(readFileSync(join(home, "overlay-layout-v2.json"), "utf8"));
    assert.ok(JSON.stringify(layout).includes("desktop"), JSON.stringify(layout));
  });

  await check("resetting the layout brings it back", async () => {
    assert.equal(await page.run("return electronAPI.resetOverlayLayout()"), true);
    const { wanted } = (await windows()).hud;
    assert.ok(!near(wanted.slice(0, 2), [300, 200], 2), JSON.stringify(wanted));
  });

  await check("video signalling passes between the two pages, and only for the open lease", async () => {
    await page.run(`window.signals = []; window.ready = [];
      electronAPI.onOverlayMedia((m) => signals.push(m)); electronAPI.onOverlayMediaAvailability((a) => ready.push(a));`);
    await send({ voiceOverlayVideo: true });
    const lease = { session: randomUUID(), revision: 1, tiles: [{ tileId: "camera-a", kind: "camera", label: "Camera" }] };
    const open = () => page.run("return electronAPI.openOverlayMediaLease(args[0])", lease);
    assert.equal(await open(), false);
    assert.equal(await hud.run("return electronAPI.setOverlayMediaReceiverReady(true)"), true);
    assert.equal((await page.run("return electronAPI.getOverlayMediaAvailability()")).ready, true);
    assert.equal(await open(), true);
    await until("the lease", () => hud.run("return media.some((m) => m.lease)"));
    const sdp = ["v=0", "o=- 1 1 IN IP4 127.0.0.1", "s=-", "t=0 0", "m=video 9 UDP/TLS/RTP/SAVPF 96", "c=IN IP4 0.0.0.0",
      "a=mid:0", "a=sendonly", `a=fingerprint:sha-256 ${Array(32).fill("AA").join(":")}`];
    const offer = {
      protocol: 1, session: lease.session, revision: 1, kind: "offer", descriptionId: randomUUID(), sdp: sdp.join("\r\n"),
      sources: [{ mid: "0", tileId: "camera-a", kind: "camera" }],
    };
    const from = (one, message) => one.run("return electronAPI.sendOverlayMedia(args[0])", message);
    assert.equal(await from(page, { ...offer, session: randomUUID() }), false);
    assert.equal(await from(hud, offer), false);
    assert.equal(await from(page, offer), true);
    await until("the offer", () => hud.run("return media.some((m) => m.kind === 'offer')"));
    assert.equal(await hud.run(`return electronAPI.sendOverlayMediaViewport({ session: args[0], revision: 1, tileId: "camera-a",
      visible: true, width: 640, height: 360, fps: 30 })`, lease.session), true);
    await send();
    await until("the end of the lease", () => page.run("return signals.some((m) => m.kind === 'end')"));
  });

  await check("a message is written in its own window and sent by the main window", async () => {
    await page.run(`window.sends = []; window.closed = [];
      electronAPI.onOverlayChatSend((r) => sends.push(r)); electronAPI.onOverlayChatComposerClosed((c) => closed.push(c));`);
    await send({
      voiceOverlayChat: true, voiceOverlayChatActions: true, voiceOverlayChatCompose: true, chatStatus: "ready", chatMessages: [],
      chatActionSession: "chat-1", chatComposeSession: "compose-1", chatComposeLabel: "general",
    });
    const chat = await Page.connect(surface("chat-actions"));
    await until("the chat buttons to be shown", async () => shown((await windows())["chat-actions"]?.id));
    const [x, y] = (await windows())["chat-actions"].wanted;
    await play(`cursor ${x + 110} ${y + 10}`);
    assert.equal(await chat.run("return electronAPI.sendOverlayOpenChatComposer('compose-1')"), false);
    await play(`cursor ${x + 10} ${y + 10}`);
    assert.equal(await chat.run("return electronAPI.sendOverlayOpenChatComposer('compose-1')"), true);
    const composer = await Page.connect(surface("chat-composer"));
    await until("the message field", async () => shown((await windows())["chat-composer"]?.id));
    const state = (await windows())["chat-composer"];
    assert.deepEqual([state.visible, state.topmost, state.noActivate, state.clickThrough], [false, true, false, false], JSON.stringify(state));
    assert.ok(hooks().includes(`overlay-focus ${state.id}`));
    const request = { session: "compose-1", requestId: randomUUID(), text: "hello" };
    await composer.run("window.result = electronAPI.sendOverlayChatMessage(args[0]); void result;", request);
    await until("the message", () => page.run("return sends.length === 1"));
    const sent = await page.run("return sends[0]");
    assert.equal(sent.text, "hello");
    assert.equal(await page.run("return electronAPI.resolveOverlayChatSend(args[0])",
      { session: sent.session, requestId: sent.requestId, result: "sent" }), true);
    assert.equal(await composer.run("return result"), "sent");
  });

  await check("over a game it follows the game, and only one the person allowed", async () => {
    await send({ enabled: false });
    writeFileSync(`${hooksFile}.pick`, program);
    const game = await page.run("return electronAPI.addRegisteredGame()");
    const front = (path) => `front ${JSON.stringify({ path, x: 0, y: 0, width: 1000, height: 700 })}`;
    await play(front(program));
    await send({ voiceOverlayMode: "game" });
    await sleep(500);
    const visible = async () => shown((await windows()).hud?.id);
    assert.equal(await visible(), false);
    assert.equal(await page.run("return electronAPI.setRegisteredGameOverlay(args[0], true)", game.id), true);
    await until("the overlay over the game", visible);
    const { wanted: [x, y, width, height] } = (await windows()).hud;
    assert.ok(x >= 0 && y >= 0 && x + width <= 1001 && y + height <= 701, `${[x, y, width, height]}`);
    await play(front("C:\\Windows\\explorer.exe"));
    await until("the overlay to hide", async () => !(await visible()));
    await play(front(program));
    await until("the overlay to come back", visible);
    await page.run("return electronAPI.removeRegisteredGame(args[0])", game.id);
    await until("the overlay to hide", async () => !(await visible()));
  });

  await check("a crashed overlay page closes its window; the main window stays", async () => {
    const listening = () => hooks().filter((line) => line.startsWith("hotkey-listener")).at(-1) === "hotkey-listener on";
    assert.equal(await page.run("return electronAPI.registerMuteHotkeyShortcut('KeyM')"), true);
    await play("front null");
    await send({ enabled: false });
    await send();
    const again = await Page.connect(surface("hud"));
    await until("the overlay", async () => shown((await windows()).hud?.id));
    void again.send("Page.crash").catch(() => {});
    await until("the window to go", async () => !(await windows()).hud, 15_000);
    assert.equal(await page.run("return booted"), true);
    await send({ enabled: false });
    await send();
    await Page.connect(surface("hud"));
    await until("a new overlay", async () => shown((await windows()).hud?.id));
    // Neither the crash nor the new pages count as the end of the main page.
    assert.equal(listening(), true);
    assert.equal(hooks().some((line) => /reload|crash|fatal/.test(line)), false);
  });

  await check("a new document in the main window hides the overlay", async () => {
    const { id } = (await windows()).hud;
    await page.open("app://hichat/index.html?later");
    await until("the overlay to hide", () => !shown(id));
  });

  await check("after a crash of the main page the overlay works again", async () => {
    await send();
    await until("the overlay", async () => shown((await windows()).hud?.id));
    const { id } = (await windows()).hud;
    await page.run("window.old = true");
    page.send("Page.crash").catch(() => {});
    await until("the overlay to hide", () => !shown(id), 15_000);
    await until("the new page", async () => {
      page = await Page.connect();
      return !(await page.run("return window.old").catch(() => true));
    }, 30_000);
    await send();
    await until("a new overlay", async () => shown((await windows()).hud?.id), 15_000);
  });

  await check("no message, session or program path is in the log", () => {
    for (const word of ["hello", "compose-1", "voice-1", "explorer.exe"]) assert.ok(!child.log.includes(word), word);
    assert.doesNotMatch(child.log, /panicked/);
  });

  await check("the shell still ends cleanly with an open overlay", async () => {
    await send();
    await Page.connect(surface("hud"));
    await page.quit();
    assert.equal(await exited(child), 0);
    assert.doesNotMatch(child.log, /\[shutdown\]|panicked/);
  });

  await check("after the end of the browser process the new shell has an overlay again", async () => {
    ({ child, page } = await start());
    await send();
    await Page.connect(surface("hud"));
    await until("the overlay", async () => shown((await windows()).hud?.id));
    process.kill(browserProcess());
    await exited(child);
    // The new shell reads the script from its start.
    writeFileSync(`${hooksFile}.overlay`, "");
    page = await Page.connect();
    await send();
    await Page.connect(surface("hud"));
    await until("the overlay of the new shell", async () => shown((await windows()).hud?.id), 15_000);
    await page.quit();
    await until("the new shell to end", () => ownBrowsers().length === 0, 20_000);
    assert.doesNotMatch(child.log, /panicked/);
  });

  if (existsSync(join(clientDist, "overlay.html"))) await check("the real client draws the overlay without errors", async () => {
    ({ child, page } = await start(clientDist));
    await send({ participants: [{ ...person("user-1", "Ada Lovelace"), avatarUrl: "" }], ...quick });
    const drawn = await Page.connect(surface("hud"));
    await until("the name", () => drawn.run("return document.body.innerText.includes('Ada Lovelace')"), 20_000);
    const buttons = await Page.connect(surface("actions"));
    await until("the buttons", () => buttons.run("return document.querySelectorAll('button').length === 2"), 20_000);
    const wrong = [...drawn.console, ...buttons.console].filter(({ level }) => ["error", "exception", "assert"].includes(level));
    assert.deepEqual(wrong, []);
    await page.quit();
    assert.equal(await exited(child), 0);
  });
} catch (error) {
  runStopped(error);
} finally {
  await finish(api.server);
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
