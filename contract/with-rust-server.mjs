#!/usr/bin/env node
/**
 * Runs the contract against the Rust server (crates/server) on a brand-new
 * database, with the same environment the Go e2e launcher gives the Go server.
 *
 *   HICHAT_E2E_POSTGRES_DSN=... node contract/with-rust-server.mjs [run.mjs options]
 *
 * Builds the Rust server (cargo --offline --release) and the project's PostgreSQL fixture
 * tool (e2e/scripts/pg-fixture.go), creates a unique run database in the
 * disposable verified-TLS PostgreSQL, and drops it afterwards. Port 9091.
 */
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const PORT = process.env.RUST_CONTRACT_PORT ?? "9091";
if (!process.env.HICHAT_E2E_POSTGRES_DSN) throw new Error("set HICHAT_E2E_POSTGRES_DSN (see scripts/start-e2e-postgres.sh)");

// Release build: bcrypt at cost 12 is several times slower unoptimised, which
// shifts the rate-limit windows the auth suite measures (Retry-After).
const crate = join(root, "crates", "server");
// The build script of webrtc-sys downloads a prebuilt libwebrtc by itself,
// unverified, when LK_CUSTOM_WEBRTC is unset or names a missing directory,
// also under --offline. crates/server/tools/fetch-libwebrtc.mjs fetches and
// verifies it and prints the directory.
if (!process.env.LK_CUSTOM_WEBRTC || !existsSync(process.env.LK_CUSTOM_WEBRTC)) {
  throw new Error("set LK_CUSTOM_WEBRTC to the directory crates/server/tools/fetch-libwebrtc.mjs prints (crates/server/README.md)");
}
const built = spawnSync("cargo", ["build", "--offline", "--quiet", "--release"], { cwd: crate, stdio: "inherit" });
if (built.status !== 0) throw new Error("cargo build failed");
const exe = join(crate, "target", "release", process.platform === "win32" ? "hichat-server.exe" : "hichat-server");

const runId = `run-${Math.floor(Date.now() / 1000)}-${process.pid}-${randomBytes(8).toString("hex")}`;
const runDir = join(root, "e2e", ".tmp", runId);
mkdirSync(join(runDir, "bin"), { recursive: true });
writeFileSync(join(runDir, "owner.json"), JSON.stringify({ pid: process.pid }), { mode: 0o600 });
const fixture = join(runDir, "bin", process.platform === "win32" ? "hichat-e2e-pg-fixture.exe" : "hichat-e2e-pg-fixture");
const goBuild = spawnSync("go", ["build", "-o", fixture, join(root, "e2e", "scripts", "pg-fixture.go")], { cwd: join(root, "server"), stdio: "inherit", env: { ...process.env, CGO_ENABLED: "0" } });
if (goBuild.status !== 0) throw new Error("fixture build failed");
const fixtureEnv = { ...process.env, HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
const created = spawnSync(fixture, ["create", runDir, runId], { env: fixtureEnv, encoding: "utf8", timeout: 30_000 });
if (created.status !== 0) throw new Error(`fixture create failed: ${created.stderr}`);
const databaseURL = JSON.parse(readFileSync(join(runDir, "hichat-e2e-postgres.json"), "utf8")).url;

const server = spawn(exe, [], {
  cwd: runDir,
  env: {
    ...process.env,
    SERVER_HOST: "127.0.0.1",
    SERVER_PORT: PORT,
    DATABASE_URL: databaseURL,
    JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use",
    ENCRYPTION_KEY: "0123456789abcdef".repeat(4),
    LIVEKIT_URL: "",
    LIVEKIT_API_KEY: "",
    LIVEKIT_API_SECRET: "",
    APP_URL: "http://localhost:3030/",
    ENVIRONMENT: "development",
  },
  stdio: ["ignore", "inherit", "inherit"],
});

let finished = false;
function cleanup() {
  if (finished) return;
  finished = true;
  if (server.exitCode === null) {
    if (process.platform === "win32") spawnSync(join(process.env.SystemRoot ?? "C:\\Windows", "System32", "taskkill.exe"), ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" });
    else server.kill("SIGTERM");
  }
  spawnSync(fixture, ["drop", runDir, runId], { env: fixtureEnv, stdio: "ignore", timeout: 30_000 });
  rmSync(runDir, { recursive: true, force: true });
}
process.on("exit", cleanup);
process.on("SIGINT", () => { cleanup(); process.exit(130); });

const deadline = Date.now() + 2 * 60 * 1000;
for (;;) {
  if (server.exitCode !== null) throw new Error(`server exited early (${server.exitCode})`);
  try {
    const response = await fetch(`http://127.0.0.1:${PORT}/api/health`, { signal: AbortSignal.timeout(2000) });
    if (response.ok) break;
  } catch { /* not up yet */ }
  if (Date.now() > deadline) throw new Error("server did not become healthy in 2 minutes");
  await new Promise((resolve) => setTimeout(resolve, 500));
}

const run = spawnSync(process.execPath, [join(here, "run.mjs"), "--base", `http://127.0.0.1:${PORT}`, ...process.argv.slice(2)], { stdio: "inherit" });
cleanup();
process.exitCode = run.status ?? 1;
