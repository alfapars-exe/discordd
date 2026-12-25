/**
 * start-server.mjs — builds and runs the real Go backend for the E2E suite.
 *
 * Invoked by playwright.config.ts's first `webServer` entry. Playwright waits
 * on http://127.0.0.1:9090/api/health and tears this process down afterwards.
 *
 * Requires HICHAT_E2E_POSTGRES_DSN for a loopback, verified-mTLS PostgreSQL
 * control database. Each run creates and drops its own database.
 *
 * Port 9090 is the default because client/vite.config.ts proxies to
 * http://localhost:9090 when HICHAT_DEV_API_TARGET is unset; Playwright passes
 * E2E_SERVER_PORT and the Vite target together (HICHAT_E2E_API_PORT moves both).
 *
 * Server under test: HICHAT_E2E_SERVER=go (default) builds server/ with
 * `go build`; HICHAT_E2E_SERVER=rust copies the release build of crates/server
 * (HICHAT_E2E_RUST_BIN, default crates/server/target/release/hichat-server)
 * into the same run-local binary path. The fixture and queue probe are Go
 * tools and are built in both modes.
 *
 * Isolation: every run gets a brand-new PostgreSQL database and uploads dir under
 * e2e/.tmp/<unique-run-id>/, and the child's cwd is that directory so the Go
 * server's godotenv.Load() cannot pick up a developer's repo-root .env.
 */

