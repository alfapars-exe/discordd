// The PostgreSQL TLS secrets (server/database/postgres.go, openPostgres):
// HICHAT_PG_CA_PEM, HICHAT_PG_CERT_PEM and HICHAT_PG_KEY_PEM next to a
// DATABASE_URL, as the Space supplies them. Each case starts the server with
// one environment. A case that must fail records the exit code and the
// warning and error records; a case that must serve records /api/health and
// every session the server holds, with its TLS state and client certificate.
//
// The certificates are the fixture's own, taken from the paths in
// HICHAT_E2E_POSTGRES_DSN when the script runs; none is stored here. "Wrong"
// material is the same files in the wrong place, and two self-signed client
// certificates the fixture container's openssl makes. Not here, because the
// Rust server refuses them on purpose: the settings sqlx cannot follow (unit
// tests in pgconfig.rs) and some key types (w13-pg-pem.md). No case needs a
// name server. Everything a server prints is searched for the password and
// for the PEM contents, and its temporary directory for PEM files.
// Usage: node contract/parity/pg-pem.mjs <server-exe> <port> [children]
// "children" is a second scenario of about six minutes (the first backup
// cycle waits five): which of the secrets the programs the server starts
// find in their environment, by name only. `yt-dlp` and `hf` are stubs.
// Uses <port> and <port>+1. Needs HICHAT_E2E_POSTGRES_DSN and
// HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn, spawnSync } from "node:child_process";
import { X509Certificate } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { dirname, join, resolve } from "node:path";
import tls from "node:tls";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, scenario] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const NO_PEMS = { HICHAT_PG_CA_PEM: "", HICHAT_PG_CERT_PEM: "", HICHAT_PG_KEY_PEM: "" };
// The harness's first start: file paths in the DSN, the three empty.
const h = await open(exe, port, { env: NO_PEMS });
const { q } = h;
const temp = join(h.runDir, "temp");
mkdirSync(temp);

const full = new URL(JSON.parse(readFileSync(join(h.runDir, "hichat-e2e-postgres.json"), "utf8")).url);
const files = { ca: full.searchParams.get("sslrootcert"), cert: full.searchParams.get("sslcert"), key: full.searchParams.get("sslkey") };
// The fixture lets the client certificate in without a password, so the DSN
// can carry one that is only there to be looked for in the output.
full.password = "never-print-this-password";
const [CA, CERT, KEY] = [files.ca, files.cert, files.key].map((f) => readFileSync(f, "utf8"));
// The server's own key: a good key that is not the client's.
const OTHER_KEY = readFileSync(join(dirname(files.key), "server.key"), "utf8");
// A client certificate that is its own authority, with its key.
const selfSigned = (subject) => {
  const r = spawnSync("docker", ["exec", process.env.HICHAT_E2E_PG_CONTAINER, "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
    "-nodes", "-days", "2", "-subj", subject, "-addext", "extendedKeyUsage=clientAuth", "-keyout", "/dev/stdout", "-out", "/dev/stdout"], { encoding: "utf8" });
  const [cert, key] = ["CERTIFICATE", "PRIVATE KEY"].map((l) => r.stdout?.match(new RegExp(`-----BEGIN ${l}-----[^-]+-----END ${l}-----\\n`))?.[0]);
  if (!cert || !key) throw new Error("openssl made no certificate");
  return [cert, key];
};
const OTHER_CA = selfSigned(`/CN=${decodeURIComponent(full.username)}`);
const SAME_NAME_CA = selfSigned(`/${new X509Certificate(CA).subject.split("\n").join("/")}`);
// The fixture's authority once more, with the same name and key but other
// terms, so that only the terms can make a server refuse it. Its signature is
// not one: nobody checks that of a certificate he was given to trust.
const der = (tag, ...parts) => {
  const body = Buffer.concat(parts.map((p) => Buffer.from(p)));
  const n = body.length;
  return Buffer.concat([Buffer.from(n < 128 ? [tag, n] : n < 256 ? [tag, 0x81, n] : [tag, 0x82, n >> 8, n & 255]), body]);
};
// The parts of a certificate's body: version, serial, algorithm, issuer, ...
const elements = (b) => {
  const found = [];
  for (let i = 0; i < b.length;) {
    let [n, head] = [b[i + 1], 2];
    if (n > 127) { head += n & 127; n = b.readUIntBE(i + 2, n & 127); }
    found.push({ whole: b.subarray(i, i + head + n), body: b.subarray(i + head, i + head + n) });
    i += head + n;
  }
  return found;
};
const time = (days) => der(0x17, new Date(Date.now() + days * 86_400_000).toISOString().replace(/\.\d+|^20|[-:T]/g, ""));
const IS_CA = [[0x55, 0x1d, 0x13], der(0x30, [1, 1, 0xff])];
const NOT_CA = [[0x55, 0x1d, 0x13], der(0x30)];
const usage = (bits) => [[0x55, 0x1d, 0x0f], der(3, bits)];
const purpose = (last) => [[0x55, 0x1d, 0x25], der(0x30, der(6, [0x2b, 6, 1, 5, 5, 7, 3, last]))];
const caWith = (extensions, from = -1, to = 1) => {
  const [version, serial, algorithm, issuer, , subject, key] = elements(elements(elements(new X509Certificate(CA).raw)[0].body)[0].body).map((e) => e.whole);
  const list = extensions.map(([id, value]) => der(0x30, der(6, id), der(4, value)));
  const body = der(0x30, version, serial, algorithm, issuer, der(0x30, time(from), time(to)), subject, key, ...(list.length ? [der(0xa3, der(0x30, ...list))] : []));
  const text = der(0x30, body, algorithm, der(3, [0], Buffer.alloc(64, 1))).toString("base64").match(/.{1,64}/g).join("\n");
  return `-----BEGIN CERTIFICATE-----\n${text}\n-----END CERTIFICATE-----\n`;
};
const GOOD_TERMS = [IS_CA, usage([1, 6]), purpose(1)];
const REISSUED = {
  served: { caReissued: caWith(GOOD_TERMS), caUsageOfNothing: caWith([IS_CA, usage([0])]) },
  refused: {
    caExpired: caWith(GOOD_TERMS, -2, -1), caNotYetValid: caWith(GOOD_TERMS, 1, 2), caWithoutConstraints: caWith([]), caSaysItIsNone: caWith([NOT_CA]),
    caMayNotSign: caWith([IS_CA, usage([7, 0x80])]), caForClientsOnly: caWith([IS_CA, purpose(2)]),
  },
};
const FILE_PASSWORD = "never-print:this\\either";
const pems = (ca = CA, cert = CERT, key = KEY) => ({ HICHAT_PG_CA_PEM: ca, HICHAT_PG_CERT_PEM: cert, HICHAT_PG_KEY_PEM: key });
// The fixture's DSN with another query string (and other parts, if given).
const dsn = (query = "sslmode=verify-full", edit = () => {}) => {
  const u = new URL(full);
  u.search = query;
  edit(u);
  return u.toString();
};
const paths = (p) => `sslmode=verify-full&sslrootcert=${encodeURIComponent(p.ca)}&sslcert=${encodeURIComponent(p.cert)}&sslkey=${encodeURIComponent(p.key)}`;
const MISSING = { ca: "/no/such/ca.crt", cert: "/no/such/client.crt", key: "/no/such/client.key" };
const PLAIN = dsn();

