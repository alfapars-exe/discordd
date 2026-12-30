#!/usr/bin/env node
/**
 * Runs the contract against a freshly started Go server on a brand-new database.
 *
 *   HICHAT_E2E_POSTGRES_DSN=... node contract/with-go-server.mjs [run.mjs options]
 *
 * Uses the project's own e2e launcher (e2e/scripts/start-server.mjs), which builds
 * the server, creates a unique database in the loopback verified-TLS PostgreSQL
 * named by HICHAT_E2E_POSTGRES_DSN, and drops it on exit. Start that PostgreSQL
 * with scripts/start-e2e-postgres.sh. Port 9090, as the launcher requires.
 */
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
if (!process.env.HICHAT_E2E_POSTGRES_DSN) throw new Error("set HICHAT_E2E_POSTGRES_DSN (see scripts/start-e2e-postgres.sh)");

const runId = `run-${Math.floor(Date.now() / 1000)}-${process.pid}-${randomBytes(8).toString("hex")}`;
const server = spawn(process.execPath, [join(root, "e2e", "scripts", "start-server.mjs")], {
  cwd: root,
  env: { ...process.env, HICHAT_E2E_RUN_ID: runId, E2E_LOG_LEVEL: process.env.E2E_LOG_LEVEL ?? "warn" },
  stdio: ["ignore", "inherit", "inherit"],
});

function stop() {
  if (server.exitCode !== null) return;
  // The launcher drops its database on SIGTERM/SIGINT. On Windows a signal cannot
  // be delivered, so end the tree; the database lives in the disposable fixture.
  if (process.platform === "win32") spawnSync(join(process.env.SystemRoot ?? "C:\\Windows", "System32", "taskkill.exe"), ["/PID", String(server.pid), "/T", "/F"], { stdio: "ignore" });
  else server.kill("SIGTERM");
}
process.on("exit", stop);
process.on("SIGINT", () => { stop(); process.exit(130); });

const deadline = Date.now() + 10 * 60 * 1000;
for (;;) {
  if (server.exitCode !== null) throw new Error(`server exited early (${server.exitCode})`);
  try {
    const response = await fetch("http://127.0.0.1:9090/api/health", { signal: AbortSignal.timeout(2000) });
    if (response.ok) break;
  } catch { /* not up yet */ }
  if (Date.now() > deadline) throw new Error("server did not become healthy in 10 minutes");
  await new Promise((resolve) => setTimeout(resolve, 1000));
}

const run = spawnSync(process.execPath, [join(here, "run.mjs"), "--base", "http://127.0.0.1:9090", ...process.argv.slice(2)], { stdio: "inherit" });
stop();
process.exitCode = run.status ?? 1;