import { spawn, spawnSync } from "node:child_process";
import { constants as fsConstants, copyFileSync, existsSync, lstatSync, mkdirSync, realpathSync, rmSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const E2E_DIR = resolve(HERE, "..");
const REPO_ROOT = resolve(E2E_DIR, "..");
const SERVER_DIR = join(REPO_ROOT, "server");
const TMP_ROOT = join(E2E_DIR, ".tmp");

const HOST = "127.0.0.1";
const PORT = process.env.E2E_SERVER_PORT ?? "9090";
const CLIENT_PORT = process.env.HICHAT_E2E_CLIENT_PORT || "3030";
const SERVER_KIND = process.env.HICHAT_E2E_SERVER ?? "go";
if (SERVER_KIND !== "go" && SERVER_KIND !== "rust") {
  throw new Error("[e2e-server] HICHAT_E2E_SERVER must be go or rust");
}
if (!/^[1-9][0-9]{0,4}$/.test(CLIENT_PORT) || Number(CLIENT_PORT) > 65535) {
  throw new Error("[e2e-server] HICHAT_E2E_CLIENT_PORT must be a TCP port");
}

/** The Rust release binary for HICHAT_E2E_SERVER=rust; never built here. */
function rustBinary() {
  const exe = process.platform === "win32" ? "hichat-server.exe" : "hichat-server";
  const path = resolve(process.env.HICHAT_E2E_RUST_BIN || join(REPO_ROOT, "crates", "server", "target", "release", exe));
  const stat = existsSync(path) ? lstatSync(path) : null;
  if (!stat?.isFile() || stat.isSymbolicLink()) {
    throw new Error(`[e2e-server] Rust server binary not found at ${path}; run cargo build --release in crates/server or set HICHAT_E2E_RUST_BIN`);
  }
  return path;
}

/**
 * Fixed test credentials. JWT_SECRET must be >= 32 chars and ENCRYPTION_KEY
 * exactly 64 hex chars (32-byte AES-256 key) — server/config/config.go fails
 * boot on either being missing or too short. These are throwaway values for a
 * database that is created empty and deleted after the run.
 */
const JWT_SECRET = "hichat-playwright-e2e-secret-key-not-for-production-use";
// Exactly 64 hex chars. Boot rejects an odd-length string ("invalid hex key"),
// so keep this as an obviously-countable repeated nibble run.
const ENCRYPTION_KEY = "0123456789abcdef".repeat(4);

/** Keep the newest few completed run dirs for post-mortem; never remove a live run. */
function pruneOldRuns(keep = 3) {
  if (!existsSync(TMP_ROOT)) return;
  const runs = readdirSync(TMP_ROOT)
    .filter((name) => name.startsWith("run-"))
    .map((name) => join(TMP_ROOT, name))
    .filter((path) => {
      try {
        return statSync(path).isDirectory();
      } catch {
        return false;
      }
    })
    .sort();
  for (const stale of runs.slice(0, Math.max(0, runs.length - keep))) {
    const ownerPath = join(stale, "owner.json");
    let active = false;
    try {
      const owner = JSON.parse(readFileSync(ownerPath, "utf8"));
      if (Number.isSafeInteger(owner.pid) && owner.pid > 0) {
        try {
          process.kill(owner.pid, 0);
          active = true;
        } catch (error) {
          active = error?.code === "EPERM";
        }
      }
    } catch {
      /* Missing or malformed markers are stale; only known live owners are protected. */
    }
    if (active) continue;
    // Windows can hold the .exe/.db handle briefly after a killed run; a
    // failed cleanup is cosmetic, so never let it abort the suite.
    try {
      rmSync(stale, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
  }
}

/**
 * Absolute path to the Go toolchain when we can determine one.
 *
 * Resolving beats a bare "go" lookup: PATH is per-shell and writable, so a
 * stale or shadowing entry earlier on it decides which compiler builds the
 * binary under test. GOROOT is set by actions/setup-go on CI and by most
 * local installs; when it isn't, fall back to the PATH lookup rather than
 * guessing at install locations, since a wrong absolute path fails harder
 * and less legibly than no path at all.
 */
function resolveGo() {
  const goroot = process.env.GOROOT;
  if (goroot) {
    const candidate = join(goroot, "bin", process.platform === "win32" ? "go.exe" : "go");
    if (existsSync(candidate)) return candidate;
  }
  return "go";
}

function buildServer(runDir) {
  const binName = process.platform === "win32" ? "hichat-e2e.exe" : "hichat-e2e";
  const probeName = process.platform === "win32" ? "hichat-e2e-queue-probe.exe" : "hichat-e2e-queue-probe";
  const realTmpRoot = realpathSync(TMP_ROOT);
  const realRunDir = realpathSync(runDir);
  const runRelative = relative(realTmpRoot, realRunDir);
  if (!runRelative || runRelative === ".." || runRelative.startsWith(`..${sep}`)) {
    throw new Error("[e2e-server] unique run directory escaped disposable root");
  }
  const runStat = lstatSync(runDir);
  if (!runStat.isDirectory() || runStat.isSymbolicLink()) {
    throw new Error("[e2e-server] unique run directory must be a real directory");
  }
  const binDir = join(runDir, "bin");
  mkdirSync(binDir);
  const binStat = lstatSync(binDir);
  if (!binStat.isDirectory() || binStat.isSymbolicLink()) {
    throw new Error("[e2e-server] binary output directory must be a real directory");
  }
  const realBinDir = realpathSync(binDir);
  const binRelative = relative(realRunDir, realBinDir);
  if (!binRelative || binRelative === ".." || binRelative.startsWith(`..${sep}`)) {
    throw new Error("[e2e-server] binary output directory escaped unique run directory");
  }
  const binPath = join(binDir, binName);
  const probePath = join(binDir, probeName);
  if (existsSync(binPath) || existsSync(probePath)) {
    throw new Error("[e2e-server] binary output path already exists");
  }

  const goBin = resolveGo();
  const started = Date.now();
  if (SERVER_KIND === "rust") {
    const source = rustBinary();
    console.log(`[e2e-server] using Rust server ${source} -> ${binPath}`);
    copyFileSync(source, binPath, fsConstants.COPYFILE_EXCL);
  } else {
    console.log(`[e2e-server] ${goBin} build (CGO_ENABLED=0) -> ${binPath}`);
    const res = spawnSync(goBin, ["build", "-o", binPath, "."], {
      cwd: SERVER_DIR,
      stdio: "inherit",
      // The product and fixture both use the pure-Go PostgreSQL driver.
      env: { ...process.env, CGO_ENABLED: "0" },
    });
    if (res.error) throw res.error;
    if (res.status !== 0) {
      throw new Error(`[e2e-server] go build failed with exit code ${res.status}`);
    }
  }
  const builtBin = lstatSync(binPath);
  if (!builtBin.isFile() || builtBin.isSymbolicLink() || dirname(realpathSync(binPath)) !== realBinDir) {
    throw new Error("[e2e-server] server binary was not created inside the owned run directory");
  }
  const probe = spawnSync(goBin, ["build", "-o", probePath, join(E2E_DIR, "scripts", "queue-probe.go")], {
    cwd: SERVER_DIR,
    stdio: "inherit",
    env: { ...process.env, CGO_ENABLED: "0" },
  });
  if (probe.error) throw probe.error;
  if (probe.status !== 0) throw new Error(`[e2e-server] queue probe build failed with exit code ${probe.status}`);
  const builtProbe = lstatSync(probePath);
  if (!builtProbe.isFile() || builtProbe.isSymbolicLink() || dirname(realpathSync(probePath)) !== realBinDir) {
    throw new Error("[e2e-server] queue probe was not created inside the owned run directory");
  }
  console.log(`[e2e-server] build finished in ${((Date.now() - started) / 1000).toFixed(1)}s`);
  const fixturePath = join(binDir, process.platform === "win32" ? "hichat-e2e-pg-fixture.exe" : "hichat-e2e-pg-fixture");
  const fixture = spawnSync(goBin, ["build", "-o", fixturePath, join(E2E_DIR, "scripts", "pg-fixture.go")], {cwd: SERVER_DIR, stdio: "inherit", env: {...process.env, CGO_ENABLED: "0"}});
  if (fixture.error || fixture.status !== 0) throw new Error("cannot build PostgreSQL E2E fixture");
  return binPath;
}

function main() {
  mkdirSync(TMP_ROOT, { recursive: true });
  const tmpStat = lstatSync(TMP_ROOT);
  if (!tmpStat.isDirectory() || tmpStat.isSymbolicLink()) {
    throw new Error("[e2e-server] disposable root must be a real directory");
  }
  pruneOldRuns();

  const runId = process.env.HICHAT_E2E_RUN_ID ?? "";
  if (!/^run-\d+-\d+-[a-f0-9]{16}$/.test(runId)) {
    throw new Error("[e2e-server] Playwright must provide a unique HICHAT_E2E_RUN_ID");
  }
  const voicePort = process.env.HICHAT_E2E_LIVEKIT_PORT;
  if (voicePort !== undefined && (!/^[1-9][0-9]{0,4}$/.test(voicePort) || Number(voicePort) > 65535)) {
    throw new Error("HICHAT_E2E_LIVEKIT_PORT must be a loopback fixture port");
  }
  const runDir = join(TMP_ROOT, runId);
  const uploadDir = join(runDir, "uploads");
  mkdirSync(runDir);
  mkdirSync(uploadDir);

  const binPath = buildServer(runDir);
  const ownerPath = join(runDir, "owner.json");
  writeFileSync(ownerPath, JSON.stringify({ pid: process.pid }), { mode: 0o600 });

  const fixturePath = join(runDir, "bin", process.platform === "win32" ? "hichat-e2e-pg-fixture.exe" : "hichat-e2e-pg-fixture");
  const fixtureEnv = {...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: ""};
  const prepared = spawnSync(fixturePath, ["create", runDir, runId], {env: fixtureEnv, encoding: "utf8", timeout: 30_000});
  if (prepared.error || prepared.status !== 0) throw new Error("PostgreSQL fixture creation failed; configure HICHAT_E2E_POSTGRES_DSN for a verified loopback hichat_e2e_control database");
  const databaseURL = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;
  let dropped = false;
  const dropDatabase = () => { if (!dropped) { dropped = true; spawnSync(fixturePath, ["drop", runDir, runId], {env: fixtureEnv, stdio: "ignore", timeout: 30_000}); } };
  const env = {
    ...process.env,
    SERVER_HOST: HOST,
    SERVER_PORT: PORT,
    DATABASE_PATH: "",
    DATABASE_URL: databaseURL,
    HICHAT_PG_CA_PEM: "",
    HICHAT_PG_CERT_PEM: "",
    HICHAT_PG_KEY_PEM: "",
    UPLOAD_DIR: uploadDir,
    // Keep data-export ZIPs inside this exact disposable run, beside uploads.
    // The repository stores private archives under DATA_EXPORT_DIR; leaving
    // its default relative path would still be run-local only because cwd is
    // runDir, but pinning it prevents a future cwd change from writing into
    // workspace data.
    DATA_EXPORT_DIR: join(runDir, "exports"),
    JWT_SECRET,
    ENCRYPTION_KEY,
    // HF_TOKEN empty => BackupConfig.Enabled=false, so no bucket sync runs.
    HF_TOKEN: "",
    // livekit-server --dev credentials apply only to the opted-in local fixture.
    LIVEKIT_URL: voicePort ? `ws://127.0.0.1:${voicePort}` : "",
    LIVEKIT_API_KEY: voicePort ? "devkey" : "",
    LIVEKIT_API_SECRET: voicePort ? "secret" : "",
    // Optional integrations off — each is disabled by an empty value.
    SENTRY_DSN: "",
    RESEND_API_KEY: process.env.HICHAT_E2E_RECOVERY_MAIL === "1" ? "local-recovery-fixture" : "",
    RESEND_BASE_URL: "http://127.0.0.1:19387/",
    RESEND_FROM: "recovery@example.test",
    APP_URL: `http://localhost:${CLIENT_PORT}/`,
    KLIPY_API_KEY: "",
    ENVIRONMENT: "development",
    // warn, not info: the access-log middleware writes a line per HTTP
    // request, and a 5-test run makes several hundred. That buries a real
    // boot failure (a malformed ENCRYPTION_KEY, say) in scrollback, which is
    // the one message anyone reads these logs for. Set E2E_LOG_LEVEL=info to
    // get the request trace back when debugging a specific failure.
    LOG_LEVEL: process.env.E2E_LOG_LEVEL ?? "warn",
    LOG_FORMAT: "text",
  };
  // These variables enable hosted-space integrations/probes. A local fixture
  // must not inherit them from an IDE or user shell.
  delete env.SPACE_ID;
  delete env.SDK_SPACE;

  console.log(`[e2e-server] starting ${SERVER_KIND} server ${binPath} on http://${HOST}:${PORT}`);
  console.log(`[e2e-server] run dir: ${runDir}`);

  const child = spawn(binPath, [], { cwd: runDir, env, stdio: "inherit" });

  child.on("exit", (code, signal) => {
    console.log(`[e2e-server] exited (code=${code} signal=${signal})`);
    rmSync(ownerPath, { force: true });
    dropDatabase();
    process.exit(code ?? 1);
  });
  child.on("error", (err) => {
    console.error(`[e2e-server] spawn failed: ${err.message}`);
    dropDatabase();
    process.exit(1);
  });

  // Playwright kills this wrapper (process tree on Windows, group on POSIX).
  // Forwarding keeps the Go process from outliving the run when it doesn't.
  const stop = () => {
    if (!child.killed) child.kill();
  };
  process.on("SIGINT", stop);
  process.on("SIGTERM", stop);
  process.on("exit", () => {
    stop();
    dropDatabase();
    rmSync(ownerPath, { force: true });
  });
}

main();