// ---- what must never be printed: the password, the DSN, each line of
// base64 of every certificate and key, and the start of a PEM as the
// decimal bytes a derived Debug would show.
const secrets = [full.password, "never-print", full.host + full.pathname + "?", "-----BEGIN", "45, 45, 45, 45, 45, 66",
  ...[CA, CERT, KEY, OTHER_KEY, ...OTHER_CA, ...SAME_NAME_CA, ...Object.values(REISSUED).flatMap(Object.values)].flatMap((p) => p.split(/\r?\n/).filter((l) => l.length > 20 && !l.startsWith("-----")))];
const leaks = [];
const watch = (name, text) => { for (const s of secrets) if (text.includes(s)) { leaks.push(name); return; } };

// ---- the records of one run: level|message|err (and a retry's category).
const unquote = (s) => (s?.startsWith('"') ? JSON.parse(s) : s);
const records = (text) => text.split(/\r?\n/).map((l) => {
  if (l.startsWith("{")) {
    const r = JSON.parse(l);
    return ["WARN", "ERROR"].includes(r.level) ? [r.level, r.msg, r.err ?? "", r.category ?? ""] : null;
  }
  let m = l.match(/level=(WARN|ERROR) msg=("(?:[^"\\]|\\.)*"|\S+)/) ?? l.match(/^\S+ \S+ \S+ (WARN|ERROR) (.*?)(?= [a-z_]+=|$)/);
  if (m) return [m[1], unquote(m[2]), unquote(l.match(/ err=("(?:[^"\\]|\\.)*"|\S+)/)?.[1]) ?? "", l.match(/ category=(\S+)/)?.[1] ?? ""];
  // The Rust server's own form: a fatal line is Go's error record.
  m = l.match(/^FATAL ([^:]*)(?:: (.*))?$/);
  if (m) return ["ERROR", m[1], m[2] ?? "", ""];
  m = l.match(/^(WARN|ERROR) (?:boot )?(.*?)(?= [a-z_]+=|$)/);
  return m ? [m[1], m[2], "", l.match(/ category=(\S+)/)?.[1] ?? ""] : null;
}).filter(Boolean)
  // Go names the media tools it did not find; that is not this script's.
  .filter((r) => !/yt-dlp|ffmpeg|deno/i.test(r.join(" "))).map((r) => r.filter(Boolean).join("|"));

const running = new Set();
process.on("exit", () => { for (const child of running) child.kill(); });
const start = (env) => {
  const child = spawn(resolve(exe), [], { cwd: h.runDir, stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, SERVER_HOST: "127.0.0.1", SERVER_PORT: port,
    JWT_SECRET: "hichat-playwright-e2e-secret-key-not-for-production-use", ENCRYPTION_KEY: "0123456789abcdef".repeat(4), LIVEKIT_URL: "", LIVEKIT_API_KEY: "",
    LIVEKIT_API_SECRET: "", APP_URL: "http://localhost:3030/", ENVIRONMENT: "development", LOG_LEVEL: "debug", TMP: temp, TEMP: temp, TMPDIR: temp, RUST_LOG: "trace", ...NO_PEMS, ...env } });
  const run = { child, text: "", code: undefined };
  for (const s of [child.stdout, child.stderr]) s.on("data", (d) => { run.text += d.toString("utf8"); });
  run.ended = new Promise((r) => child.on("close", (code) => { run.code = code; r(); }));
  running.add(child);
  child.on("close", () => running.delete(child));
  return run;
};
const pemFiles = () => readdirSync(temp).filter((n) => /pg-tls|\.pem$/i.test(n)).length;

const out = {};
// A start that must fail: the exit code and the records.
const fails = async (name, env, limit = 60_000) => {
  const run = start(env);
  await Promise.race([run.ended, sleep(limit)]);
  if (run.code === undefined) { run.child.kill(); await run.ended; out[name] = { stillRunning: true, records: records(run.text) }; } else out[name] = { exit: run.code, records: records(run.text), pemFiles: pemFiles() };
  watch(name, run.text);
};
// A start that must serve: health, then every session of the database (the
// owner's, the LISTEN session and the pool's, by what each last ran).
const APP = `FROM pg_stat_activity a JOIN pg_stat_ssl s USING (pid) WHERE a.datname = current_database() AND a.application_name <> 'psql'`;
const serves = async (name, env) => {
  const run = start(env);
  let health = null;
  // "degraded" can be the first answer while the background checks start.
  const settled = () => health && (health.data?.status ?? health.status) !== "degraded";
  for (const end = Date.now() + 30_000; run.code === undefined && Date.now() < end && !settled(); await sleep(250)) {
    try { const r = await fetch(`${h.base}/api/health`); const b = await r.json(); if (r.ok && (b.checks ?? b.data?.checks)?.database !== undefined) health = b; } catch {}
  }
  const r = out[name] = { status: health?.data?.status ?? health?.status ?? null, database: health?.checks?.database ?? health?.data?.checks?.database ?? null };
  if (health) {
    // Several requests at once make the pool open more connections, after
    // the server has long removed any temporary file.
    await Promise.all(Array.from({ length: 12 }, (_, i) => fetch(`${h.base}/api/auth/login`, { method: "POST",
      headers: { "Content-Type": "application/json", "X-Forwarded-For": `203.0.113.${i + 1}` }, body: JSON.stringify({ username: `nobody${i}`, password: "password123" }) }).then((x) => x.text())));
    for (let i = 0; i < 40 && q(`SELECT count(*) ${APP} AND a.query ILIKE 'LISTEN %'`) === "0"; i++) await sleep(250);
    r.sessions = q(`SELECT DISTINCT a.application_name || ' ssl=' || s.ssl || ' ' || s.version || ' ' || s.client_dn ${APP}`);
    r.listener = q(`SELECT count(*) > 0 ${APP} AND a.query ILIKE 'LISTEN %'`);
    r.owner = q(`SELECT count(*) ${APP} AND EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid = a.pid AND l.locktype = 'advisory' AND l.classid = 7341982 AND l.objid = 30 AND l.granted)`);
    r.pool = q(`SELECT count(*) > 2 ${APP}`);
  } else { r.exit = run.code ?? "running"; r.records = records(run.text); }
  r.pemFiles = pemFiles();
  run.child.kill();
  await run.ended;
  watch(name, run.text);
  for (let i = 0; i < 60 && q(`SELECT count(*) ${APP}`) !== "0"; i++) await sleep(500);
};

const children = async () => {
  await h.register(["owner"]);
  const id = h.users.owner.id;
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Main','${id}'); INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id}');
     INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES ('r_owner','s1','Owner','#FF0000',9,512,0,1,1);
     INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id}','r_owner','s1');
     INSERT INTO channels(id,server_id,name,type,position,user_limit,bitrate) VALUES ('v1','s1','Music','voice',1,0,64000);`);
  h.proc().kill();
  await sleep(1000);
  const stubs = join(h.runDir, "stubs");
  mkdirSync(stubs);
  writeFileSync(join(stubs, "stub.mjs"), [
    "import { appendFileSync } from 'node:fs';",
    "const names = ['HICHAT_PG_CA_PEM', 'HICHAT_PG_CERT_PEM', 'HICHAT_PG_KEY_PEM', 'DATABASE_URL', 'JWT_SECRET', 'ENCRYPTION_KEY', 'HF_TOKEN'];",
    "const [tool, first] = process.argv.slice(2);",
    "appendFileSync(process.env.STUB_RECORD, JSON.stringify({ tool, version: /^-?-version$/.test(first), has: names.filter((n) => process.env[n]) }) + '\\n');",
    "process.exit(tool === 'hf' ? 0 : 1);", ""].join("\n"));
  for (const tool of ["yt-dlp", "ffmpeg", "deno", "hf"]) writeFileSync(join(stubs, `${tool}.cmd`), `@echo off\r\nnode "%~dp0stub.mjs" ${tool} %1\r\nexit /b %ERRORLEVEL%\r\n`);
  // Nothing of this machine's PATH: the stubs, node and the system.
  const PATH = [stubs, dirname(process.execPath), join(process.env.SystemRoot, "System32"), process.env.SystemRoot].join(";");
  const record = join(h.runDir, "children.jsonl");
  const run = start({ DATABASE_URL: PLAIN, ...pems(), PATH, Path: PATH, STUB_RECORD: record, HF_TOKEN: "hf_parity_token", HF_BUCKET: "parity/bucket", BACKUP_WORKDIR: join(h.runDir, "backup") });
  for (let i = 0; i < 240; i++) { try { if ((await fetch(`${h.base}/api/health`)).ok) break; } catch {} await sleep(250); }
  const ws = wsClients(h, port);
  const c = await ws.open("owner");
  c.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  await sleep(1500);
  out.search = (await h.call("GET", "/api/servers/s1/channels/v1/music/search?q=hello", undefined, h.as("owner"))).status;
  const calls = () => { try { return readFileSync(record, "utf8").trim().split("\n").map((l) => JSON.parse(l)); } catch { return []; } };
  for (const end = Date.now() + 400_000; Date.now() < end && !calls().some((x) => x.tool === "hf"); await sleep(2000));
  // Go also asks yt-dlp and ffmpeg for their versions at the start.
  out.children = [...new Set(calls().filter((x) => !x.version).map((x) => `${x.tool}: ${x.has.join(" ")}`))].sort();
  ws.closeAll();
  run.child.kill();
  await run.ended;
  watch("children", run.text);
};

try {
  if (scenario === "children") { await children(); out.leaks = leaks; h.done(out); }
  // The harness's server first: file paths, the three variables empty.
  watch("harness", h.log());
  h.proc().kill();
  await sleep(1000);

  // 1. The deployment's shape, and forms a pasted secret takes.
  await serves("pems", { DATABASE_URL: PLAIN, ...pems() });
  await serves("pemsCrlf", { DATABASE_URL: PLAIN, ...pems(...[CA, CERT, KEY].map((p) => p.replace(/\r?\n/g, "\r\n"))) });
  await serves("pemsTrimmed", { DATABASE_URL: PLAIN, ...pems(CA.trim(), CERT.trim(), KEY.trim()) });
  await serves("pemsWithText", { DATABASE_URL: PLAIN, ...pems(`Bag Attributes\n  name: ca\n${CA}`, `subject=client\n${CERT}`, `\n\n${KEY}\n\n`) });
  await serves("caBundle", { DATABASE_URL: PLAIN, ...pems(`${CERT}\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n${CA}`) });
  await serves("certWithChain", { DATABASE_URL: PLAIN, ...pems(CA, `${CERT}\n${CA}`) });
  await serves("certAndKeyInOne", { DATABASE_URL: PLAIN, ...pems(CA, `${CERT}\n${KEY}`, KEY) });
  // 2. Paths in the DSN as well: the PEMs win.
  await serves("pemsOverMissingFiles", { DATABASE_URL: dsn(paths(MISSING)), ...pems() });
  await serves("pemsOverGoodFiles", { DATABASE_URL: dsn(paths(files)), ...pems() });
  await fails("badPemsOverGoodFiles", { DATABASE_URL: dsn(paths(files)), ...pems("x", "y", "z") });
  // 3. One or two of the three.
  for (const [name, keep] of [["onlyCa", ["CA"]], ["onlyCert", ["CERT"]], ["onlyKey", ["KEY"]], ["noCa", ["CERT", "KEY"]], ["noCert", ["CA", "KEY"]], ["noKey", ["CA", "CERT"]]]) {
    const some = Object.fromEntries(keep.map((k) => [`HICHAT_PG_${k}_PEM`, pems()[`HICHAT_PG_${k}_PEM`]]));
    await fails(name, { DATABASE_URL: PLAIN, ...some });
  }
  await fails("noKeyWithGoodFiles", { DATABASE_URL: dsn(paths(files)), ...pems(), HICHAT_PG_KEY_PEM: "" });
  await fails("noKeyAndNoSslmode", { DATABASE_URL: dsn(""), ...pems(), HICHAT_PG_KEY_PEM: "" });
  // 4. Bad material.
  const broken = (p) => p.replace(/\n(.{20})/, "\n!!!!$1");
  const oneLine = (p) => p.trim().replace(/\r?\n/g, "\\n");
  const spaces = (p) => p.trim().replace(/\r?\n/g, " ");
  await fails("blankPems", { DATABASE_URL: PLAIN, ...pems(" ", " ", " ") });
  await fails("caNotPem", { DATABASE_URL: PLAIN, ...pems("not a certificate") });
  await fails("caBadBase64", { DATABASE_URL: PLAIN, ...pems(broken(CA)) });
  await fails("caCut", { DATABASE_URL: PLAIN, ...pems(CA.slice(0, 300)) });
  await fails("caIsAKey", { DATABASE_URL: PLAIN, ...pems(KEY) });
  await fails("certNotPem", { DATABASE_URL: PLAIN, ...pems(CA, "not a certificate") });
  await fails("certBadBase64", { DATABASE_URL: PLAIN, ...pems(CA, broken(CERT)) });
  await fails("certBadDer", { DATABASE_URL: PLAIN, ...pems(CA, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n") });
  await fails("keyNotPem", { DATABASE_URL: PLAIN, ...pems(CA, CERT, "not a key") });
  await fails("keyBadBase64", { DATABASE_URL: PLAIN, ...pems(CA, CERT, broken(KEY)) });
  await fails("keyBadDer", { DATABASE_URL: PLAIN, ...pems(CA, CERT, "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n") });
  await fails("keyAfterAnotherBlock", { DATABASE_URL: PLAIN, ...pems(CA, CERT, `-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n${KEY}`) });
  await fails("certAndKeySwapped", { DATABASE_URL: PLAIN, ...pems(CA, KEY, CERT) });
  await fails("keyOfAnotherCert", { DATABASE_URL: PLAIN, ...pems(CA, CERT, OTHER_KEY) });
  await fails("literalBackslashN", { DATABASE_URL: PLAIN, ...pems(oneLine(CA), oneLine(CERT), oneLine(KEY)) });
  await fails("spacesForNewlines", { DATABASE_URL: PLAIN, ...pems(spaces(CA), spaces(CERT), spaces(KEY)) });
  await fails("wrongCa", { DATABASE_URL: PLAIN, ...pems(CERT) });
  // Terms of the authority crypto/x509 looks at (parent.isValid): a bad one
  // is no authority, and does not spoil a good one next to it.
  for (const [name, ca] of Object.entries(REISSUED.served)) await serves(name, { DATABASE_URL: PLAIN, ...pems(ca) });
  for (const [name, ca] of Object.entries(REISSUED.refused)) await fails(name, { DATABASE_URL: PLAIN, ...pems(ca) });
  await serves("caExpiredNextToAGoodOne", { DATABASE_URL: PLAIN, ...pems(`${REISSUED.refused.caExpired}\n${CA}`) });
  // A client certificate from another authority. Go does not send one whose
  // issuer the server does not name, so the server misses it. One with the
  // issuer's name but another key (an authority made anew) it sends.
  await fails("clientOfAnotherCa", { DATABASE_URL: PLAIN, ...pems(CA, ...OTHER_CA) });
  await fails("clientOfAnotherCaSameName", { DATABASE_URL: PLAIN, ...pems(CA, ...SAME_NAME_CA) });
  // The same against a server that ends the very first connection: that is
  // a failure to retry, not an answer about the certificate.
  {
    let first = true;
    const proxy = net.createServer((s) => {
      s.on("error", () => {});
      if (first) { first = false; s.once("data", () => s.resetAndDestroy()); return; }
      const up = net.connect(Number(full.port), full.hostname);
      up.on("error", () => s.destroy());
      s.on("close", () => up.destroy());
      s.pipe(up).pipe(s);
    });
    await new Promise((r) => proxy.listen(Number(port) + 1, "127.0.0.1", r));
    const to = dsn("sslmode=verify-full", (u) => { u.port = String(Number(port) + 1); });
    await fails("resetThenClientOfAnotherCa", { DATABASE_URL: to, ...pems(CA, ...OTHER_CA) });
    first = true;
    await serves("resetThenServes", { DATABASE_URL: to, ...pems() });
    proxy.close();
  }
  // Without a client certificate none is taken from the environment.
  const libpq = { PGSSLCERT: files.cert, PGSSLKEY: files.key };
  await fails("certmodeDisable", { DATABASE_URL: dsn("sslmode=verify-full&sslcertmode=disable"), ...pems(), ...libpq });
  await fails("clientOfAnotherCaAndVariables", { DATABASE_URL: PLAIN, ...pems(CA, ...OTHER_CA), ...libpq });
  await fails("wrongHostName", { DATABASE_URL: dsn("sslmode=verify-full", (u) => { u.hostname = "localhost"; }), ...pems() });
  await fails("wrongUser", { DATABASE_URL: dsn("sslmode=verify-full", (u) => { u.username = "someone_else"; }), ...pems() });
  await fails("noSuchDatabase", { DATABASE_URL: dsn("sslmode=verify-full", (u) => { u.pathname = "/no_such_database"; }), ...pems() });
  await fails("nobodyListens", { DATABASE_URL: dsn("sslmode=verify-full", (u) => { u.port = String(Number(port) + 1); }), ...pems() });
  {
    // A server that answers "no TLS here": never a plaintext connection.
    const plain = net.createServer((s) => { s.on("error", () => {}); s.once("data", () => { s.write("N"); s.on("data", () => { out.plaintextAttempt = true; }); }); });
    await new Promise((r) => plain.listen(Number(port) + 1, "127.0.0.1", r));
    await fails("serverWithoutTls", { DATABASE_URL: dsn("sslmode=verify-full", (u) => { u.port = String(Number(port) + 1); }), ...pems() });
    plain.close();
  }
  {
    // One that accepts and says nothing: the connect timeout, three times.
    const silent = net.createServer((s) => { s.on("error", () => {}); });
    await new Promise((r) => silent.listen(Number(port) + 1, "127.0.0.1", r));
    const t = Date.now();
    // connect_timeout is for the dial alone, which this server answers.
    await fails("serverSaysNothing", { DATABASE_URL: dsn("sslmode=verify-full&connect_timeout=2", (u) => { u.port = String(Number(port) + 1); }), ...pems() });
    const seconds = (Date.now() - t) / 1000;
    out.serverSaysNothing.about31Seconds = seconds > 29 && seconds < 40;
    silent.close();
  }
  // 5. sslmode, and hosts that would mean a fallback or no TLS at all.
  await fails("noSslmode", { DATABASE_URL: dsn(""), ...pems() });
  const modes = ["disable", "allow", "prefer", "require", "verify-ca", "VERIFY-FULL", ""];
  for (const mode of modes) await fails(`sslmode:${mode}`, { DATABASE_URL: dsn(`sslmode=${mode}`), ...pems() });
  await serves("sslmodeEscaped", { DATABASE_URL: dsn("sslmode=verify%2Dfull"), ...pems() });
  await fails("sslmodeTwiceLastWeaker", { DATABASE_URL: dsn(`sslmode=verify-full&sslmode=${modes[0]}`), ...pems() });
  await fails("sslmodeTwiceLastUnknown", { DATABASE_URL: dsn("sslmode=verify-full&sslmode=nonsense"), ...pems() });
  await fails("sslmodeTwiceFirstWeaker", { DATABASE_URL: dsn("sslmode=require&sslmode=verify-full"), ...pems() });
  // Go writes the query out sorted when it puts the PEMs in, so ssl=true no
  // longer stands last; with file paths it does.
  await serves("sslTrue", { DATABASE_URL: dsn("sslmode=verify-full&ssl=true"), ...pems() });
  await fails("sslTrueWithFiles", { DATABASE_URL: dsn(`${paths(files)}&ssl=true`) });
  await fails("twoHosts", { DATABASE_URL: PLAIN.replace(full.host, `${full.host},${full.host}`), ...pems() });
  await fails("twoHostsInQuery", { DATABASE_URL: dsn("sslmode=verify-full&host=127.0.0.1,127.0.0.1"), ...pems() });
  await fails("twoPorts", { DATABASE_URL: dsn("sslmode=verify-full&port=5432,5433"), ...pems() });
  await fails("socketHost", { DATABASE_URL: dsn("sslmode=verify-full&host=/tmp"), ...pems() });
  await fails("socketHostEscaped", { DATABASE_URL: PLAIN.replace(full.host, "%2Ftmp"), ...pems() });
  // The DSN itself.
  await fails("trailingNewline", { DATABASE_URL: `${PLAIN}\n`, ...pems() });
  await fails("leadingSpace", { DATABASE_URL: ` ${PLAIN}`, ...pems() });
  await fails("badPort", { DATABASE_URL: PLAIN.replace(`:${full.port}`, ":port"), ...pems() });
  await fails("portOutOfRange", { DATABASE_URL: PLAIN.replace(`:${full.port}`, ":70000"), ...pems() });
  await fails("badEscape", { DATABASE_URL: PLAIN.replace("?", "%zz?"), ...pems() });
  await fails("badUserEscape", { DATABASE_URL: PLAIN.replace("://", "://%zz"), ...pems() });
  await fails("badConnectTimeout", { DATABASE_URL: dsn("sslmode=verify-full&connect_timeout=soon"), ...pems() });
  // 2^63 nanoseconds and more: a deadline in the past for every dial.
  await fails("connectTimeoutOverflows", { DATABASE_URL: dsn("sslmode=verify-full&connect_timeout=9223372037"), ...pems() });
  await serves("connectTimeoutZero", { DATABASE_URL: dsn("sslmode=verify-full&connect_timeout=0"), ...pems() });
  await fails("badSessionAttrs", { DATABASE_URL: dsn("sslmode=verify-full&target_session_attrs=nonsense"), ...pems() });
  await fails("unknownParameter", { DATABASE_URL: dsn("sslmode=verify-full&no_such_setting=1"), ...pems() });
  // The same rewriting turns a space of the "options" value into a plus.
  await fails("optionsWithSpace", { DATABASE_URL: dsn("sslmode=verify-full&options=-c%20search_path%3Dpublic"), ...pems() });
  await serves("optionsWithSpaceAndFiles", { DATABASE_URL: dsn(`${paths(files)}&options=-c%20search_path%3Dpublic`) });
  await serves("hostLocalhostInQuery", { DATABASE_URL: dsn(`sslmode=verify-full&host=${full.hostname}`, (u) => { u.hostname = "localhost"; }), ...pems() });
  await fails("badHostName", { DATABASE_URL: PLAIN.replace(full.hostname, "a..b"), ...pems() });
  await fails("badExecMode", { DATABASE_URL: dsn("sslmode=verify-full&default_query_exec_mode=x"), ...pems() });
  await fails("searchPathElsewhere", { DATABASE_URL: dsn("sslmode=verify-full&search_path=no_such_schema"), ...pems() });
  await serves("runtimeParameters", { DATABASE_URL: dsn("sslmode=verify-full&connect_timeout=5&search_path=public&application_name=other&timezone=Asia/Tokyo&target_session_attrs=any"), ...pems() });
  await serves("queryOverridesParts", { DATABASE_URL: dsn(`sslmode=verify-full&host=${full.hostname}&port=${full.port}&dbname=${full.pathname.slice(1)}&user=${full.username}&password=${full.password}`,
    (u) => { u.hostname = "10.255.255.1"; u.port = "1"; u.pathname = "/other"; u.username = "nobody"; u.password = "nothing"; }), ...pems() });
  await serves("preferStandby", { DATABASE_URL: dsn("sslmode=verify-full&target_session_attrs=prefer-standby"), ...pems() });
  for (const attrs of ["read-write", "primary"]) await serves(`sessionAttrs:${attrs}`, { DATABASE_URL: dsn(`sslmode=verify-full&target_session_attrs=${attrs}`), ...pems() });
  await fails("readWriteOnReadOnly", { DATABASE_URL: dsn("sslmode=verify-full&target_session_attrs=read-write&default_transaction_read_only=on"), ...pems() });
  {
    // Every new connection is asked: the database turns read-only while the
    // server runs, and its connections (not the owner's) end.
    const run = start({ DATABASE_URL: dsn("sslmode=verify-full&target_session_attrs=read-write"), ...pems() });
    for (let i = 0; i < 240; i++) { try { if ((await fetch(`${h.base}/api/health`)).ok) break; } catch {} await sleep(250); }
    const db = `"${full.pathname.slice(1)}"`;
    const login = async (n) => (await fetch(`${h.base}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json", "X-Forwarded-For": `203.0.113.${n}` },
      body: JSON.stringify({ username: "nobody", password: "password123" }) })).status;
    const r = out.readOnlyLater = { before: await login(50) };
    q(`ALTER DATABASE ${db} SET default_transaction_read_only = on`);
    await sleep(1500);
    q(`SELECT pg_terminate_backend(a.pid) ${APP} AND NOT EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid = a.pid AND l.locktype = 'advisory')`);
    await sleep(500);
    const t = Date.now();
    r.readOnly = [await login(51), await login(52)];
    r.atOnce = Date.now() - t < 5000;
    r.sessions = q(`SELECT count(*) ${APP} AND NOT EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid = a.pid AND l.locktype = 'advisory')`);
    q(`SET default_transaction_read_only = off; ALTER DATABASE ${db} RESET default_transaction_read_only`);
    r.after = await login(53);
    r.exit = run.code ?? "running";
    run.child.kill();
    await run.ended;
    watch("readOnlyLater", run.text);
    for (let i = 0; i < 60 && q(`SELECT count(*) ${APP}`) !== "0"; i++) await sleep(500);
  }
  await serves("sslnegotiationUnknown", { DATABASE_URL: dsn("sslmode=verify-full&sslnegotiation=nonsense"), ...pems() });
  // The live Space sets the variable. A server that asked with an SSLRequest
  // would serve here too; that the first byte is TLS is a unit test
  // (a_direct_negotiation_starts_with_tls, pgconfig_tls_tests.rs).
  await serves("sslnegotiationDirect", { DATABASE_URL: dsn("sslmode=verify-full&sslnegotiation=direct"), ...pems() });
  await serves("sslnegotiationDirectVariable", { DATABASE_URL: PLAIN, ...pems(), PGSSLNEGOTIATION: "direct" });
  await fails("sslnegotiationDirectOtherCa", { DATABASE_URL: PLAIN, ...pems(OTHER_CA[0]), PGSSLNEGOTIATION: "direct" });
  await fails("emptyCertmodeVariable", { DATABASE_URL: PLAIN, ...pems(), PGSSLCERTMODE: "" });
  // Go's first query fails without a statement cache, after the ping.
  for (const n of ["0", "-1", "x"]) await fails(`statementCache:${n}`, { DATABASE_URL: dsn(`sslmode=verify-full&statement_cache_capacity=${n}`), ...pems() });
  await fails("statementCache:0:nobodyListens", { DATABASE_URL: dsn("sslmode=verify-full&statement_cache_capacity=0", (u) => { u.port = String(Number(port) + 1); }), ...pems() });
  // A fragment ends up in the last value of the query Go writes: a path, or
  // the setting that sorts after it.
  await fails("fragment", { DATABASE_URL: `${PLAIN}#x`, ...pems() });
  // One that sets a path again: a file name like any other.
  await fails("fragmentSetsPath", { DATABASE_URL: `${PLAIN}#a&sslrootcert=pem`, ...pems() });
  await fails("fragmentSetsPaths", { DATABASE_URL: `${PLAIN}#a&sslrootcert=pem&sslcert=pem&sslkey=pem`, ...pems() });
  await serves("fragmentSetsGoodPath", { DATABASE_URL: `${PLAIN}#a&sslrootcert=${encodeURIComponent(files.ca)}`, ...pems() });
  await serves("fragmentAfterTimezone", { DATABASE_URL: `${PLAIN}&timezone=UTC#x`, ...pems() });
  await serves("emptyFragment", { DATABASE_URL: `${PLAIN}#`, ...pems() });
  {
    // Password files, against a server that asks for the password in clear
    // text (inside TLS) and refuses it: which one arrived?
    const got = new Set();
    const asks = net.createServer((raw) => {
      raw.on("error", () => {});
      raw.once("data", () => {
        raw.write("S");
        const s = new tls.TLSSocket(raw, { isServer: true, cert: readFileSync(join(dirname(files.key), "server.crt")), key: OTHER_KEY });
        s.on("error", () => {});
        s.once("data", () => {
          s.write(Buffer.from([0x52, 0, 0, 0, 8, 0, 0, 0, 3]));
          s.once("data", (d) => {
            const p = d.subarray(5, -1).toString("utf8");
            got.add(p === FILE_PASSWORD ? "the file's" : p === full.password ? "the DSN's" : p === "" ? "empty" : "another");
            const body = Buffer.from("SFATAL\0VFATAL\0C28P01\0Mno\0\0");
            const head = Buffer.from([0x45, 0, 0, 0, 0]);
            head.writeInt32BE(body.length + 4, 1);
            s.end(Buffer.concat([head, body]));
          });
        });
      });
    });
    await new Promise((r) => asks.listen(Number(port) + 1, "127.0.0.1", r));
    const home = join(h.runDir, "home");
    mkdirSync(join(home, "postgresql"), { recursive: true });
    const line = `127.0.0.1:${Number(port) + 1}:${full.pathname.slice(1)}:${decodeURIComponent(full.username)}:${FILE_PASSWORD.replace(/[\\:]/g, "\\$&")}\n`;
    const good = join(home, "good");
    const none = join(home, "none");
    writeFileSync(good, `# comment\nmalformed\nother:*:*:*:wrong\n${line}*:*:*:*:late\n`);
    writeFileSync(none, `other:*:*:*:wrong\n#${line}`);
    const to = (extra = "", password = "") => dsn(`sslmode=verify-full${extra}`, (u) => { u.port = String(Number(port) + 1); u.password = password; });
    const passfile = (f) => `&passfile=${encodeURIComponent(f)}`;
    for (const [name, env] of [
      ["inDsn", { DATABASE_URL: to(passfile(good)) }],
      ["inVariable", { DATABASE_URL: to(), PGPASSFILE: good }],
      ["dsnBeforeVariable", { DATABASE_URL: to(passfile(none)), PGPASSFILE: good }],
      ["passwordBeforeFile", { DATABASE_URL: to(passfile(good), full.password) }],
      ["missing", { DATABASE_URL: to(passfile(join(home, "missing"))) }],
      ["noDefault", { DATABASE_URL: to() }],
      ["default", { DATABASE_URL: to() }],
      ["noFallBackToDefault", { DATABASE_URL: to(), PGPASSFILE: none }],
    ]) {
      if (name === "default") for (const f of [join(home, "postgresql", "pgpass.conf"), join(home, ".pgpass")]) copyFileSync(good, f);
      got.clear();
      await fails(`passfile:${name}`, { APPDATA: home, HOME: home, ...pems(), ...env });
      out[`passfile:${name}`].password = [...got].join();
    }
    asks.close();
  }
  // The pool settings are read after the TLS material.
  await fails("badPoolLimit", { DATABASE_URL: PLAIN, ...pems(), POSTGRES_MAX_OPEN_CONNS: "x" });
  await fails("badPoolAndBadPem", { DATABASE_URL: PLAIN, ...pems("x"), POSTGRES_MAX_OPEN_CONNS: "x" });
  {
    // Another server's migration holds the lock: 90 seconds, then the end.
    const holder = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", full.pathname.slice(1), "-At"], { stdio: ["pipe", "pipe", "ignore"] });
    holder.stdin.write("SELECT pg_advisory_lock(7341982001);\nSELECT 'held';\n");
    await new Promise((r) => holder.stdout.on("data", (d) => { if (String(d).includes("held")) r(); }));
    const t = Date.now();
    await fails("migrationLockHeld", { DATABASE_URL: PLAIN, ...pems() }, 120_000);
    const seconds = (Date.now() - t) / 1000;
    out.migrationLockHeld.about90Seconds = seconds > 88 && seconds < 100;
    holder.stdin.end();
    await new Promise((r) => holder.on("close", r));
  }
  // 6 and 7. Empty means unset; file paths alone.
  await serves("filesWithEmptyPems", { DATABASE_URL: dsn(paths(files)) });
  await fails("nothing", { DATABASE_URL: PLAIN });
  await fails("onePathMissing", { DATABASE_URL: dsn(paths({ ...files, key: "" })) });
  await fails("filesDoNotExist", { DATABASE_URL: dsn(paths(MISSING)) });
  await fails("fileKeyOfAnotherCert", { DATABASE_URL: dsn(paths({ ...files, key: join(dirname(files.key), "server.key") })) });
  await fails("fileWrongCa", { DATABASE_URL: dsn(paths({ ...files, ca: files.cert })) });
  {
    // Files are read once, at the start: gone afterwards, new connections
    // still open.
    const dir = join(h.runDir, "certs");
    mkdirSync(dir);
    const copies = { ca: join(dir, "ca.crt"), cert: join(dir, "client.crt"), key: join(dir, "client.key") };
    for (const k of Object.keys(copies)) copyFileSync(files[k], copies[k]);
    writeFileSync(join(temp, "marker"), "");
    await serves("filesReadOnce", { DATABASE_URL: dsn(paths(copies)) });
    rmSync(dir, { recursive: true, force: true });
  }
  out.leaks = leaks;
} catch (e) {
  out.crash = String(e.stack).replaceAll(full.toString(), "DSN");
}
h.done(out);
