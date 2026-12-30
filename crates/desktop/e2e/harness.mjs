/**
 * What the end-to-end scripts share: one run's folder, its shell and page.
 *
 * Every run has its own identity, profile and settings in a new temp folder.
 * The window is never shown, no browser is opened, and every host but
 * 127.0.0.1 is refused, by the browser process and by the shell. Only
 * processes that name this run's folder or program are ended.
 */
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { cpSync, existsSync, mkdtempSync, readFileSync, realpathSync, rmSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

export const crate = resolve(import.meta.dirname, "..");
export const exe = join(crate, "target", "debug", "hichat-desktop.exe");
export const clientDist = resolve(crate, "../../client/dist");
export const START_LIMIT = 40_000;

export const temp = mkdtempSync(join(realpathSync.native(tmpdir()), "hichat-desktop-e2e-"));
const identity = `net.hichat.app.e2e.${randomUUID()}`;
export const home = join(temp, "data", identity);
export const hooksFile = join(temp, "hooks.txt");
export const settingsFile = join(home, "app-settings.json");
export const dist = join(temp, "dist");
cpSync(join(import.meta.dirname, "page"), dist, { recursive: true });

export let failures = 0;
export async function check(name, run) {
  try {
    await run();
    console.log(`ok    ${name}`);
  } catch (error) {
    failures += 1;
    console.log(`FAIL  ${name}\n      ${String(error?.message ?? error).split("\n").join("\n      ")}`);
  }
}

export async function until(what, test, limit = 5_000) {
  const end = Date.now() + limit;
  for (;;) {
    const value = await test();
    if (value) return value;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await sleep(50);
  }
}

export const hooks = () => (existsSync(hooksFile) ? readFileSync(hooksFile, "utf8").trim().split(/\r?\n/) : []);
export const settings = () => JSON.parse(readFileSync(settingsFile, "utf8"));

export function listen(handler) {
  const server = http.createServer(handler);
  return new Promise((done) => {
    server.listen(0, "127.0.0.1", () => {
      done({ server, origin: `http://127.0.0.1:${server.address().port}` });
    });
  });
}

// ─── The shell ───

export const freePort = () => new Promise((done) => {
  const probe = net.createServer().listen(0, "127.0.0.1", () => {
    const { port } = probe.address();
    probe.close(() => done(port));
  });
});
export const port = await freePort();

export function launch(root = dist, extra = {}) {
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

const isOverlay = (url) => new URL(url).pathname === "/overlay.html";

export class Page {
  /** The main window's page, or the one `wanted` picks by its address. */
  static async connect(wanted = (url) => !isOverlay(url)) {
    const target = await until("the page", async () => {
      try {
        const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
        return list.find((t) => t.type === "page" && t.url.startsWith("app://hichat/") && wanted(t.url));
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

export const ownBrowsers = () => {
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

export const children = [];
export const start = async (root, extra) => {
  const child = launch(root, extra);
  children.push(child);
  const page = await Promise.race([
    Page.connect(),
    child.exit.then((code) => { throw new Error(`the shell ended with ${code}\n${child.log}`); }),
  ]);
  return { child, page };
};
export const exited = (child) => Promise.race([
  child.exit,
  sleep(15_000).then(() => { throw new Error(`the shell did not end\n${child.log}`); }),
]);

export function runStopped(error) {
  failures += 1;
  console.log(`FAIL  the run stopped: ${error?.stack ?? error}`);
}

/** A browser lets go of its profile only some time after its shell has ended. */
export async function remove(folder) {
  ownBrowsers().forEach(endProcess);
  await until(`removing ${folder}`, () => {
    try {
      rmSync(folder, { recursive: true, force: true });
      return true;
    } catch {
      return false;
    }
  }, 60_000);
}

export async function finish(...servers) {
  for (const child of children) if (child.exitCode === null) child.kill();
  await sleep(1_000);
  ownBrowsers().forEach(endProcess);
  for (const server of servers) {
    server.closeAllConnections();
    server.close();
  }
  await sleep(500);
  if (failures && process.env.E2E_KEEP) {
    for (const child of children) console.log(`--- shell ${child.pid}\n${child.log}`);
    console.log(`kept ${temp}`);
  } else {
    await remove(temp);
  }
}
