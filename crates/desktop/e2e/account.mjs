/**
 * The saved login, the diagnostics and what the shell does when a part of it
 * dies. Uses the server, the hidden shell and the helpers of check.mjs:
 *
 *   node crates/desktop/e2e/account.mjs
 *
 * It ends processes on purpose, all of them its own: the browser processes
 * that name this run's folder, and shells of this checkout's program.
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { gunzipSync } from "node:zlib";
import {
  MEDIA, Page, REFRESH, REQUEST, check, children, exe, exited, home, hooks, hooksFile, launch, run, seen,
  settings, start, temp, until, upstream,
} from "./check.mjs";

const PASSWORD = `pass-"ğ"-${randomUUID()}`;
const answerFile = hooksFile.replace(/\.txt$/, ".answer");
const crashFile = join(home, "last-crash.json");
const logs = () => readdirSync(join(home, "logs")).map((name) => readFileSync(join(home, "logs", name), "utf8")).join("");
const entries = () => logs().trim().split("\n").map((line) => JSON.parse(line));
const fail = "const fail = (p) => p.then(() => 'done', (e) => e.message);";

const powershell = (script) => execFileSync("powershell", ["-NoProfile", "-Command", script], {
  env: { ...process.env, E2E_TEMP: temp, E2E_EXE: exe }, encoding: "utf8", windowsHide: true,
}).trim().split(/\r?\n/).filter(Boolean);

/** This run's browser process, or one of the processes it started. */
function browserProcess(type) {
  const wanted = type ? `$_.CommandLine.Contains('--type=${type}')` : "-not $_.CommandLine.Contains('--type=')";
  const [pid] = powershell("Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | Where-Object { "
    + `$_.CommandLine -and $_.CommandLine.Contains($env:E2E_TEMP) -and ${wanted} } | ForEach-Object { $_.ProcessId }`);
  assert.ok(pid, `no ${type ?? "browser"} process`);
  return Number(pid);
}
const shells = () => powershell("Get-CimInstance Win32_Process -Filter \"Name='hichat-desktop.exe'\" | "
  + "Where-Object { $_.ExecutablePath -eq $env:E2E_EXE } | ForEach-Object { $_.ProcessId }").map(Number);

/** The page after a crash: a new document without this mark. */
async function newPage() {
  let page;
  await until("the page to return", async () => {
    try {
      page = await Page.connect();
      return !(await page.run("return window.old"));
    } catch {
      return false;
    }
  }, 60_000);
  return page;
}
const record = () => until("the crash record", () => {
  try {
    return JSON.parse(readFileSync(crashFile, "utf8"));
  } catch {
    return null;
  }
}, 20_000);

if (shells().length) throw new Error("a shell of this checkout is already running");

await run(async () => {
  try {
    await accountChecks();
  } finally {
    // Those that replaced a crashed one are not this script's children.
    for (const pid of shells()) process.kill(pid);
  }
});

