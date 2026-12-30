/**
 * Desktop RAM / CPU / smoothness baseline (Windows).
 *
 * Usage:
 *   node scripts/measure-windows-resources.cjs --label baseline-2.11.133 \
 *     --exe e2e/.tmp/baseline-2.11.133/HiChat.exe --rounds 3
 *   node scripts/measure-windows-resources.cjs --shell tauri --label tauri \
 *     --exe crates/desktop/target/bench/release/hichat-desktop.exe --dist client/dist
 *
 * The Tauri program is an optimised build that still takes a test identity:
 *   cargo build --locked --release --target-dir target/bench \
 *     --config profile.release.debug-assertions=true
 *
 * What it does, per round, against a synthetic API (scripts/bench/electron-mock.cjs):
 *   idle-home     app open, server list visible, nothing selected
 *   idle-channel  a text channel open with a long plain-text history
 *   scroll        mouse-wheel scrolling up through history (CPU + frame pacing)
 *   background    window minimized
 * Each scenario settles first, then samples the launched process tree.
 *
 * Scope and limits (also written into the report):
 * - Numbers cover ONLY the process tree started by this script (root PID and
 *   descendants). Another HiChat already running on the machine is excluded.
 * - Synthetic data, no network, no voice/video. Voice and screen share need the
 *   real Go + LiveKit + PostgreSQL fixture (measure-windows-voice.cjs).
 * - Uses a separate --user-data-dir under the benchmark directory; the user's
 *   own profile is never opened.
 * - Use a copy of the app without resources/app-update.yml so the updater can
 *   never download or install anything during a run.
 */
const { _electron, chromium } = require('../e2e/node_modules/playwright');
const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { POWERSHELL, TASKKILL, sampleTree, cpuPercent } = require('./bench/process-tree.cjs');
const { installElectronMocks } = require('./bench/electron-mock.cjs');

const args = Object.fromEntries(process.argv.slice(2).reduce((pairs, value, index, all) => {
  if (value.startsWith('--')) pairs.push([value.slice(2), all[index + 1]]);
  return pairs;
}, []));
const label = args.label;
const shell = args.shell || 'electron';
if (!['electron', 'tauri'].includes(shell)) throw Error('--shell must be electron or tauri');
const exe = path.resolve(args.exe || '');
const rounds = Number(args.rounds || 3);
const settleMs = Number(args['settle-ms'] || 20000);
const sampleMs = Number(args['sample-ms'] || 60000);
const intervalMs = Number(args['interval-ms'] || 5000);
const scrollMs = Number(args['scroll-ms'] || 20000);
const outDir = path.resolve(args.out || path.join(__dirname, '..', 'e2e', '.tmp', 'bench'));
if (!/^[a-z0-9.-]+$/.test(label || '')) throw Error('Use --label with lowercase letters, digits, dots or dashes');
if (!fs.existsSync(exe)) throw Error(`Executable not found: ${exe}`);
if (shell === 'electron' && fs.existsSync(path.join(path.dirname(exe), 'resources', 'app-update.yml'))) {
  throw Error('Remove resources/app-update.yml from the benchmark copy so the updater stays inert');
}
if (shell === 'tauri') {
  if (!fs.existsSync(path.join(args.dist || '', 'index.html'))) throw Error('Use --dist with the client build');
  if (!fs.readFileSync(exe).includes('HICHAT_DESKTOP_')) {
    throw Error('Not a bench build: it would open the real profile. See the usage above.');
  }
}
fs.mkdirSync(outDir, { recursive: true });

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const mb = (bytes) => Math.round((bytes / (1024 * 1024)) * 10) / 10;
const median = (values) => {
  const v = values.filter((x) => typeof x === 'number').sort((a, b) => a - b);
  if (!v.length) return null;
  const m = Math.floor(v.length / 2);
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
};
const nearestRank = (values, p) => {
  const v = values.filter((x) => typeof x === 'number').sort((a, b) => a - b);
  return v.length ? v[Math.min(v.length - 1, Math.ceil((p / 100) * v.length) - 1)] : null;
};

