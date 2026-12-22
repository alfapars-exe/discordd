// config.Load's byte limits: UPLOAD_MAX_SIZE (strconv.ParseInt) and
// DATA_EXPORT_MAX_ARCHIVE_BYTES / DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES
// (positive), then the backup block (BACKUP_INTERVAL_HOURS and
// BACKUP_INTERVAL_MINUTES are strconv.Atoi and fatal; BACKUP_DAILY_KEEP and
// TELEMETRY_RETENTION_DAYS only warn). A bad value stops the server before
// it touches the database; a good one lets it go on to the database, which
// here is a dead port, so every run exits. Each case records the exit code,
// which setting the output names and which of the fixed texts it holds. No
// database and no network are used.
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
const KEYS = ["UPLOAD_MAX_SIZE", "DATA_EXPORT_MAX_ARCHIVE_BYTES", "DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES",
  "BACKUP_INTERVAL_HOURS", "BACKUP_INTERVAL_MINUTES", "BACKUP_DAILY_KEEP", "TELEMETRY_RETENTION_DAYS"];
// Texts of the backup block's errors and warnings.
const TEXTS = ["failed to load config", "strconv.Atoi: parsing", "invalid syntax", "value out of range",
  "ignoring invalid BACKUP_DAILY_KEEP env value, using default", "ignoring invalid TELEMETRY_RETENTION_DAYS env value, using default"];
const env = { ...process.env };
for (const k of [...KEYS, "HF_TOKEN", "HETZNER_API_TOKEN"]) delete env[k];
const run = (extra) => {
  const r = spawnSync(resolve(exe), [], { cwd: dir, env: { ...env, ...base, ...extra }, encoding: "utf8", timeout: 60000 });
  const text = `${r.stdout ?? ""}\n${r.stderr ?? ""}`;
  // The value strconv quotes in its error (the two servers escape the line
  // it sits in differently, so backslashes are dropped).
  const quoted = /parsing (.*?): (?:invalid syntax|value out of range)/.exec(text)?.[1].replaceAll("\\", "") ?? null;
  return { exit: r.status, names: KEYS.filter((k) => text.includes(k)), texts: TEXTS.filter((t) => text.includes(t)), quoted };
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
  // The backup block: hours and minutes are fatal, the other two warn.
  hoursOk: { BACKUP_INTERVAL_HOURS: "6" },
  hoursPlus: { BACKUP_INTERVAL_HOURS: "+2" },
  hoursZero: { BACKUP_INTERVAL_HOURS: "0" },
  hoursNegative: { BACKUP_INTERVAL_HOURS: "-3" },
  hoursEmpty: { BACKUP_INTERVAL_HOURS: "" },
  hoursWord: { BACKUP_INTERVAL_HOURS: "two" },
  hoursFloat: { BACKUP_INTERVAL_HOURS: "1.5" },
  hoursSpace: { BACKUP_INTERVAL_HOURS: " 1" },
  hoursQuote: { BACKUP_INTERVAL_HOURS: 'a"b' },
  hoursOverflow: { BACKUP_INTERVAL_HOURS: "9223372036854775808" },
  minutesOk: { BACKUP_INTERVAL_MINUTES: "30" },
  minutesSmall: { BACKUP_INTERVAL_MINUTES: "5" },
  minutesNegative: { BACKUP_INTERVAL_MINUTES: "-20" },
  minutesEmpty: { BACKUP_INTERVAL_MINUTES: "" },
  minutesWord: { BACKUP_INTERVAL_MINUTES: "15m" },
  minutesOverflow: { BACKUP_INTERVAL_MINUTES: "99999999999999999999" },
  hoursAndMinutes: { BACKUP_INTERVAL_HOURS: "x", BACKUP_INTERVAL_MINUTES: "y" },
  archiveAndHours: { DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "0", BACKUP_INTERVAL_HOURS: "x" },
  keepOk: { BACKUP_DAILY_KEEP: "3" },
  keepZero: { BACKUP_DAILY_KEEP: "0" },
  keepNegative: { BACKUP_DAILY_KEEP: "-1" },
  keepWord: { BACKUP_DAILY_KEEP: "many" },
  keepEmpty: { BACKUP_DAILY_KEEP: "" },
  retentionOk: { TELEMETRY_RETENTION_DAYS: "7" },
  retentionZero: { TELEMETRY_RETENTION_DAYS: "0" },
  retentionNegative: { TELEMETRY_RETENTION_DAYS: "-4" },
  retentionWord: { TELEMETRY_RETENTION_DAYS: "week" },
  retentionPlus: { TELEMETRY_RETENTION_DAYS: "+7" },
  retentionEmpty: { TELEMETRY_RETENTION_DAYS: "" },
  keepAndRetention: { BACKUP_DAILY_KEEP: "x", TELEMETRY_RETENTION_DAYS: "y" },
  // A bad interval ends the load before the warnings.
  minutesAndKeep: { BACKUP_INTERVAL_MINUTES: "y", BACKUP_DAILY_KEEP: "x" },
};
for (const [name, extra] of Object.entries(cases)) out[name] = run(extra);
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`);
