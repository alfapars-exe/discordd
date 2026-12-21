// config.Load's byte limits: UPLOAD_MAX_SIZE (strconv.ParseInt) and
// DATA_EXPORT_MAX_ARCHIVE_BYTES / DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES
// (positive). A bad value stops the server before it touches the database;
// a good one lets it go on to the database, which here is a dead port, so
// every run exits. Each case records the exit code and which setting the
// output names. No database and no network are used.
// Usage: node contract/parity/config-strict.mjs <server-exe> <port>
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

const [exe, port] = process.argv.slice(2);
const dir = mkdtempSync(join(tmpdir(), "hichat-config-strict-"));
process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
const base = {
  SERVER_HOST: "127.0.0.1", SERVER_PORT: port, DATABASE_URL: "postgres://u:p@127.0.0.1:1/db?sslmode=require",
  JWT_SECRET: "x".repeat(40), ENCRYPTION_KEY: "ab".repeat(32), HICHAT_BACKEND_OWNER_WAIT: "1s",
};
const KEYS = ["UPLOAD_MAX_SIZE", "DATA_EXPORT_MAX_ARCHIVE_BYTES", "DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES"];
const env = { ...process.env };
for (const k of KEYS) delete env[k];
const run = (extra) => {
  const r = spawnSync(resolve(exe), [], { cwd: dir, env: { ...env, ...base, ...extra }, encoding: "utf8", timeout: 60000 });
  const text = `${r.stdout ?? ""}\n${r.stderr ?? ""}`;
  return { exit: r.status, names: KEYS.filter((k) => text.includes(k)) };
};
const out = {};
const cases = {
  defaults: {},
  uploadOk: { UPLOAD_MAX_SIZE: "1048576" },
  uploadPlus: { UPLOAD_MAX_SIZE: "+5" },
  uploadNegative: { UPLOAD_MAX_SIZE: "-1" },
  uploadZero: { UPLOAD_MAX_SIZE: "0" },
  uploadEmpty: { UPLOAD_MAX_SIZE: "" },
  uploadWord: { UPLOAD_MAX_SIZE: "25MB" },
  uploadSpace: { UPLOAD_MAX_SIZE: " 5" },
  uploadFloat: { UPLOAD_MAX_SIZE: "1.5" },
  uploadOverflow: { UPLOAD_MAX_SIZE: "9223372036854775808" },
  uploadUnderscore: { UPLOAD_MAX_SIZE: "1_000" },
  archiveOk: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "1000" },
  archiveZero: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "0" },
  archiveNegative: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "-5" },
  archiveEmpty: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "" },
  archiveWord: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "big" },
  totalZero: { DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "0" },
  totalWord: { DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "x" },
  totalOk: { DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "+7" },
  // config.Load's order: UPLOAD first, then ARCHIVE, then TOTAL.
  uploadAndArchive: { UPLOAD_MAX_SIZE: "x", DATA_EXPORT_MAX_ARCHIVE_BYTES: "0", DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "0" },
  archiveAndTotal: { DATA_EXPORT_MAX_ARCHIVE_BYTES: "0", DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "0" },
};
for (const [name, extra] of Object.entries(cases)) out[name] = run(extra);
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`);