/** Samples the tree every intervalMs for durationMs; returns compact stats. */
async function measureWindow(rootPid, durationMs, during) {
  const samples = [sampleTree(rootPid)];
  const started = Date.now();
  const work = during ? during() : null;
  while (Date.now() - started < durationMs) {
    await sleep(Math.min(intervalMs, durationMs - (Date.now() - started)));
    samples.push(sampleTree(rootPid));
  }
  const extra = work ? await work : null;
  const cpu = [];
  for (let i = 1; i < samples.length; i += 1) cpu.push(cpuPercent(samples[i - 1], samples[i]));
  const last = samples[samples.length - 1];
  return {
    samples: samples.length,
    privateMB: { median: mb(median(samples.map((s) => s.privateBytes))), max: mb(Math.max(...samples.map((s) => s.privateBytes))) },
    workingSetMB: { median: mb(median(samples.map((s) => s.workingSet))), max: mb(Math.max(...samples.map((s) => s.workingSet))) },
    cpuPercentOfOneCore: { overall: round(cpuPercent(samples[0], last)), median: round(median(cpu)), p95: round(nearestRank(cpu, 95)) },
    processCount: last.processCount,
    byImage: Object.fromEntries(Object.entries(last.byImage).map(([name, e]) => [name, { count: e.count, privateMB: mb(e.privateBytes), workingSetMB: mb(e.workingSet) }])),
    ...(extra ? { interaction: extra } : {}),
  };
}
const round = (x) => (typeof x === 'number' ? Math.round(x * 100) / 100 : null);

/** Electron's own view, kept only as a cross-check of the OS counters. */
async function appMetrics(app) {
  return app.evaluate(({ app: electronApp }) => electronApp.getAppMetrics().map((m) => ({
    type: m.type, privateKB: m.memory.privateBytes ?? null, workingSetKB: m.memory.workingSetSize, cpuPercent: m.cpu.percentCPUUsage,
  }))).catch(() => null);
}

/**
 * Starts the app and returns a uniform handle. Electron is driven by
 * Playwright's _electron; Tauri (WebView2) is started as a plain process and
 * reached over CDP, which WebView2 exposes when given a debugging port.
 */
