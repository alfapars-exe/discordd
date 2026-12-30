// config.Load's byte limits: UPLOAD_MAX_SIZE (strconv.ParseInt) and
// DATA_EXPORT_MAX_ARCHIVE_BYTES / DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES
// (positive), then the backup block (BACKUP_INTERVAL_HOURS and
// BACKUP_INTERVAL_MINUTES are strconv.Atoi and fatal; BACKUP_DAILY_KEEP and
// TELEMETRY_RETENTION_DAYS only warn). A bad value stops the server before
// it touches the database; a good one lets it go on to the database, which
// here is a dead port, so every run exits. Each case records the exit code,
// which setting the output names and which of the fixed texts it holds. No
// database and no network are used.
//
// The order of the whole load is covered too: SERVER_PORT and the two JWT
// expiry values (strconv.Atoi) come first, the limits and the backup block
// next, the two warnings after them, then JWT_SECRET (required, 32 bytes),
// ENCRYPTION_KEY (required), LOG_LEVEL and LOG_FORMAT. "config loaded" is
// printed after all of that; main.go then requires a PostgreSQL DATABASE_URL
// and a valid TRUSTED_PROXIES before it opens the database. `order` lists
// the fixed texts in the order the output holds them, so a warning printed
// on the wrong side of an error, or a check made too early, shows.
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
  "BACKUP_INTERVAL_HOURS", "BACKUP_INTERVAL_MINUTES", "BACKUP_DAILY_KEEP", "TELEMETRY_RETENTION_DAYS",
  "SERVER_PORT", "JWT_ACCESS_EXPIRY_MINUTES", "JWT_REFRESH_EXPIRY_DAYS", "JWT_SECRET", "ENCRYPTION_KEY",
  "LOG_LEVEL", "LOG_FORMAT", "DATABASE_URL", "TRUSTED_PROXIES"];
// Texts of the load's errors and warnings, and of the steps after it.
const TEXTS = ["failed to load config", "strconv.Atoi: parsing", "invalid syntax", "value out of range",
  "ignoring invalid BACKUP_DAILY_KEEP env value, using default", "ignoring invalid TELEMETRY_RETENTION_DAYS env value, using default",
  "JWT_SECRET environment variable is required", "JWT_SECRET must be at least 32 characters",
  "ENCRYPTION_KEY environment variable is required (64 hex chars = 32 byte AES-256 key)",
  "want one of debug|info|warn|error", "want one of json|text", "config loaded",
  "PostgreSQL DATABASE_URL is required; migrate legacy data before starting", "invalid TRUSTED_PROXIES",
  "PostgreSQL requires sslmode=verify-full"];