async function accountChecks() {
  let { child, page } = await start(undefined, { HICHAT_DESKTOP_TRACE_MS: "2500" });

  await check("a saved login: the page learns the name only", async () => {
    assert.equal(await page.run("return electronAPI.loadCredentials()"), null);
    assert.deepEqual(await page.run(`${fail} return [
        await fail(electronAPI.saveCredentials("ada", "p".repeat(4097), "${upstream.origin}")),
        await fail(electronAPI.saveCredentials("ada", undefined, "${upstream.origin}")),
        await fail(electronAPI.saveCredentials("ada", "p", "file:///x")),
        await fail(electronAPI.loginWithSavedCredentials("${upstream.origin}")),
      ]`), [
      "password exceeds max length 4096",
      "password must be a string, got object",
      "Invalid credential origin",
      "no-saved-credentials",
    ]);
    await page.run("await electronAPI.saveCredentials('ada', args[0], args[1])", PASSWORD, `${upstream.origin}/path`);
    assert.deepEqual(await page.run("return electronAPI.loadCredentials()"), { username: "ada" });
    const file = readFileSync(join(home, "credentials.bin"));
    for (const text of ["ada", "pass-", upstream.origin]) assert.equal(file.includes(text), false, text);
  });

  await check("the shell signs in, only at the server the login was saved for", async () => {
    const before = seen.length;
    assert.deepEqual(await page.run(`${fail} const s = [];
      for (const o of ["https://outside.example", "http://127.0.0.1:1", "", null]) s.push(await fail(electronAPI.loginWithSavedCredentials(o)));
      return s`), Array(4).fill("no-saved-credentials"));
    assert.equal(seen.length, before);
    assert.deepEqual(await page.run("return electronAPI.loginWithSavedCredentials(args[0])", upstream.origin),
      { status: 200, body: { success: true } });
    // Set before the page was answered.
    const { cookies } = await page.send("Network.getAllCookies");
    assert.deepEqual(cookies.map(({ name, value }) => [name, value]), [["hichat_media", MEDIA]]);
    const [request] = seen.slice(before);
    assert.equal(seen.length, before + 1);
    assert.equal(`${request.method} ${request.url}`, "POST /api/auth/login");
    assert.deepEqual(JSON.parse(request.body), { username: "ada", password: PASSWORD });
    assert.equal(request.headers["x-hichat-client"], "electron");
    assert.match(request.headers["user-agent"], /Chrome\//);
    await page.run(`${REQUEST} await request("/api/auth/refresh", { method: "POST" })`);
    assert.equal(seen.at(-1).headers.cookie, `hichat_refresh=${REFRESH}`);
  });

  await check("log entries are written, wrong ones are dropped", async () => {
    await page.run(`electronAPI.appendDiagnostic({ msg: "e2e-one", level: "warn", category: "c", source: "main", meta: { a: 1, b: null, c: { d: 2 } } });
      for (const bad of [undefined, {}, { msg: 5 }, { msg: "e2e-bad".padEnd(2001) }]) electronAPI.appendDiagnostic(bad);`);
    await until("the entry on disk", () => logs().includes("e2e-one"));
    const { ts, ...entry } = entries().find(({ msg }) => msg === "e2e-one");
    assert.match(ts, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/);
    assert.deepEqual(entry, { level: "warn", source: "renderer", category: "c", msg: "e2e-one", meta: { a: 1, c: '{"d":2}' } });
    assert.equal(logs().includes("e2e-bad"), false);
    assert.equal(entries()[0].msg, "session_start");
  });

  await check("verbose is kept and takes effect at once", async () => {
    const failing = `${REQUEST} await failure(request("/api/redirect"))`;
    assert.equal(await page.run("return electronAPI.getDiagnosticVerbose()"), false);
    await page.run(failing);
    assert.equal(await page.run(`${fail} return fail(electronAPI.setDiagnosticVerbose("yes"))`), "value must be a boolean");
    await page.run("await electronAPI.setDiagnosticVerbose(true)");
    await page.run(failing);
    assert.equal(await page.run("return electronAPI.getDiagnosticVerbose()"), true);
    assert.equal(settings().diagnosticVerbose, true);
    await until("the detail", () => logs().includes("request_failed"));
    assert.equal(entries().filter(({ msg }) => msg === "request_failed").length, 1);
  });

  await check("the upload is a gzipped bundle without secrets", async () => {
    await page.run("electronAPI.appendDiagnostic({ msg: 'e2e-just-now' })");
    const [filename, isBytes, data] = await page.run(`const { filename, data } = await electronAPI.buildDiagnosticUpload();
      return [filename, data instanceof Uint8Array, btoa(Array.from(data, (b) => String.fromCharCode(b)).join(""))]`);
    assert.match(filename, /^hichat-diagnostics-\d{8}-\d{6}\.json\.gz$/);
    assert.equal(isBytes, true);
    const text = gunzipSync(Buffer.from(data, "base64")).toString();
    const bundle = JSON.parse(text);
    console.log(`      ${JSON.stringify({ ...bundle.systemInfo, logsDir: "..." })}`);
    assert.deepEqual([bundle.kind, bundle.bundleVersion, bundle.lastCrash], ["hichat-diagnostics", 1, null]);
    assert.deepEqual(Object.keys(bundle.settings).sort(),
      ["closeToTray", "hardwareAcceleration", "openAtLogin", "startMinimized", "transparentBackground"]);
    assert.ok(bundle.logs.includes("e2e-just-now") && bundle.systemInfo.displays.length && bundle.systemInfo.gpu.length);
    for (const secret of [PASSWORD, "pass-", REFRESH, MEDIA]) assert.equal(text.includes(secret), false);
  });

  await check("export asks where, and saves nothing when cancelled", async () => {
    assert.deepEqual(await page.run("return electronAPI.exportDiagnostics()"), { saved: false });
    assert.match(hooks().at(-1), /^save-dialog hichat-diagnostics-.*\.json\.gz$/);
    const target = join(temp, "export.json.gz");
    writeFileSync(answerFile, target);
    const { saved, path } = await page.run("return electronAPI.exportDiagnostics()");
    assert.deepEqual([saved, path], [true, target]);
    assert.equal(JSON.parse(gunzipSync(readFileSync(target))).kind, "hichat-diagnostics");
  });

  await check("the logs folder opens in Explorer", async () => {
    assert.equal(await page.run("return electronAPI.openLogsDir()"), "");
    assert.equal(hooks().at(-1), `open-folder ${join(home, "logs")}`);
  });

  await check("a performance trace is recorded, cleaned and saved", async () => {
    rmSync(answerFile);
    assert.deepEqual(await page.run("return electronAPI.capturePerformanceTrace()"), { saved: false, cancelled: true });
    const target = join(temp, "trace.json");
    writeFileSync(answerFile, target);
    const from = Date.now();
    const [result, second, idle] = await page.run(`${REQUEST} ${fail}
      const idle = await electronAPI.cancelPerformanceTrace();
      const trace = electronAPI.capturePerformanceTrace();
      // Two calls sent together may arrive in either order.
      await new Promise((r) => setTimeout(r, 200));
      const second = await fail(electronAPI.capturePerformanceTrace());
      for (let i = 0; i < 8; i++) {
        await new Promise((r) => setTimeout(r, 200));
        await failure(fetch("${upstream.origin}/x?token=e2e-secret-one&b=1", { mode: "no-cors" }));
        new WebSocket("${upstream.origin.replace("http", "ws")}/e2e-secret-two?ticket=e2e-secret-three").onerror = () => {};
        performance.mark("e2e-mark");
      }
      return [await trace, second, idle]`);
    assert.deepEqual([result, second, idle], [{ saved: true, cancelled: false, path: target }, "performance trace already active", false]);
    assert.ok(Date.now() - from >= 2_500);
    const text = readFileSync(target, "utf8");
    const { traceEvents } = JSON.parse(text);
    const names = new Set(traceEvents.flatMap(({ cat }) => cat.split(",")));
    console.log(`      ${traceEvents.length} events, ${text.length} bytes, redacted ${text.split("[REDACTED]").length - 1}, categories ${[...names].sort().join(" ")}`);
    assert.ok(traceEvents.length > 100);
    // The recorder may not have seen the addresses at all; the rules
    // themselves are tested in src/trace.rs.
    assert.equal(text.includes("e2e-secret"), false);
  });

  await check("a trace can be cancelled", async () => {
    const target = join(temp, "cancelled.json");
    writeFileSync(answerFile, target);
    assert.deepEqual(await page.run(`const trace = electronAPI.capturePerformanceTrace();
      await new Promise((r) => setTimeout(r, 1000));
      return [await electronAPI.cancelPerformanceTrace(), await trace, await electronAPI.cancelPerformanceTrace()]`),
    [true, { saved: false, cancelled: true }, false]);
    assert.equal(existsSync(target), false);
  });

  await check("a dead GPU process is recorded, the page stays", async () => {
    await page.run("window.old = true");
    process.kill(browserProcess("gpu-process"));
    const { kind, processType } = await record();
    assert.deepEqual([kind, processType], ["child-process-gone", "GPU"]);
    await sleep(1_000);
    assert.equal(await page.run("return window.old"), true);
    rmSync(crashFile);
  });

  await check("a dead page is recorded and loaded again", async () => {
    // Not finished when the page dies: the next one must be able to record.
    const unfinished = join(temp, "unfinished.json");
    writeFileSync(answerFile, unfinished);
    await page.run("void electronAPI.capturePerformanceTrace(); await new Promise((r) => setTimeout(r, 500))");
    page.send("Page.crash").catch(() => {});
    const { kind, reason, occurredAt } = await record();
    assert.deepEqual([kind, reason], ["render-process-gone", "crashed"]);
    page = await newPage();
    assert.equal(child.exitCode, null);
    const crash = await page.run("return electronAPI.consumeLastCrash()");
    console.log(`      ${JSON.stringify(crash)}`);
    assert.deepEqual([crash.kind, crash.occurredAt], [kind, occurredAt]);
    assert.match(crash.dumpFile ?? "none", /\.dmp$/);
    assert.equal(await page.run("return electronAPI.consumeLastCrash()"), null);
    assert.equal(existsSync(crashFile), false);
    writeFileSync(answerFile, join(temp, "after.json"));
    await until("a new recording", () => page.run("return electronAPI.capturePerformanceTrace().then((r) => r.saved, () => false)"), 15_000);
    assert.equal(existsSync(unfinished), false);
    assert.ok(entries().some(({ msg, category, level }) => msg === "render_process_gone" && category === "crash" && level === "error"));
  });

  await check("a bundle after a crash comes with the dump", async () => {
    const target = join(temp, "crash.json.gz");
    writeFileSync(answerFile, target);
    assert.deepEqual(await page.run("return electronAPI.exportDiagnostics()"), { saved: true, path: target, dumpCopied: true });
    assert.equal(readFileSync(join(temp, "crash.dmp")).subarray(0, 4).toString(), "MDMP");
  });

  await check("a dead browser process gives one new shell, still hidden", async () => {
    const shown = hooks().filter((line) => line.startsWith("show-window")).length;
    await page.run("window.old = true");
    process.kill(browserProcess());
    assert.equal(await exited(child), 0, child.log);
    page = await newPage();
    const crash = await page.run("return electronAPI.consumeLastCrash()");
    console.log(`      ${JSON.stringify(crash)}`);
    assert.deepEqual([crash.kind, crash.processType], ["child-process-gone", "Browser"]);
    assert.equal(shells().length, 1);
    assert.equal(hooks().filter((line) => line.startsWith("show-window")).length, shown);
    // Nothing of the session is lost.
    assert.deepEqual(await page.run("return electronAPI.loadCredentials()"), { username: "ada" });
    await page.run(`${REQUEST} await request("/api/auth/refresh", { method: "POST" })`);
    assert.equal(seen.at(-1).headers.cookie, `hichat_refresh=${REFRESH}`);
  });

  await check("a crash that keeps coming back ends in a message", async () => {
    await page.run("window.old = true");
    page.send("Page.crash").catch(() => {});
    page = await newPage();
    assert.equal(hooks().some((line) => line.startsWith("fatal")), false);
    process.kill(browserProcess());
    await until("the message", () => hooks().some((line) => line.startsWith("fatal HiChat's display process has stopped")), 20_000);
    await until("the shell to end", () => shells().length === 0, 20_000);
    await sleep(2_000);
    assert.equal(shells().length, 0);
    assert.ok(entries().some(({ msg }) => msg === "fatal"));
    rmSync(crashFile);
  });

  await check("a panic of the shell is recorded", async () => {
    const broken = launch(undefined, { HICHAT_DESKTOP_PANIC: "1" });
    children.push(broken);
    assert.notEqual(await exited(broken), 0);
    const crash = JSON.parse(readFileSync(crashFile, "utf8"));
    assert.deepEqual([crash.kind, crash.reason, crash.processType], ["child-process-gone", "panic", "Shell"]);
    assert.match(crash.serviceName, /^src\/main\.rs:\d+$/);
    assert.equal(entries().findLast(({ msg }) => msg === "shell_panic").meta.message, "asked to panic");
  });

  await check("a normal end is no crash and closes the log", async () => {
    rmSync(crashFile);
    ({ child, page } = await start());
    await page.run("await electronAPI.clearCredentials(); await electronAPI.clearCredentials()");
    assert.equal(await page.run("return electronAPI.loadCredentials()"), null);
    assert.equal(existsSync(join(home, "credentials.bin")), false);
    await page.quit();
    assert.equal(await exited(child), 0);
    assert.equal(existsSync(crashFile), false);
    assert.equal(entries().at(-1).msg, "session_end");
    assert.equal(logs().includes(PASSWORD) || child.log.includes(PASSWORD), false);
  });
}