async function launch(profile) {
  if (shell === 'electron') {
    const app = await _electron.launch({
      executablePath: exe, args: [`--user-data-dir=${profile}`], timeout: 90000,
      env: { ...process.env, ELECTRON_FORCE_PROD: '1' },
    });
    return {
      rootPid: app.process().pid,
      context: app.context(),
      alive: () => app.process().exitCode === null,
      mainWindow: () => findWindow(() => app.windows(), (u) => u.startsWith('app://') && !u.includes('overlay')),
      metrics: () => appMetrics(app),
      close: async () => {
        await app.evaluate(({ app: electronApp }) => electronApp.exit(0)).catch(() => {});
        await app.close().catch(() => {});
      },
    };
  }
  const port = 9300 + Math.floor(Math.random() * 500);
  const child = spawn(exe, [], {
    env: {
      ...process.env,
      // Read only by a build with debug assertions; any other build would use
      // the installed app's own folders, so it is refused above.
      HICHAT_DESKTOP_IDENTITY: `net.hichat.app.bench.${label}`,
      HICHAT_DESKTOP_DATA: profile,
      HICHAT_DESKTOP_DIST: path.resolve(args.dist),
      HICHAT_DESKTOP_BROWSER_ARGS: `--remote-debugging-port=${port}`,
    },
    stdio: 'ignore',
    windowsHide: false,
  });
  let browser = null;
  const deadline = Date.now() + 60000;
  while (!browser && Date.now() < deadline) {
    browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`).catch(() => null);
    if (!browser) await sleep(500);
  }
  if (!browser) { killTree(child.pid); throw Error('Could not reach WebView2 over CDP'); }
  const context = browser.contexts()[0];
  return {
    rootPid: child.pid,
    context,
    alive: () => child.exitCode === null,
    mainWindow: () => findWindow(() => context.pages(), (u) => u.startsWith('app://hichat/') && !u.includes('overlay')),
    metrics: async () => null,
    close: async () => { await browser.close().catch(() => {}); killTree(child.pid); },
  };
}

/** Ends only the tree this script started. */
function killTree(pid) {
  try { execFileSync(TASKKILL, ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' }); } catch { /* already gone */ }
}

/**
 * Shows the root process's top-level window with ShowWindow (6 = minimize,
 * 9 = restore) and, for restore, asks for the foreground. Same call for both
 * shells. Windows may refuse the foreground request; frame pacing then shows it.
 */
function showWindow(rootPid, command) {
  // The window may belong to any process of the tree (Electron does not keep
  // it on the root process), so look at every pid and use the first that has one.
  const pids = sampleTree(rootPid).pids.join(',');
  const script = `Add-Type -Namespace B -Name W -MemberDefinition '[DllImport("user32.dll")] public static extern bool ShowWindow(System.IntPtr h, int c); [DllImport("user32.dll")] public static extern bool SetForegroundWindow(System.IntPtr h);';` +
    `$p = Get-Process -Id ${pids} -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1; ` +
    `if ($p) { [B.W]::ShowWindow($p.MainWindowHandle, ${command}) | Out-Null; ` +
    (command === 9 ? `[B.W]::SetForegroundWindow($p.MainWindowHandle) | Out-Null; ` : '') + `'ok:' + $p.ProcessName } else { 'no-window' }`;
  return execFileSync(POWERSHELL, ['-NoProfile', '-NonInteractive', '-Command', script], { encoding: 'utf8', windowsHide: true }).trim();
}
const minimizeWindow = (pid) => showWindow(pid, 6);

async function runRound(index) {
  const profile = path.join(outDir, `${label}-profile`);
  const result = { round: index, scenarios: {}, errors: [] };
  const launchedAt = Date.now();
  const app = await launch(profile);
  try {
    const { rootPid } = app;
    // The first page may still be about:blank, whose target closes.
    await app.mainWindow();
    await installElectronMocks(app.context, { delayMs: 250, totalMessages: 1000 });
    // A single-instance lock collision would make the new process quit or
    // hand off to an already running HiChat. Refuse to measure in that case.
    await sleep(3000);
    if (!app.alive()) throw Error('Launched app exited at once: single-instance lock collision? Close other HiChat windows and retry.');
    const page = await app.mainWindow();
    page.on('pageerror', (e) => result.errors.push(e.message.slice(0, 300)));
    // The renderer uses relative asset paths. Electron's app:// handler serves
    // them from any route; Tauri's default asset resolver does not, so a reload
    // on a deep route breaks there. Start from the root in both shells.
    await page.goto(new URL('/', page.url()).href);
    await page.locator('.server-rail').waitFor({ timeout: 60000 });
    result.readyMs = Date.now() - launchedAt;

    await sleep(settleMs);
    result.scenarios['idle-home'] = await measureWindow(rootPid, sampleMs);
    result.scenarios['idle-home'].appMetrics = await app.metrics();

    await page.locator('[data-keyboard-reorder-id="bench-server"]').first().click();
    await page.getByText('bench-general', { exact: true }).first().click();
    await page.locator('.messages-scroll').first().waitFor({ timeout: 30000 });
    await page.getByText('Author 1', { exact: false }).first().waitFor({ timeout: 30000 });
    await sleep(settleMs);
    result.scenarios['idle-channel'] = await measureWindow(rootPid, sampleMs);
    result.scenarios['idle-channel'].appMetrics = await app.metrics();

    result.foreground = showWindow(rootPid, 9);
    await sleep(1000);
    result.scenarios.scroll = await measureWindow(rootPid, scrollMs, () => scrollHistory(page, scrollMs));

    result.minimize = minimizeWindow(rootPid);
    await sleep(settleMs);
    result.scenarios.background = await measureWindow(rootPid, sampleMs);
    result.scenarios.background.appMetrics = await app.metrics();
  } finally {
    await app.close();
  }
  return result;
}

async function findWindow(list, match) {
  const deadline = Date.now() + 30000;
  while (Date.now() < deadline) {
    const main = list().find((w) => match(w.url()));
    if (main) return main;
    await sleep(250);
  }
  throw Error('No main renderer window');
}

/** Wheel-scrolls up through history; records frame pacing in the renderer. */
async function scrollHistory(page, durationMs) {
  const box = await page.locator('.messages-scroll').first().boundingBox();
  if (!box) throw Error('Message list not visible');
  await page.evaluate(() => {
    const frames = [];
    let last = performance.now();
    window.__benchFrames = frames;
    window.__benchFramesOn = true;
    const tick = (now) => { frames.push(now - last); last = now; if (window.__benchFramesOn) requestAnimationFrame(tick); };
    requestAnimationFrame(tick);
  });
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  const started = Date.now();
  while (Date.now() - started < durationMs) {
    await page.mouse.wheel(0, -400);
    await sleep(50);
  }
  const frames = await page.evaluate(() => { window.__benchFramesOn = false; return window.__benchFrames; });
  const requests = await page.evaluate(() => window.__benchRequests.filter((r) => r.path.endsWith('/messages')).length);
  const longFrames = frames.filter((f) => f > 50).length;
  return {
    frames: frames.length,
    fps: round(frames.length / (durationMs / 1000)),
    frameMs: { median: round(median(frames)), p95: round(nearestRank(frames, 95)), p99: round(nearestRank(frames, 99)), max: round(Math.max(...frames)) },
    longFramesOver50ms: longFrames,
    // A hidden or covered window gets ~1 fps from the browser's rAF throttling;
    // such a round says nothing about smoothness and is left out of the summary.
    valid: frames.length / (durationMs / 1000) >= 30,
    historyPagesRequested: requests,
  };
}

function summarize(roundsOut) {
  const names = Object.keys(roundsOut[0]?.scenarios || {});
  return Object.fromEntries(names.map((name) => {
    const list = roundsOut.map((r) => r.scenarios[name]).filter(Boolean);
    return [name, {
      privateMB: median(list.map((s) => s.privateMB.median)),
      workingSetMB: median(list.map((s) => s.workingSetMB.median)),
      cpuPercentOfOneCore: median(list.map((s) => s.cpuPercentOfOneCore.overall)),
      processCount: median(list.map((s) => s.processCount)),
      ...(name === 'scroll' ? {
        validRounds: list.filter((s) => s.interaction?.valid).length,
        fps: median(list.filter((s) => s.interaction?.valid).map((s) => s.interaction.fps)),
        frameP95Ms: median(list.filter((s) => s.interaction?.valid).map((s) => s.interaction.frameMs.p95)),
        longFramesOver50ms: median(list.filter((s) => s.interaction?.valid).map((s) => s.interaction.longFramesOver50ms)),
        cpuPercentOfOneCore: median(list.filter((s) => s.interaction?.valid).map((s) => s.cpuPercentOfOneCore.overall)),
      } : {}),
    }];
  }));
}

(async () => {
  const roundsOut = [];
  for (let i = 0; i < rounds; i += 1) {
    const r = await runRound(i);
    roundsOut.push(r);
    console.log(JSON.stringify({ round: i, readyMs: r.readyMs, summary: summarize([r]) }));
  }
  const report = {
    label,
    shell,
    executable: exe,
    measuredAt: new Date().toISOString(),
    machine: { cpu: os.cpus()[0]?.model, logicalCores: os.cpus().length, totalMemGB: Math.round(os.totalmem() / 2 ** 30), os: `${os.type()} ${os.release()}` },
    method: {
      scope: 'process tree of the launched root PID (Win32_Process ParentProcessId walk); other processes excluded',
      memory: 'PrivatePageCount (private committed) and WorkingSetSize (resident, includes shared pages), summed over the tree',
      cpu: 'delta of summed Kernel+User time / wall time, percent of ONE logical core',
      settleMs, sampleMs, intervalMs, scrollMs, rounds,
      fixture: 'synthetic renderer fetch/WS mocks, 250 ms response delay, 1000 plain-text messages, 12 members, no network, no media',
      crossCheck: 'Electron app.getAppMetrics() recorded per scenario (Electron only)',
      background: 'main window of the process tree minimized with user32 ShowWindow(SW_MINIMIZE), same call for every shell',
    },
    limitations: [
      'Synthetic data only; no production network latency, no E2EE, no voice/video/screen share',
      'Same machine also runs other software (including possibly another HiChat); only this tree is counted, but shared CPU/disk contention is not controlled',
      'Round 0 starts from an empty profile; later rounds reuse it (warm metadata)',
      'Electron: updater disabled by removing app-update.yml from the benchmark copy',
      'Tauri: optimised build with debug assertions on, which only a test identity needs',
      'The overlay is not open in any scenario: it needs a game in front',
    ],
    summary: summarize(roundsOut),
    rounds: roundsOut,
  };
  const file = path.join(outDir, `resources-${label}.json`);
  fs.writeFileSync(file, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`wrote ${file}`);
})().catch((error) => { console.error(error); process.exitCode = 1; });
