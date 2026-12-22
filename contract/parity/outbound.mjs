// Outbound requests as the other side sees them, against fakes on this
// machine: the e-mail (Resend) client's requests byte for byte at a fake
// provider (header order, chunked body, connection reuse, gzip answers,
// redirects), through a recording HTTP proxy (absolute-form requests,
// Proxy-Authorization, CONNECT), through CONNECT tunnels to a TLS provider
// and through an https:// proxy (a test certificate trusted through
// SSL_CERT_FILE); the error text of a failed diagnostics e-mail, the
// one-minute timeout included; and the link preview service answering 503
// PREVIEW_STOPPING to a request in flight when the server is interrupted.
// A 2xx answer whose body is reset, cut short or stalls gives the read's
// own error. Run once per server and diff.
//
// The link preview fetch itself cannot be driven from here: its address
// policy refuses this machine. Its wire format is compared with Go's by the
// Rust unit tests that replay crates/server/tests/outbound_go_vectors.txt.
//
// Usage: node contract/parity/outbound.mjs <server-exe> <port>
// The fakes listen on <port>+1 .. <port>+6. Takes about three minutes (the
// two one-minute timeouts). Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER
// (harness.mjs), and Go for the launcher (interrupt-launcher.go).
import { spawn, spawnSync } from "node:child_process";
import { createHash, createSign, generateKeyPairSync, randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import tls from "node:tls";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import { open } from "./harness.mjs";

const [exe, portArg] = process.argv.slice(2);
const port = Number(portArg);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const root = fileURLToPath(new URL("../..", import.meta.url));
const PORTS = { PROVIDER: port + 1, SECOND: port + 2, PROXY: port + 3, TLSPROVIDER: port + 4, TLSPROXY: port + 5, UNTRUSTED: port + 6 };

// ------------------------------------------------------------ certificates
// A self-signed certificate for the given names, built by hand: the servers
// trust it through SSL_CERT_FILE.
const der = (tag, ...parts) => {
  const body = Buffer.concat(parts);
  const len = body.length < 128 ? [body.length] : body.length < 256 ? [0x81, body.length] : [0x82, body.length >> 8, body.length & 255];
  return Buffer.concat([Buffer.from([tag, ...len]), body]);
};
const hex = (s) => Buffer.from(s, "hex");
function selfSigned(names, subject) {
  const { publicKey, privateKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
  const alg = der(0x30, hex("06082a8648ce3d040302")); // ecdsa-with-SHA256
  const name = der(0x30, der(0x31, der(0x30, hex("0603550403"), der(0x0c, Buffer.from(subject)))));
  const time = (ms) => der(0x17, Buffer.from(new Date(ms).toISOString().replace(/[-:T]/g, "").slice(2, 14) + "Z"));
  const san = der(0x30, ...names.map((n) => der(0x82, Buffer.from(n))));
  const tbs = der(0x30,
    der(0xa0, der(0x02, Buffer.from([2]))),
    der(0x02, Buffer.concat([Buffer.from([1]), randomBytes(8)])),
    alg, name, der(0x30, time(Date.now() - 3600e3), time(Date.now() + 86400e3)), name,
    publicKey.export({ type: "spki", format: "der" }),
    der(0xa3, der(0x30, der(0x30, hex("0603551d11"), der(0x04, san)))));
  const sig = createSign("SHA256").update(tbs).sign(privateKey);
  const cert = der(0x30, tbs, alg, der(0x03, Buffer.concat([Buffer.from([0]), sig])));
  return {
    cert: `-----BEGIN CERTIFICATE-----\n${cert.toString("base64").match(/.{1,64}/g).join("\n")}\n-----END CERTIFICATE-----\n`,
    key: privateKey.export({ type: "pkcs8", format: "pem" }),
  };
}

// ------------------------------------------------------------------ fakes
// A scripted server: every complete request is recorded with the number of
// its connection and answered by the next step of the queue.
//   { reply, close }  write the reply; close the connection after it
//   { reply, reset }  write the reply; reset the connection (RST) `reset` ms later
//   { tunnel: port }  answer a CONNECT and join the connection to that port
//   { hang: true }    never answer (after the reply, if there is one)
function fake(name, secure) {
  const f = { name, seen: [], hello: [], queue: [], conns: 0 };
  const onConn = (sock) => {
    const conn = f.conns++;
    if (secure) f.hello.push({ conn, sni: sock.servername || null, alpn: sock.alpnProtocol || null });
    let buf = Buffer.alloc(0);
    let tunnelled = false;
    sock.on("error", () => {});
    sock.on("data", (d) => {
      if (tunnelled) return;
      buf = Buffer.concat([buf, d]);
      for (;;) {
        const end = buf.indexOf("\r\n\r\n");
        if (end < 0) return;
        const head = buf.subarray(0, end + 4).toString("latin1");
        let total = end + 4;
        if (/\r\nTransfer-Encoding: chunked\r\n/i.test(head)) {
          const fin = buf.indexOf("0\r\n\r\n", end + 4);
          if (fin < 0) return;
          total = fin + 5;
        } else {
          const m = /\r\nContent-Length: (\d+)\r\n/i.exec(head);
          if (m) total += Number(m[1]);
          if (buf.length < total) return;
        }
        f.seen.push({ conn, raw: buf.subarray(0, total) });
        buf = buf.subarray(total);
        const step = f.queue.shift() ?? { reply: json("200 OK", `{"id":"unscripted"}`) };
        if (step.hang && !step.reply) return;
        if (step.tunnel) {
          tunnelled = true;
          const up = net.connect(step.tunnel, "127.0.0.1");
          up.on("error", () => sock.destroy());
          sock.on("close", () => up.destroy());
          up.on("close", () => sock.destroy());
          sock.write("HTTP/1.1 200 Connection established\r\n\r\n");
          sock.pipe(up);
          up.pipe(sock);
          return;
        }
        if (step.reply) sock.write(step.reply);
        if (step.close) { sock.end(); return; }
        if (step.reset) { setTimeout(() => sock.resetAndDestroy(), step.reset); return; }
        if (step.hang) return;
      }
    });
  };
  f.server = secure
    ? tls.createServer({ ...secure, ALPNCallback: ({ servername, protocols }) => {
      f.offered.push({ sni: servername || null, protocols });
      return protocols.includes("http/1.1") ? "http/1.1" : undefined;
    } }, onConn)
    : net.createServer(onConn);
  f.offered = [];
  f.server.on("tlsClientError", () => {});
  return f;
}
const json = (status, body, extra = []) =>
  `HTTP/1.1 ${status}\r\n${["Content-Type: application/json", ...extra, `Content-Length: ${Buffer.byteLength(body)}`].join("\r\n")}\r\n\r\n${body}`;
const chunkedGzip = (body) => {
  const z = gzipSync(Buffer.from(body));
  return Buffer.concat([
    Buffer.from("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n"),
    Buffer.from(`${z.length.toString(16)}\r\n`), z, Buffer.from("\r\n0\r\n\r\n"),
  ]);
};

const trusted = selfSigned(["resend.example.test", "localhost"], "hichat parity test");
const untrusted = selfSigned(["resend.example.test"], "hichat parity stranger");
const fakes = {
  PROVIDER: fake("PROVIDER"), SECOND: fake("SECOND"), PROXY: fake("PROXY"),
  TLSPROVIDER: fake("TLSPROVIDER", trusted), TLSPROXY: fake("TLSPROXY", trusted), UNTRUSTED: fake("UNTRUSTED", untrusted),
};
for (const [name, f] of Object.entries(fakes)) await new Promise((r) => f.server.listen(PORTS[name], "127.0.0.1", r));

// ---------------------------------------------------------------- launcher
const work = mkdtempSync(join(tmpdir(), "hichat-outbound-"));
const launcher = join(work, "launcher.exe");
if (spawnSync("go", ["build", "-o", launcher, join(root, "contract", "parity", "interrupt-launcher.go")],
  { cwd: join(root, "server"), env: { ...process.env, CGO_ENABLED: "0" } }).status !== 0) throw new Error("launcher build");
const breakFile = join(work, "break");
const roots = join(work, "roots.pem");
writeFileSync(roots, trusted.cert);
const at = (name) => `127.0.0.1:${PORTS[name]}`;
Object.assign(process.env, {
  HICHAT_PARITY_TARGET: resolve(exe), HICHAT_PARITY_BREAK_FILE: breakFile,
  RESEND_API_KEY: " 're_test_key' ", RESEND_FROM: "noreply@hichat.test", RESEND_BASE_URL: `http://${at("PROVIDER")}/`,
  DIAG_REPORT_TO: "ops@x.io", HTTP_PROXY: "", HTTPS_PROXY: "", NO_PROXY: "", ALL_PROXY: "", SSL_CERT_FILE: roots, SSL_CERT_DIR: "",
  // Off Linux, Go reads SSL_CERT_FILE only with this setting (the server's
  // go.mod predates Go 1.27, whose default it is); on Linux it always does.
  GODEBUG: "x509sslcertoverrideplatform=1",
});

const h = await open(launcher, String(port));
// After the harness's own exit handler, which stops the launcher.
process.on("exit", () => { try { rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch {} });
const { q, call, anon, users, as } = h;

// ------------------------------------------------------------- what is kept
const norm = (s) => {
  let out = String(s);
  // The server's own port of a loopback connection ("->" is "-\u003e" in
  // a JSON row).
  out = out.replace(/127\.0\.0\.1:\d+(->|-\\u003e)/g, "127.0.0.1:LOCAL$1");
  for (const [name, p] of Object.entries(PORTS)) out = out.replaceAll(`:${p}`, `:${name}`);
  return anon(out).replace(/token=[A-Za-z0-9_%-]{20,}/g, "token=TOKEN").replace(/[0-9a-f]{64}/g, "HEX64");
};
let bodiesShown = 0;
const show = (name, s) => {
  const text = s.raw.toString("latin1");
  const cut = text.indexOf("\r\n\r\n");
  const head = norm(text.slice(0, cut)).split("\r\n");
  let body = s.raw.subarray(cut + 4);
  let framing = body.length ? "counted" : "none";
  if (/\r\nTransfer-Encoding: chunked/i.test(text.slice(0, cut))) {
    const sizes = [];
    const parts = [];
    for (let i = 0; i < body.length;) {
      const eol = body.indexOf("\r\n", i);
      const n = parseInt(body.subarray(i, eol).toString("latin1"), 16);
      sizes.push(n);
      parts.push(body.subarray(eol + 2, eol + 2 + n));
      i = eol + 2 + n + 2;
    }
    framing = `chunks ${sizes.length - 1}, last ${sizes.at(-1)}`;
    body = Buffer.concat(parts);
  }
  const masked = norm(body.toString("utf8"));
  const out = { at: name, conn: s.conn, head, framing, bytes: body.length, sha: createHash("sha256").update(masked).digest("hex").slice(0, 16) };
  // The first two bodies in full (a verification mail and a diagnostics
  // mail are the two shapes); the rest by length and digest.
  if (body.length && bodiesShown < 2) { bodiesShown++; out.body = masked.length > 1500 ? `${masked.slice(0, 1500)}…` : masked; }
  return out;
};
const take = () => {
  const out = [];
  for (const [name, f] of Object.entries(fakes)) {
    for (const hl of f.hello.splice(0)) out.push({ at: name, conn: hl.conn, hello: { sni: hl.sni, chosen: hl.alpn } });
    // One entry for a handshake that took two hellos (a retry request).
    const offered = f.offered.splice(0).map((o) => JSON.stringify(o));
    for (const o of offered.filter((o, i) => o !== offered[i - 1])) out.push({ at: name, offered: JSON.parse(o) });
    for (const s of f.seen.splice(0)) out.push(show(name, s));
  }
  return out;
};
const sum = (r) => [r.status, r.json?.error ?? null, r.json?.code ?? null, r.retry, r.json?.data ?? null];

let nextUser = 0;
const names = Array.from({ length: 30 }, (_, i) => `u${String(i).padStart(2, "0")}`);
// One verification e-mail: the send is part of the request, so the status
// tells whether the provider's answer was taken as a delivery.
const verify = async (steps) => {
  for (const [name, list] of Object.entries(steps)) fakes[name].queue.push(...list);
  const u = names[nextUser++];
  const r = await call("POST", "/api/users/me/email-verification", JSON.stringify({ expected_user_id: users[u].id, generation: 0 }), as(u));
  await sleep(300);
  for (const f of Object.values(fakes)) f.queue.length = 0;
  return { answer: sum(r), wire: take() };
};
// One diagnostics e-mail: sent in the background, its failure is the
// app_logs row with the client's error text.
const diag = async (steps, wait = 8000) => {
  for (const [name, list] of Object.entries(steps)) fakes[name].queue.push(...list);
  const fd = new FormData();
  fd.append("description", "outbound parity");
  fd.append("file", new Blob(["log line\n"]), "client.log");
  const r = await fetch(`http://127.0.0.1:${port}/api/diagnostics-report`, { method: "POST", headers: as("u00"), body: fd });
  await r.text();
  let rows = "";
  for (const until = Date.now() + wait; Date.now() < until && rows === "";) {
    await sleep(500);
    rows = q(`SELECT level, category, message, metadata FROM app_logs WHERE message LIKE 'diagnostics_email%' ORDER BY message, metadata`);
  }
  await sleep(300);
  q(`DELETE FROM app_logs WHERE message LIKE 'diagnostics%'`);
  for (const f of Object.values(fakes)) f.queue.length = 0;
  // Which of the client's two timers a timeout is reported from is a race
  // inside Go's net/http: either text may come back, from the same binary.
  // The same race while the body is read: the context's deadline, or the
  // client's timer (with cancelTimerBody's note).
  const text = norm(rows).replace(/(context deadline exceeded|net\/http: request canceled) \(Client\.Timeout exceeded while awaiting headers\)/,
    "<deadline exceeded or request canceled> (Client.Timeout exceeded while awaiting headers)")
    .replace(/(context deadline exceeded|net\/http: request canceled)( \(Client\.Timeout or context cancellation while reading body\))?/,
      "<deadline exceeded or request canceled>[ (Client.Timeout or context cancellation while reading body)]");
  return { status: r.status, rows: text, wire: take() };
};
const ok = (id, extra) => ({ reply: json("200 OK", `{"id":"${id}"}`, extra) });
const proxyEnv = (base, env = {}) => ({ RESEND_BASE_URL: base, ...env });

const out = {};
try {
  await h.register(names);
  await sleep(1000);
  out.atRegistration = take();

  // ------------------------------------------------------- the provider
  // Both proxy variables point at the recording proxy: a loopback provider
  // is never sent through it.
  await h.restart(proxyEnv(`http://${at("PROVIDER")}/v1/x?q=1`, { HTTP_PROXY: `http://${at("PROXY")}`, HTTPS_PROXY: `http://${at("PROXY")}` }));
  const P = (...list) => ({ PROVIDER: list });
  out["plain"] = await verify(P(ok("a")));
  out["gzip answer on the same connection"] = await verify(P({ reply: chunkedGzip(`{"id":"zipped"}`) }));
  out["connection close"] = await verify(P({ ...ok("c", ["Connection: close"]), close: true }));
  out["301 becomes a GET"] = await verify(P({ reply: json("301 Moved Permanently", "", ["Location: /moved?x=1"]) }, ok("moved")));
  out["303 to another host"] = await verify({
    PROVIDER: [{ reply: json("303 See Other", "", [`Location: http://localhost:${PORTS.SECOND}/elsewhere`]) }],
    SECOND: [ok("elsewhere")],
  });
  out["unread tail is drained"] = await verify(P({ reply: json("200 OK", `{"id":"tail"}${" ".repeat(3000)}`) }));
  out["after the tail"] = await verify(P(ok("d")));
  out["answer then close without notice"] = await verify(P({ ...ok("e"), close: true }));
  out["after the silent close"] = await verify(P(ok("f")));
  out["204 is not a delivery"] = await verify(P({ reply: "HTTP/1.1 204 No Content\r\n\r\n" }));
  out["2xx without an id"] = await verify(P({ reply: json("202 Accepted", `{"object":"email"}`) }));
  out["provider 500"] = await verify(P({ reply: json("500 Internal Server Error", `{"statusCode":500,"name":"application_error","message":"boom"}`) }));

  // Failures by their text (the diagnostics mail logs it).
  out["diag delivered"] = await diag(P(ok("diag")));
  out["diag 307 is the answer"] = await diag(P({ reply: json("307 Temporary Redirect", `{"message":"go there"}`, ["Location: /again"]) }));
  out["diag 308 without a body"] = await diag(P({ reply: json("308 Permanent Redirect", "", ["Location: /again"]) }));
  out["diag 429"] = await diag(P({ reply: json("429 Too Many Requests", `{"statusCode":429,"name":"rate_limit_exceeded","message":"slow down"}`,
    ["ratelimit-limit: 2", "ratelimit-remaining: 0", "ratelimit-reset: 1", "retry-after: 1"]) }));
  out["diag 422"] = await diag(P({ reply: json("422 Unprocessable Entity", `{"statusCode":422,"name":"validation_error","message":"bad <to>"}`) }));
  out["diag 409 other"] = await diag(P({ reply: json("409 Conflict", `{"statusCode":409,"name":"concurrent_idempotent_requests","message":"busy"}`) }));
  out["diag empty 200"] = await diag(P({ reply: "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n" }));
  out["diag not json"] = await diag(P({ reply: "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\n\r\n<html>" }));
  out["diag redirect loop"] = await diag(P(...Array.from({ length: 11 }, (_, i) => ({ reply: json("302 Found", "", [`Location: /${i + 1}`]) }))));
  out["diag redirect to another scheme"] = await diag(P({ reply: json("302 Found", "", ["Location: ftp://127.0.0.1/x"]) }));
  out["diag garbage answer"] = await diag(P({ reply: "garbage\r\n\r\n", close: true }));
  out["diag closed without an answer"] = await diag(P({ close: true }));
  // A 2xx whose body fails: the read's own error, unless a refused byte
  // came first.
  const head100 = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n";
  out["diag 2xx body reset"] = await diag(P({ reply: `${head100}{"id":"a`, reset: 300 }));
  out["diag 2xx syntax error before a reset"] = await diag(P({ reply: `${head100}{"id" 1`, reset: 300 }));
  out["diag 2xx syntax error before a stall"] = await diag(P({ reply: `${head100}{"id":x`, hang: true }));
  out["diag 2xx body cut short"] = await diag(P({ reply: `${head100}{"id":"a`, close: true }));
  out["diag after the failures"] = await diag(P(ok("again")));
  // The one-minute timeout: the provider never answers.
  const started = Date.now();
  const timedOut = await diag(P({ hang: true }), 75000);
  out["diag timeout"] = { ...timedOut, after: Math.abs(Date.now() - started - 60500) < 4000 ? "about a minute" : Date.now() - started };
  // The same minute while the body of a 2xx is read.
  const stalledAt = Date.now();
  const stalled = await diag(P({ reply: `${head100}{"id":"a`, hang: true }), 75000);
  out["diag 2xx body stalls"] = { ...stalled, after: Math.abs(Date.now() - stalledAt - 60500) < 4000 ? "about a minute" : Date.now() - stalledAt };
  out["proxy untouched by loopback targets"] = fakes.PROXY.conns;

  // ------------------------------------------------------- an HTTP proxy
  await h.restart(proxyEnv("http://resend.example.test/api/", { HTTP_PROXY: `http://user:p%40ss@${at("PROXY")}` }));
  const X = (...list) => ({ PROXY: list });
  out["http proxy"] = await verify(X(ok("p1")));
  out["http proxy again"] = await verify(X(ok("p2")));
  out["http proxy answers 407"] = await diag(X({ reply: "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\n\r\n" }));

  // --------------------------------- CONNECT through an HTTP proxy, to TLS
  await h.restart(proxyEnv("https://resend.example.test/", { HTTPS_PROXY: `http://user:pw@${at("PROXY")}` }));
  out["connect refused"] = await diag(X({ reply: "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n", close: true }));
  out["connect to an untrusted provider"] = await diag(X({ tunnel: PORTS.UNTRUSTED }));
  out["connect"] = await verify({ PROXY: [{ tunnel: PORTS.TLSPROVIDER }], TLSPROVIDER: [ok("t1")] });
  out["tunnel reused"] = await verify({ TLSPROVIDER: [ok("t2")] });

  // ------------------------------------------------------ an https proxy
  await h.restart(proxyEnv("http://resend.example.test/", { HTTP_PROXY: `https://user:pw@localhost:${PORTS.TLSPROXY}` }));
  out["https proxy"] = await verify({ TLSPROXY: [ok("s1")] });
  await h.restart(proxyEnv("https://resend.example.test/", { HTTPS_PROXY: `https://localhost:${PORTS.TLSPROXY}` }));
  out["connect through an https proxy"] = await verify({ TLSPROXY: [{ tunnel: PORTS.TLSPROVIDER }], TLSPROVIDER: [ok("s2")] });

  // ---------------------------------------------- interrupted mid-preview
  // The preview cache table is locked, so the flight of a request waits in
  // its cache read (at most a second); the interrupt cancels it.
  await h.restart();
  const container = process.env.HICHAT_E2E_PG_CONTAINER;
  const dbName = q(`SELECT current_database()`);
  const locker = spawn("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At"], { stdio: ["pipe", "pipe", "ignore"] });
  let lockOut = "";
  locker.stdout.on("data", (d) => { lockOut += d; });
  locker.stdin.write("BEGIN;\nLOCK TABLE link_previews IN ACCESS EXCLUSIVE MODE;\nSELECT 'locked';\n");
  for (let i = 0; i < 100 && !lockOut.includes("locked"); i++) await sleep(100);
  const preview = (path) => call("GET", `/api/link-preview?url=${encodeURIComponent(`http://127.0.0.1/${path}`)}`, undefined, as("u00"))
    .then((r) => [r.status, r.json?.error ?? null, r.json?.code ?? null, r.type], (e) => `no answer: ${e.cause?.code ?? e.message}`);
  const flights = [preview("stop-a"), preview("stop-a"), preview("stop-b")];
  await sleep(300);
  writeFileSync(breakFile, "");
  out["interrupted previews"] = await Promise.all(flights);
  let code = null;
  for (let i = 0; i < 150 && code === null; i++) {
    if (existsSync(`${breakFile}.exit`)) code = readFileSync(`${breakFile}.exit`, "utf8");
    else await sleep(100);
  }
  out["server ended after the interrupt"] = code === null ? "still running" : `exit ${code}`;
  locker.stdin.end("ROLLBACK;\n\\q\n");
  await new Promise((r) => locker.on("close", r));
  out["nothing cached for the interrupted previews"] = q(`SELECT count(*) FROM link_previews`);
} catch (e) {
  out.error = String(e.stack || e);
}
for (const f of Object.values(fakes)) f.server.close();
h.done(out);
