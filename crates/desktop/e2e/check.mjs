/**
 * Drives the real shell, debug build, against a server on this computer:
 *
 *   cargo build --manifest-path crates/desktop/Cargo.toml
 *   npm run build --prefix client
 *   node crates/desktop/e2e/check.mjs
 *
 * Every run has its own identity, profile and settings in a new temp folder.
 * The window is never shown, no browser is opened, and every host but
 * 127.0.0.1 is refused, by the browser process and by the shell. Only processes that name
 * this run's folder or program are ended.
 */
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { cpSync, existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { gzipSync } from "node:zlib";

const crate = resolve(import.meta.dirname, "..");
const exe = join(crate, "target", "debug", "hichat-desktop.exe");
const clientDist = resolve(crate, "../../client/dist");
const START_LIMIT = 40_000;

const temp = mkdtempSync(join(realpathSync.native(tmpdir()), "hichat-desktop-e2e-"));
const identity = `net.hichat.app.e2e.${randomUUID()}`;
const home = join(temp, "data", identity);
const hooksFile = join(temp, "hooks.txt");
const settingsFile = join(home, "app-settings.json");
const dist = join(temp, "dist");
cpSync(join(import.meta.dirname, "page"), dist, { recursive: true });
writeFileSync(join(temp, "secret.txt"), "outside");

let failures = 0;
async function check(name, run) {
  try {
    await run();
    console.log(`ok    ${name}`);
  } catch (error) {
    failures += 1;
    console.log(`FAIL  ${name}\n      ${String(error?.message ?? error).split("\n").join("\n      ")}`);
  }
}

async function until(what, test, limit = 5_000) {
  const end = Date.now() + limit;
  for (;;) {
    const value = await test();
    if (value) return value;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await sleep(50);
  }
}

const hooks = () => (existsSync(hooksFile) ? readFileSync(hooksFile, "utf8").trim().split(/\r?\n/) : []);
const settings = () => JSON.parse(readFileSync(settingsFile, "utf8"));

// ─── The server ───

const REFRESH = `refresh-${randomUUID()}`;
const MEDIA = `media-${randomUUID()}`;
const seen = [];
const held = new Map();

function listen(handler) {
  const server = http.createServer(handler);
  return new Promise((done) => {
    server.listen(0, "127.0.0.1", () => {
      done({ server, origin: `http://127.0.0.1:${server.address().port}` });
    });
  });
}

let redirected = 0;
const other = await listen((_, response) => {
  redirected += 1;
  response.end();
});
const upstream = await listen(async (request, response) => {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  const body = Buffer.concat(chunks);
  seen.push({ method: request.method, url: request.url, headers: request.headers, body });
  const json = (status, value, headers = {}) => {
    response.writeHead(status, { "Content-Type": "application/json", ...headers });
    response.end(JSON.stringify(value));
  };
  const path = new URL(request.url, "http://x").pathname;
  if (path === "/api/auth/login") {
    const secure = "Max-Age=3600; HttpOnly; Secure; SameSite=None";
    json(200, { success: true }, {
      "Set-Cookie": [
        `hichat_refresh=${REFRESH}; Path=/api/auth; ${secure}`,
        `hichat_media=${MEDIA}; Path=/api/uploads; ${secure}`,
      ],
      "Content-Security-Policy": "script-src *",
    });
  } else if (path === "/api/echo") {
    json(200, {
      size: body.length,
      hash: createHash("sha256").update(body).digest("hex"),
      type: request.headers["content-type"] ?? null,
    });
  } else if (path === "/api/gzip") {
    response.writeHead(200, { "Content-Type": "text/plain", "Content-Encoding": "gzip" });
    response.end(gzipSync("unpacked"));
  } else if (path === "/api/empty") {
    response.writeHead(204).end();
  } else if (path === "/api/redirect") {
    response.writeHead(307, { Location: `${other.origin}/steal` }).end();
  } else if (path.startsWith("/api/hold/")) {
    const entry = { closed: false };
    held.set(path.slice("/api/hold/".length), entry);
    response.on("close", () => { entry.closed = true; });
    if (path.endsWith("body")) {
      response.writeHead(200, { "Content-Length": 10 });
      response.write("part");
    }
  } else {
    json(401, { success: false, error: "unauthorized" });
  }
});

// ─── The shell ───

const freePort = () => new Promise((done) => {
  const probe = net.createServer().listen(0, "127.0.0.1", () => {
    const { port } = probe.address();
    probe.close(() => done(port));
  });
});
const port = await freePort();

function launch(root = dist, extra = {}) {
  const environment = {
    ...process.env,
    HICHAT_DESKTOP_IDENTITY: identity,
    HICHAT_DESKTOP_DATA: join(temp, "data"),
    HICHAT_DESKTOP_DIST: root,
    HICHAT_DESKTOP_HOOKS: hooksFile,
    // The fake device keeps the real microphone out of the test.
    HICHAT_DESKTOP_BROWSER_ARGS: `--remote-debugging-port=${port} --use-fake-device-for-media-stream `
      + `"--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1"`,
    ...extra,
  };
  const child = spawn(exe, [], { env: environment, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
  child.log = "";
  for (const stream of [child.stdout, child.stderr]) stream.on("data", (data) => { child.log += data; });
  child.exit = new Promise((done) => child.on("exit", done));
  return child;
}

class Page {
  static async connect() {
    const target = await until("the page", async () => {
      try {
        const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
        return list.find((t) => t.type === "page" && t.url.startsWith("app://hichat/"));
      } catch {
        return null;
      }
    }, START_LIMIT);
    const page = new Page();
    page.socket = new WebSocket(target.webSocketDebuggerUrl);
    page.next = 0;
    page.waiting = new Map();
    page.console = [];
    page.socket.onmessage = ({ data }) => page.receive(JSON.parse(data));
    await new Promise((open, fail) => { page.socket.onopen = open; page.socket.onerror = fail; });
    // Not Network: it would repeat every request body in this connection.
    for (const domain of ["Runtime", "Log", "Page"]) await page.send(`${domain}.enable`);
    await page.ready();
    return page;
  }

  receive({ id, method, params, result, error }) {
    if (id) {
      const [done, fail] = this.waiting.get(id);
      this.waiting.delete(id);
      if (error) fail(new Error(error.message));
      else done(result);
    } else if (method === "Runtime.consoleAPICalled") {
      this.console.push({ level: params.type, text: params.args.map((a) => a.value ?? a.description).join(" ") });
    } else if (method === "Runtime.exceptionThrown") {
      const { text, exception } = params.exceptionDetails;
      this.console.push({ level: "exception", text: `${text} ${exception?.description ?? exception?.value ?? ""}` });
    } else if (method === "Log.entryAdded") {
      this.console.push({ level: params.entry.level, text: `${params.entry.text} ${params.entry.url ?? ""}` });
    }
  }

  send(method, params = {}) {
    return new Promise((done, fail) => {
      const id = ++this.next;
      const timer = setTimeout(() => fail(new Error(`no answer to ${method} ${params.expression ?? ""}`)), 20_000);
      this.waiting.set(id, [(value) => { clearTimeout(timer); done(value); }, (error) => { clearTimeout(timer); fail(error); }]);
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }

  /** Runs the body of an async function in the page. */
  async run(body, ...args) {
    const { result, exceptionDetails } = await this.send("Runtime.evaluate", {
      expression: `(async (...args) => { ${body} })(...${JSON.stringify(args)})`,
      awaitPromise: true,
      returnByValue: true,
      userGesture: true,
    });
    if (exceptionDetails) {
      throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.exception?.value ?? exceptionDetails.text);
    }
    return result.value;
  }

  ready() {
    return until("the document", async () => {
      try {
        return await this.run("return document.readyState === 'complete' && location.origin === 'app://hichat'");
      } catch {
        return false;
      }
    }, START_LIMIT);
  }

  async open(address) {
    const { errorText } = await this.send("Page.navigate", { url: address });
    if (!errorText) await this.ready();
    return errorText;
  }

  /** Leaves the way a person does, with close-to-tray off. */
  async quit() {
    await this.run("await electronAPI.setAppSetting('closeToTray', false); void electronAPI.closeWindow();").catch(() => {});
  }
}

const ownBrowsers = () => {
  const script = "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | "
    + "Where-Object { $_.CommandLine -and $_.CommandLine.Contains($env:E2E_TEMP) } | "
    + "ForEach-Object { $_.ProcessId }";
  const output = execFileSync("powershell", ["-NoProfile", "-Command", script], {
    env: { ...process.env, E2E_TEMP: temp }, encoding: "utf8", windowsHide: true,
  });
  return output.split(/\s+/).filter(Boolean).map(Number);
};

function endProcess(pid) {
  try {
    process.kill(pid);
  } catch {
    // Already gone.
  }
}

/** The shell's page request, sent as the client sends it. */
const REQUEST = `
  const request = (path, init = {}) => fetch("app://hichat" + path, {
    ...init,
    headers: { "X-HiChat-Upstream": "${upstream.origin}", "X-HiChat-Client": "electron", ...init.headers },
  });
  const failure = (promise) => promise.then((r) => "status " + r.status, (e) => e.name);
`;

const children = [];
const start = async (root, extra) => {
  const child = launch(root, extra);
  children.push(child);
  const page = await Promise.race([
    Page.connect(),
    child.exit.then((code) => { throw new Error(`the shell ended with ${code}\n${child.log}`); }),
  ]);
  return { child, page };
};
const exited = (child) => Promise.race([
  child.exit,
  sleep(15_000).then(() => { throw new Error(`the shell did not end\n${child.log}`); }),
]);
let relaunched = null;

async function shellChecks() {
  let { child, page } = await start();

  await check("the page has the app origin, a secure context and a fixed API", async () => {
    assert.deepEqual(await page.run(`return [location.href, isSecureContext, window.booted,
      typeof electronAPI.getVersion, Object.isFrozen(electronAPI), hichatDesktopShell]`),
    ["app://hichat/index.html", true, true, "function", true, "tauri"]);
  });

  await check("responses carry the security headers", async () => {
    const headers = await page.run("const r = await fetch('app://hichat/index.html'); return Object.fromEntries(r.headers)");
    assert.match(headers["content-security-policy"], /script-src 'self' 'wasm-unsafe-eval' app: file: blob:;/);
    assert.equal(headers["x-content-type-options"], "nosniff");
    assert.equal(headers["x-frame-options"], "DENY");
    assert.equal(headers["referrer-policy"], "strict-origin-when-cross-origin");
    assert.equal(await page.run(`return new Promise((done) => {
      document.addEventListener("securitypolicyviolation", (e) => done(e.effectiveDirective), { once: true });
      const s = document.createElement("script"); s.textContent = "window.injected = 1"; document.head.append(s);
    })`), "script-src-elem");
  });

  await check("a deep route loads the client, a missing file stays 404", async () => {
    await page.open("app://hichat/channels/1/2");
    assert.deepEqual(await page.run("return [location.pathname, document.title, window.booted]"), ["/channels/1/2", "e2e", true]);
    assert.deepEqual(await page.run(`const s = [];
      for (const p of ["/assets/gone.js", "/channels/1", "/assets/page.js"]) s.push((await fetch("app://hichat" + p)).status);
      return s`), [404, 404, 200]);
    assert.equal(await page.run(`return new Promise((done) => {
      const s = document.createElement("script"); s.src = "/assets/gone.js";
      s.onload = () => done("load"); s.onerror = () => done("error"); document.head.append(s);
    })`), "error");
    await page.open("app://hichat/index.html");
  });

  await check("no path leads out of the client folder", async () => {
    const answers = await page.run(`const s = [];
      for (const p of ["/..%2fsecret.txt", "/..%5csecret.txt", "/a%2f..%2f..%2fsecret.txt", "/../secret.txt", "/index.html%00.js", "/index.html::$DATA"]) {
        const r = await fetch("app://hichat" + p); s.push(r.status, (await r.text()).includes("outside"));
      } return s`);
    assert.deepEqual(answers, Array(6).fill([404, false]).flat());
  });

  await check("login: the cookie goes to the shell, never to the page", async () => {
    const answer = await page.run(`${REQUEST}
      const r = await request("/api/auth/login?x=1", { method: "POST", credentials: "include",
        headers: { "Content-Type": "application/json", Authorization: "Bearer t" }, body: JSON.stringify({ a: "ğ" }) });
      return [r.status, await r.json(), document.cookie, Object.fromEntries(r.headers)]`);
    const headers = answer.pop();
    assert.deepEqual(answer, [200, { success: true }, ""]);
    assert.equal(headers["set-cookie"], undefined);
    assert.doesNotMatch(headers["content-security-policy"], /script-src \*/);
    const request = seen.at(-1);
    assert.equal(`${request.method} ${request.url}`, "POST /api/auth/login?x=1");
    assert.equal(request.body.toString(), '{"a":"ğ"}');
    assert.equal(request.headers.authorization, "Bearer t");
    assert.equal(request.headers["x-hichat-client"], "electron");
    assert.match(request.headers["user-agent"] ?? "", /Chrome\//);
    for (const name of ["x-hichat-upstream", "x-hichat-request-id", "cookie"]) assert.equal(request.headers[name], undefined);
    const file = readFileSync(join(home, "session.bin"));
    for (const secret of [REFRESH, MEDIA, "hichat_refresh"]) assert.equal(file.includes(secret), false);
    assert.doesNotMatch(child.log, new RegExp(`${REFRESH}|${MEDIA}`));
  });

  const cookieSentTo = async (path) => {
    await page.run(`${REQUEST} await request(${JSON.stringify(path)}, { method: "POST" })`);
    return seen.at(-1).headers.cookie;
  };
  const browserCookies = async () => {
    const { cookies } = await page.send("Network.getAllCookies");
    return cookies.map(({ name, value, domain, path, httpOnly, secure, sameSite }) => ({ name, value, domain, path, httpOnly, secure, sameSite }));
  };
  const mediaOnly = [{ name: "hichat_media", value: MEDIA, domain: "127.0.0.1", path: "/api/uploads", httpOnly: true, secure: true, sameSite: "None" }];

  await check("the cookie returns to its own path; the browser holds only the media cookie", async () => {
    assert.equal(await cookieSentTo("/api/auth/refresh"), `hichat_refresh=${REFRESH}`);
    assert.equal(await cookieSentTo("/api/users/me"), undefined);
    assert.deepEqual(await browserCookies(), mediaOnly);
  });

  await check("request bodies arrive whole", async () => {
    const echoes = await page.run(`${REQUEST}
      const hash = async (data) => [...new Uint8Array(await crypto.subtle.digest("SHA-256", data))].map((b) => b.toString(16).padStart(2, "0")).join("");
      const big = new Uint8Array(25 * 1024 * 1024); for (let i = 0; i < big.length; i += 65536) crypto.getRandomValues(big.subarray(i, i + 65536));
      const post = async (body) => (await request("/api/echo", { method: "POST", body })).json();
      const plain = await post(big); const blob = await post(new Blob([big], { type: "image/png" }));
      const form = new FormData(); form.append("note", "hi"); form.append("file", new File([big], "a ğ.bin"));
      const upload = await post(form); const wanted = await hash(big);
      return [plain.hash === wanted, blob.hash === wanted, blob.type, upload.type, upload.size - big.length]`);
    const overhead = echoes.pop();
    assert.match(echoes.pop(), /^multipart\/form-data; boundary=/);
    assert.deepEqual(echoes, [true, true, "image/png"]);
    const { body } = seen.at(-1);
    assert.ok(overhead > 100 && overhead < 1000, `overhead ${overhead}`);
    assert.ok(body.includes('name="note"') && body.includes('filename="a ğ.bin"') && body.subarray(-8).toString().endsWith("--\r\n"));
  });

  await check("compressed, empty and failed answers", async () => {
    assert.deepEqual(await page.run(`${REQUEST}
      const g = await request("/api/gzip"); const e = await request("/api/empty"); const n = await request("/api/nope");
      return [await g.text(), g.headers.get("content-encoding"), e.status, await e.text(), n.status, (await n.json()).error]`),
    ["unpacked", null, 204, "", 401, "unauthorized"]);
  });

  await check("a test run reaches no other computer", async () => {
    assert.deepEqual(await page.run(`${REQUEST}
      const other = { headers: { "X-HiChat-Upstream": "https://outside.example" } };
      return [await failure(fetch("app://hichat/api/x")), await failure(request("/api/x", other))]`), ["TypeError", "TypeError"]);
    await until("the refusal", () => child.log.split("only local servers in a test run").length === 3);
  });

  await check("a redirect and an unreachable server are network errors", async () => {
    const free = await freePort();
    assert.deepEqual(await page.run(`${REQUEST}
      return [await failure(request("/api/redirect", { method: "POST", body: "x" })),
        await failure(request("/api/x", { headers: { "X-HiChat-Upstream": "http://127.0.0.1:${free}" } }))]`),
    ["TypeError", "TypeError"]);
    assert.equal(redirected, 0);
  });

  await check("cancelling reaches the server, before and during the body", async () => {
    for (const name of ["one", "two-body"]) {
      await page.run(`${REQUEST}
        const url = "app://hichat/api/hold/${name}";
        window.lease = await electronAPI.reserveApiRequest({ url, method: "GET", upstream: "${upstream.origin}" });
        window.outcome = failure(request("/api/hold/${name}", { headers: { "X-HiChat-Request-Id": lease } }));`);
      const entry = await until("the held request", () => held.get(name));
      assert.equal(entry.closed, false);
      assert.deepEqual(await page.run("return [await electronAPI.cancelApiRequest(lease), await outcome, await electronAPI.cancelApiRequest(lease)]"),
        [true, "TypeError", false]);
      await until("the closed connection", () => entry.closed);
    }
    const before = seen.length;
    assert.equal(await page.run(`${REQUEST} return failure(request("/api/x", { headers: { "X-HiChat-Request-Id": crypto.randomUUID() } }))`), "TypeError");
    assert.equal(seen.length, before);
  });

  await check("a new document ends the old one's requests", async () => {
    await page.run(`${REQUEST}
      const url = "app://hichat/api/hold/reload";
      const id = await electronAPI.reserveApiRequest({ url, method: "GET", upstream: "${upstream.origin}" });
      void failure(request("/api/hold/reload", { headers: { "X-HiChat-Request-Id": id } }));`);
    const entry = await until("the held request", () => held.get("reload"));
    await page.open("app://hichat/index.html?again");
    await until("the closed connection", () => entry.closed);
  });

  await check("commands check their input", async () => {
    assert.deepEqual(await page.run(`const fail = (p) => p.then(() => "done", (e) => e.message);
      return [
        await fail(electronAPI.setAppSetting("diagnosticVerbose", true)),
        await fail(electronAPI.setAppSetting("closeToTray", "yes")),
        await fail(electronAPI.setBadgeCount(-1, null)),
        await fail(electronAPI.writeClipboard(5)),
        await fail(electronAPI.cancelApiRequest("x")),
        await fail(electronAPI.checkUpdate()),
        await fail(window.__TAURI_INTERNALS__.invoke("plugin:window|show")).then(String).then((m) => m === "done"),
      ]`), [
      "unknown app setting: diagnosticVerbose",
      "invalid value for closeToTray: expected boolean, got string",
      "badge count must be in [0, 99999]",
      "clipboard text must be a string, got number",
      "Invalid API request ID",
      "checkUpdate is not available in this shell yet",
      false,
    ]);
  });

  await check("version, display and badge", async () => {
    const { version } = JSON.parse(readFileSync(resolve(crate, "../../package.json"), "utf8"));
    assert.equal(await page.run("return electronAPI.getVersion()"), version);
    const info = await page.run("return electronAPI.getDisplayInfo()");
    assert.ok(info.width >= 640 && info.height >= 480 && info.scaleFactor >= 1 && info.monitorCount >= 1, JSON.stringify(info));
    await page.run(`const c = document.createElement("canvas"); c.width = c.height = 32; c.getContext("2d").fillRect(0, 0, 32, 32);
      await electronAPI.setBadgeCount(3, c.toDataURL()); await electronAPI.setBadgeCount(0, null);`);
  });

  await check("microphone is allowed, everything else is not", async () => {
    assert.deepEqual(await page.run(`
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const kinds = stream.getTracks().map((t) => { t.stop(); return t.kind; });
      const place = await new Promise((done) => navigator.geolocation.getCurrentPosition(() => done("yes"), (e) => done(e.code)));
      return [kinds, await Notification.requestPermission(), place]`), [["audio"], "denied", 1]);
  });

  await check("outside addresses go to the browser, the page stays", async () => {
    const before = hooks().length;
    await page.run(`location.href = "https://outside.example/a?b=1"`);
    await until("the browser hook", () => hooks().length > before);
    await page.run(`window.open("https://outside.example/popup"); window.open("app://hichat/index.html"); window.open("ms-settings:privacy");
      const a = document.createElement("a"); a.href = "http://outside.example/link"; a.target = "_blank"; document.body.append(a); a.click();`);
    for (const address of ["file:///C:/Windows/win.ini", "ms-settings:privacy", "data:text/html,x", "app://evil/index.html"]) {
      await page.run("location.href = args[0]", address).catch(() => {});
    }
    await sleep(500);
    assert.deepEqual(hooks().slice(before), [
      "open-external https://outside.example/a?b=1",
      "open-external https://outside.example/popup",
      "open-external http://outside.example/link",
    ]);
    assert.equal(await page.run("return location.href"), "app://hichat/index.html?again");
    const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
    assert.equal(targets.filter((t) => t.type === "page").length, 1);
  });

  await check("timers and audio run at full speed in a hidden window", async () => {
    const result = await page.run(`
      let ticks = 0; const timer = setInterval(() => ticks++, 50);
      const audio = new AudioContext(); const from = audio.currentTime;
      await new Promise((r) => setTimeout(r, 3000)); clearInterval(timer);
      const played = audio.currentTime - from; await audio.close();
      return { ticks, played, visibility: document.visibilityState }`);
    console.log(`      ${JSON.stringify(result)}`);
    assert.ok(result.ticks > 45 && result.played > 2.5, JSON.stringify(result));
  });

  await check("a second start wakes the first and ends", async () => {
    const before = hooks().filter((line) => line === "show-window").length;
    const second = launch();
    children.push(second);
    assert.equal(await exited(second), 0);
    await until("the first to come forward", () => hooks().filter((line) => line === "show-window").length > before);
  });

  await check("Tauri's messages passed the content policy", () => {
    const wrong = page.console.filter(({ text }) => /IPC custom protocol|ipc\.localhost/.test(text));
    assert.deepEqual(wrong, []);
  });

  // ─── Restarts ───

  await check("settings, login and page data survive a restart", async () => {
    await page.run(`await electronAPI.setAppSetting("hardwareAcceleration", false);
      localStorage.setItem("mqvi_server_url", "${upstream.origin}");`);
    await page.quit();
    assert.equal(await exited(child), 0);
    assert.doesNotMatch(child.log, /\[shutdown\]|panicked/);
    writeFileSync(settingsFile, JSON.stringify({ ...settings(), futureKey: [1] }));

    ({ child, page } = await start());
    const now = await page.run("return electronAPI.getAppSettings()");
    assert.deepEqual([now.closeToTray, now.hardwareAcceleration, now.openAtLogin, now.startMinimized], [false, false, false, false]);
    assert.equal(await page.run("return localStorage.getItem('mqvi_server_url')"), upstream.origin);
    assert.equal(await cookieSentTo("/api/auth/refresh"), `hichat_refresh=${REFRESH}`);
    assert.deepEqual(await browserCookies(), mediaOnly);
    await page.run("await electronAPI.setAppSetting('closeToTray', true)");
    assert.deepEqual([settings().closeToTray, settings().futureKey], [true, [1]]);
  });

  await check("the window's place is restored and does not drift", async () => {
    const place = { x: 60, y: 50, width: 960, height: 600, isMaximized: false };
    for (const round of [1, 2]) {
      await page.quit();
      assert.equal(await exited(child), 0);
      if (round === 1) writeFileSync(settingsFile, JSON.stringify({ ...settings(), windowBounds: place }));
      ({ child, page } = await start());
      await sleep(1_000);
      assert.deepEqual(await page.run("return [innerWidth, innerHeight]"), [place.width, place.height]);
      assert.deepEqual(settings().windowBounds, place);
    }
    await page.quit();
    assert.equal(await exited(child), 0);
    const maximized = { ...place, isMaximized: true };
    writeFileSync(settingsFile, JSON.stringify({ ...settings(), windowBounds: maximized, startMinimized: true }));
    ({ child, page } = await start());
    await sleep(1_500);
    assert.deepEqual(settings().windowBounds, maximized);
    await page.run("await electronAPI.setAppSetting('startMinimized', false); await electronAPI.setAppSetting('closeToTray', true)");
  });

  await check("close hides in the tray", async () => {
    await page.run("await electronAPI.closeWindow()");
    await sleep(500);
    assert.equal(await page.run("return 1"), 1);
    assert.equal(child.exitCode, null);
  });

  await check("relaunch starts one new shell after the old one ends", async () => {
    await page.run("window.old = true; void electronAPI.relaunch();");
    assert.equal(await exited(child), 0);
    await until("the new shell", async () => {
      page = await Page.connect();
      return !(await page.run("return window.old"));
    }, START_LIMIT);
    relaunched = true;
    assert.equal(await cookieSentTo("/api/auth/refresh"), `hichat_refresh=${REFRESH}`);
    await page.quit();
    await until("the relaunched shell to end", () => ownBrowsers().length === 0, 20_000);
    relaunched = null;
  });

  await check("a killed shell does not block the next start", async () => {
    ({ child, page } = await start());
    child.kill();
    await child.exit;
    ({ child, page } = await start());
    assert.equal(await page.run("return window.booted"), true);
    await page.quit();
    assert.equal(await exited(child), 0);
  });

  await check("a profile that stays in use is reported, not a crash", async () => {
    // A second name for the first one's folder, so with a lock of its own.
    const alias = `net.hichat.app.e2e.${randomUUID()}`;
    symlinkSync(home, join(temp, "data", alias), "junction");
    ({ child, page } = await start());
    const before = hooks().length;
    const second = launch(dist, {
      HICHAT_DESKTOP_BROWSER_ARGS: "--e2e-other-switches",
      HICHAT_DESKTOP_IDENTITY: alias,
    });
    children.push(second);
    const code = await Promise.race([second.exit, sleep(40_000).then(() => "still running")]);
    assert.equal(code, 1, second.log);
    assert.match(hooks().slice(before).join("\n"), /fatal Microsoft Edge WebView2 could not be started/);
    await page.quit();
    assert.equal(await exited(child), 0);
  });

  await check("the real client boots", async () => {
    ({ child, page } = await start(clientDist));
    await until("the client's first screen", () => page.run("return document.getElementById('root')?.childElementCount > 0"), 20_000);
    await sleep(2_000);
    await page.open("app://hichat/some/deep/route");
    await until("the client on a deep route", () => page.run("return document.getElementById('root')?.childElementCount > 0"), 20_000);
    await sleep(1_000);
    console.log(`      title: ${await page.run("return document.title")}; first words: ${await page.run("return document.body.innerText.slice(0, 80).replaceAll('\\n', ' ')")}`);
    const upstreamHint = seen.filter((r) => r.url.startsWith("/api/")).at(-1);
    assert.equal(upstreamHint.headers["x-hichat-client"], "electron");
    const wrong = page.console.filter(({ level }) => ["error", "exception", "assert"].includes(level));
    // The stub answers 401 to everything it does not know.
    const unexpected = wrong.filter(({ text }) => !/status of 401/.test(text));
    assert.deepEqual(unexpected, []);
    await page.quit();
    assert.equal(await exited(child), 0);
  });
}

/** Runs the checks, then ends this run's processes and the script. */
async function run(checks) {
try {
  await checks();
} catch (error) {
  failures += 1;
  console.log(`FAIL  the run stopped: ${error?.stack ?? error}`);
} finally {
  if (relaunched) {
    const page = await Page.connect().catch(() => null);
    await page?.quit();
    await sleep(3_000);
  }
  for (const child of children) if (child.exitCode === null) child.kill();
  await sleep(1_000);
  ownBrowsers().forEach(endProcess);
  upstream.server.closeAllConnections();
  upstream.server.close();
  other.server.close();
  await sleep(500);
  if (failures && process.env.E2E_KEEP) {
    for (const child of children) console.log(`--- shell ${child.pid}\n${child.log}`);
    console.log(`kept ${temp}`);
  } else {
    rmSync(temp, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
  }
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
}

// The other scripts here use the same server, shell and helpers.
export {
  MEDIA, Page, REFRESH, REQUEST, check, exe, exited, home, hooks, hooksFile, launch, children, other,
  run, seen, settings, start, temp, until, upstream,
};
if (process.argv[1] === import.meta.filename) await run(shellChecks);
