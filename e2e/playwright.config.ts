/**
 * Playwright config for the HiChat! E2E suite.
 *
 * Stack under test:
 *   1. The real Go backend, built with CGO_ENABLED=0 into e2e/.tmp/ and run
 *      against a fresh PostgreSQL database per run (see scripts/start-server.mjs).
 *   2. The Vite dev server, which already proxies /api and /ws to :9090
 *      (client/vite.config.ts). Set HICHAT_E2E_PRODUCTION_CLIENT=1 to build
 *      and serve the production bundle through Vite preview.
 *
 * Both are declared as `webServer` entries so Playwright owns their lifecycle
 * and tears them down even when the run fails.
 *
 * The suite pins the API port and passes its loopback URL to Vite through
 * HICHAT_DEV_API_TARGET so the browser and fixtures use the same API.
 *
 * baseURL uses `localhost` deliberately: the hichat_media attachment cookie is
 * set with Secure + SameSite=None (server/handlers/auth.go), and Chromium only
 * accepts Secure cookies from a trustworthy origin. http://localhost qualifies;
 * a LAN IP would not, and every image assertion would fail as a 401.
 *
 * Local setup and PostgreSQL prerequisites are documented in e2e/README.md.
 */

import { defineConfig, devices } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { join } from "node:path";

// Defaults match client/vite.config.ts and CI. A developer whose 3030/9090
// are taken may move both with HICHAT_E2E_CLIENT_PORT / HICHAT_E2E_API_PORT
// (loopback only); specs that pin the http://localhost:3030 origin then fail.
function e2ePort(name: string, fallback: number): number {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return fallback;
  if (!/^[1-9][0-9]{0,4}$/.test(raw) || Number(raw) > 65535) throw new Error(`${name} must be a TCP port`);
  return Number(raw);
}
const CLIENT_PORT = e2ePort("HICHAT_E2E_CLIENT_PORT", 3030);
const SERVER_PORT = e2ePort("HICHAT_E2E_API_PORT", 9090);
// HICHAT_E2E_SERVER=go (default) builds the Go server; rust runs the release
// build of crates/server (scripts/start-server.mjs).
if (!["go", "rust"].includes(process.env.HICHAT_E2E_SERVER ?? "go")) throw new Error("HICHAT_E2E_SERVER must be go or rust");
const BASE_URL = `http://localhost:${CLIENT_PORT}`;
export const E2E_RUN_ID = process.env.HICHAT_E2E_RUN_ID
  ?? `run-${Date.now()}-${process.pid}-${randomBytes(8).toString("hex")}`;
if (!/^run-\d+-\d+-[a-f0-9]{16}$/.test(E2E_RUN_ID)) {
  throw new Error("HICHAT_E2E_RUN_ID must be a valid generated run identity");
}
// Playwright worker processes inherit this value when they load test helpers.
process.env.HICHAT_E2E_RUN_ID = E2E_RUN_ID;

/**
 * Credentials for the single account the run shares, written by
 * tests/auth.setup.ts and read by helpers.ts's loginAsTestUser().
 *
 * Deliberately NOT a Playwright storageState file. The session is carried by
 * the HttpOnly hichat_refresh cookie (the access token is never mirrored into
 * localStorage), and authService.RefreshToken rotates that cookie, invalidating
 * the previous value server-side. A shared storageState therefore works for
 * exactly one spec and then bounces every later context to /login. Logging in
 * per test is both correct and cheap — handlers/auth.go resets the login rate
 * limiter on success, so successful logins never accumulate toward the cap.
 */
export const ACCOUNT_FILE = join(__dirname, ".tmp", "account.json");
export const CHANNEL_NOTIFICATION_FIXTURE_FILE = join(__dirname, ".tmp", "channel-notification-fixture.json");
export const PENDING_NOTIFICATION_RECIPIENT_FILE = join(__dirname, ".tmp", "notification-recipient-pending.json");