const env = { ...process.env };
for (const k of [...KEYS, "HF_TOKEN", "HETZNER_API_TOKEN", "HICHAT_MAINTENANCE", "ENVIRONMENT"]) delete env[k];
// A null value takes the setting out of the environment.
const run = (extra) => {
  const vars = { ...env, ...base, ...extra };
  for (const [k, v] of Object.entries(vars)) if (v === null) delete vars[k];
  const r = spawnSync(resolve(exe), [], { cwd: dir, env: vars, encoding: "utf8", timeout: 60000 });
  const text = `${r.stdout ?? ""}\n${r.stderr ?? ""}`;
  // The value strconv quotes in its error (the two servers escape the line
  // it sits in differently, so backslashes are dropped).
  const quoted = /parsing (.*?): (?:invalid syntax|value out of range)/.exec(text)?.[1].replaceAll("\\", "") ?? null;
  // Go writes to stderr until its logger is set up (after "config loaded")
  // and to stdout from then on; the other server writes everything to
  // stderr. stderr first is the order of events for both.
  const told = `${r.stderr ?? ""}\n${r.stdout ?? ""}`;
  const order = TEXTS.filter((t) => told.includes(t)).sort((a, b) => told.indexOf(a) - told.indexOf(b));
  // The port "config loaded" names (this run's own port reads "PORT"), the
  // length a short JWT_SECRET is reported with, and the value a refused
  // LOG_LEVEL or LOG_FORMAT is quoted as.
  const loaded = /config loaded.*?\bport=(\S+)/.exec(text)?.[1] ?? null;
  const got = /\(got (\d+)\)/.exec(text)?.[1] ?? null;
  const refused = /invalid LOG_(?:LEVEL|FORMAT) (.*?) \(want/.exec(text)?.[1].replaceAll("\\", "") ?? null;
  return { exit: r.status, names: KEYS.filter((k) => text.includes(k)), texts: TEXTS.filter((t) => text.includes(t)), quoted,
    order, port: loaded === port ? "PORT" : loaded, got, refused };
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

  // SERVER_PORT and the token lifetimes: strconv.Atoi, before everything.
  portWord: { SERVER_PORT: "abc" },
  portEmpty: { SERVER_PORT: "" },
  portSpace: { SERVER_PORT: " 9090" },
  portPlus: { SERVER_PORT: "+9090" },
  portNegative: { SERVER_PORT: "-1" },
  portBig: { SERVER_PORT: "70000" },
  portOverflow: { SERVER_PORT: "9223372036854775808" },
  portUnset: { SERVER_PORT: null },
  accessWord: { JWT_ACCESS_EXPIRY_MINUTES: "1h" },
  accessEmpty: { JWT_ACCESS_EXPIRY_MINUTES: "" },
  accessZero: { JWT_ACCESS_EXPIRY_MINUTES: "0" },
  accessNegative: { JWT_ACCESS_EXPIRY_MINUTES: "-5" },
  refreshWord: { JWT_REFRESH_EXPIRY_DAYS: "week" },
  refreshEmpty: { JWT_REFRESH_EXPIRY_DAYS: "" },
  refreshFloat: { JWT_REFRESH_EXPIRY_DAYS: "7.5" },
  portAndAccess: { SERVER_PORT: "p", JWT_ACCESS_EXPIRY_MINUTES: "a", JWT_REFRESH_EXPIRY_DAYS: "r" },
  accessAndRefresh: { JWT_ACCESS_EXPIRY_MINUTES: "a", JWT_REFRESH_EXPIRY_DAYS: "r" },
  refreshAndUpload: { JWT_REFRESH_EXPIRY_DAYS: "r", UPLOAD_MAX_SIZE: "u" },
  uploadAndPort: { UPLOAD_MAX_SIZE: "u", SERVER_PORT: "p" },

  // JWT_SECRET and ENCRYPTION_KEY are looked at after every number and
  // after both warnings.
  jwtUnset: { JWT_SECRET: null },
  jwtEmpty: { JWT_SECRET: "" },
  jwtShort: { JWT_SECRET: "short" },
  jwt31: { JWT_SECRET: "x".repeat(31) },
  jwt32: { JWT_SECRET: "x".repeat(32) },
  // The floor counts bytes: sixteen two-byte letters pass, fifteen do not.
  jwtTwoByte16: { JWT_SECRET: "\u00e9".repeat(16) },
  jwtTwoByte15: { JWT_SECRET: "\u00e9".repeat(15) },
  jwtSpaces: { JWT_SECRET: " ".repeat(32) },
  encUnset: { ENCRYPTION_KEY: null },
  encEmpty: { ENCRYPTION_KEY: "" },
  jwtAndEnc: { JWT_SECRET: null, ENCRYPTION_KEY: null },
  jwtShortAndEnc: { JWT_SECRET: "short", ENCRYPTION_KEY: null },
  jwtAndHours: { JWT_SECRET: null, BACKUP_INTERVAL_HOURS: "x" },
  jwtAndMinutes: { JWT_SECRET: "short", BACKUP_INTERVAL_MINUTES: "x" },
  jwtAndUpload: { JWT_SECRET: null, UPLOAD_MAX_SIZE: "x" },
  jwtAndPort: { JWT_SECRET: null, SERVER_PORT: "x" },
  jwtAndTotal: { JWT_SECRET: null, DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: "0" },
  // Both warnings are printed, then the load fails on the secret.
  jwtAndWarnings: { JWT_SECRET: null, BACKUP_DAILY_KEEP: "x", TELEMETRY_RETENTION_DAYS: "y" },
  jwtShortAndRetention: { JWT_SECRET: "short", TELEMETRY_RETENTION_DAYS: "y" },
  encAndWarnings: { ENCRYPTION_KEY: null, BACKUP_DAILY_KEEP: "0", TELEMETRY_RETENTION_DAYS: "-1" },

  // LOG_LEVEL and LOG_FORMAT (lower-cased) end the load.
  levelBad: { LOG_LEVEL: "loud" },
  levelUpper: { LOG_LEVEL: "WARN" },
  levelBadUpper: { LOG_LEVEL: "Infos" },
  levelEmpty: { LOG_LEVEL: "" },
  levelSpace: { LOG_LEVEL: "info " },
  formatBad: { LOG_FORMAT: "xml" },
  formatUpper: { LOG_FORMAT: "TEXT" },
  formatEmpty: { LOG_FORMAT: "" },
  levelAndFormat: { LOG_LEVEL: "loud", LOG_FORMAT: "xml" },
  levelAndJwt: { LOG_LEVEL: "loud", JWT_SECRET: null },
  levelAndEnc: { LOG_LEVEL: "loud", ENCRYPTION_KEY: null },
  formatAndHours: { LOG_FORMAT: "xml", BACKUP_INTERVAL_HOURS: "x" },
  levelAndWarnings: { LOG_LEVEL: "loud", BACKUP_DAILY_KEEP: "x", TELEMETRY_RETENTION_DAYS: "y" },

  // DATABASE_URL is main.go's, after "config loaded": every config.Load
  // failure wins over it, and the warnings come out before it.
  dbUnset: { DATABASE_URL: null },
  dbEmpty: { DATABASE_URL: "" },
  dbFile: { DATABASE_URL: "./data/hichat.db" },
  dbMysql: { DATABASE_URL: "mysql://u:p@127.0.0.1:1/db" },
  dbUpper: { DATABASE_URL: "POSTGRES://u:p@127.0.0.1:1/db?sslmode=require" },
  dbSpace: { DATABASE_URL: " postgres://u:p@127.0.0.1:1/db?sslmode=require" },
  dbLongScheme: { DATABASE_URL: "postgresql://u:p@127.0.0.1:1/db?sslmode=require" },
  dbAndHours: { DATABASE_URL: null, BACKUP_INTERVAL_HOURS: "x" },
  dbAndJwt: { DATABASE_URL: null, JWT_SECRET: null },
  dbAndJwtShort: { DATABASE_URL: "mysql://x", JWT_SECRET: "short" },
  dbAndEnc: { DATABASE_URL: null, ENCRYPTION_KEY: null },
  dbAndLevel: { DATABASE_URL: null, LOG_LEVEL: "loud" },
  dbAndWarnings: { DATABASE_URL: null, BACKUP_DAILY_KEEP: "x", TELEMETRY_RETENTION_DAYS: "y" },
  dbAndPortBig: { DATABASE_URL: null, SERVER_PORT: "70000" },
  // TRUSTED_PROXIES is read after the DSN check and before the database.
  proxiesBad: { TRUSTED_PROXIES: "not-an-address" },
  proxiesOk: { TRUSTED_PROXIES: "10.0.0.0/8, 192.168.1.1" },
  proxiesAndDb: { TRUSTED_PROXIES: "not-an-address", DATABASE_URL: null },
  proxiesAndJwt: { TRUSTED_PROXIES: "not-an-address", JWT_SECRET: null },
  proxiesAndWarnings: { TRUSTED_PROXIES: "not-an-address", BACKUP_DAILY_KEEP: "x" },
};
for (const [name, extra] of Object.entries(cases)) out[name] = run(extra);
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`);