// Account-level recovery/preferences scenarios own independent run databases.
const isolatedProfiles = [
  { enabled: process.env.HICHAT_E2E_CRYPTO_RECOVERY === "1", pattern: /crypto-recovery\.spec\.ts/ },
  { enabled: process.env.HICHAT_E2E_RECOVERY_MAIL === "1", pattern: /recovery-mail\.spec\.ts/ },
  { enabled: process.env.HICHAT_E2E_PREFERENCE_ISOLATION === "1", pattern: /preferences-isolation\.spec\.ts/ },
].filter(profile => profile.enabled);
if (isolatedProfiles.length > 1) throw new Error("Select only one isolated E2E profile");
const isolatedSpec = isolatedProfiles[0]?.pattern;

export default defineConfig({
  testDir: "./tests",
  testMatch: isolatedSpec,
  outputDir: "./test-results",
  globalTeardown: "./scripts/cleanup-test-credentials.mjs",

  // Tests share the disposable backend and fixture identities. Message tests
  // provision fresh servers/channels; notification tests reset their fixture.
  // One worker serializes these identity and fixture lifecycle operations.
  fullyParallel: false,
  workers: 1,

  forbidOnly: !!process.env.CI,
  failOnFlakyTests: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? [["github"], ["list"], ["html", { open: "never" }]] : [["list"], ["html", { open: "never" }]],

  timeout: 120_000,
  expect: { timeout: 15_000 },

  use: {
    baseURL: BASE_URL,
    // These tests type generated credentials into real forms. Traces can retain
    // action arguments and DOM snapshots, so keep them off for this suite.
    trace: "off",
    screenshot: "only-on-failure",
    video: "retain-on-failure",
    navigationTimeout: 30_000,
    actionTimeout: 15_000,
  },

  projects: [
    {
      // Registers the one account the whole run shares. Split out as its own
      // project because POST /api/auth/register is rate limited to 3 per 10
      // minutes per IP (server/init_services.go) — a per-test registration
      // would 429 the suite on the fourth test, and again on any retry.
      name: "setup",
      testMatch: /auth\.setup\.ts/,
      use: { ...devices["Desktop Chrome"] },
    },
    {
      name: "chromium",
      testIgnore: isolatedSpec ? /auth\.setup\.ts/
        : [/auth\.setup\.ts/, /recovery-mail\.spec\.ts/, /crypto-recovery\.spec\.ts/, /preferences-isolation\.spec\.ts/],
      dependencies: ["setup"],
      use: { ...devices["Desktop Chrome"] },
    },
    {
      name: "webkit-smoke",
      testMatch: /webkit-smoke\.spec\.ts/,
      use: { ...devices["Desktop Safari"] },
    },
  ],

  webServer: [
    {
      command: "node ./scripts/start-server.mjs",
      cwd: __dirname,
      url: `http://127.0.0.1:${SERVER_PORT}/api/health`,
      // Generous: a cold `go build` on a clean module cache dominates this.
      timeout: 300_000,
      // Never adopt a developer's running dev server — it would be pointed at
      // their real database rather than the throwaway one.
      reuseExistingServer: false,
      // Do not let a developer's E2E_SERVER_PORT redirect the isolated API.
      env: { E2E_SERVER_PORT: String(SERVER_PORT), HICHAT_E2E_RUN_ID: E2E_RUN_ID },
      stdout: "pipe",
      stderr: "pipe",
    },
    {
      command: process.env.HICHAT_E2E_PRODUCTION_CLIENT === "1"
        ? `npm run build -- --base=/ && npm run preview -- --host localhost --port ${CLIENT_PORT} --strictPort`
        : CLIENT_PORT === 3030 ? "npm run dev" : `npm run dev -- --port ${CLIENT_PORT} --strictPort`,
      cwd: join(__dirname, "..", "client"),
      url: BASE_URL,
      // Vite's first cold dep-optimize pass on this client is slow.
      timeout: 180_000,
      // Never reuse a developer Vite process: it may proxy credentials to a
      // non-disposable API. Always spawn Vite with the isolated loopback API.
      reuseExistingServer: false,
      env: { HICHAT_DEV_API_TARGET: `http://127.0.0.1:${SERVER_PORT}` },
      stdout: "pipe",
      stderr: "pipe",
    },
  ],
});
