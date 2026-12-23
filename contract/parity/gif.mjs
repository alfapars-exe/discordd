// GET /api/gifs/trending and /api/gifs/search (handlers/gif.go) as far as a
// running server can be compared without reaching Klipy: the answers
// without KLIPY_API_KEY, the checks made before anything is sent, and, with
// a key, the way out. Klipy's host is a constant in the server, so the
// script sets HTTPS_PROXY to a fake proxy on 127.0.0.1 and compares what
// each server sends it and its answer when the proxy refuses, closes, stops
// in the middle of something, or tunnels to something that is not Klipy:
// an http proxy (the CONNECT request, with and without credentials), a
// SOCKS5 proxy (the handshake, byte for byte) and an https proxy (the name
// and the protocols in the TLS hello). What Klipy's answers turn into is
// compared by replaying recorded scenarios instead
// (crates/server/tools/klipy_golden_test.go, uploads/klipy.rs tests).
//
// The last part gives the server a root to trust (SSL_CERT_FILE) for a fake
// Klipy behind the proxy. Only Go and Rust on Linux read that file, and on
// Linux this script cannot run that part as meant: harness.mjs stops a
// server with taskkill, so restart() there leaves the first server running
// on the port and the case reaches it, without the case's environment. On
// Windows, where it was run, Go asks the system's verifier and Rust uses
// its bundled roots: both refuse the fake's certificate and answer 502, the
// same comparison as "trending tunnel" above. So no 200 through the server
// is compared here; how the Linux roots follow SSL_CERT_FILE and
// SSL_CERT_DIR is a unit test (uploads::klipy::tests,
// ssl_cert_file_and_dir_choose_the_roots, roots_are_loaded_from_pem_as_go_loads_them).
//
// Every proxy setting used here sends api.klipy.com to the fake proxy: a
// setting that let a server go straight to Klipy is never tried.
// Usage: node contract/parity/gif.mjs <server-exe> <port>
// Uses <port>+10 (the fake http proxy), +11 (SOCKS5), +12 (a TLS server as
// api.klipy.com) and +13 (the https proxy). Needs openssl on PATH, for the
// certificate: without it the script fails.
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawnSync } from "node:child_process";
import { mkdirSync, readFileSync } from "node:fs";
import net from "node:net";
import { join } from "node:path";
import tls from "node:tls";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const proxyPort = Number(port) + 10;
const socksPort = Number(port) + 11;
const tlsPort = Number(port) + 12;
const httpsProxyPort = Number(port) + 13;
const h = await open(exe, port);
const { as } = h;

const sockets = new Set();
const track = (s) => { sockets.add(s); s.on("error", () => {}); s.on("close", () => sockets.delete(s)); return s; };
const listen = (server, p) => new Promise((ok, fail) => { server.once("error", fail); server.listen(p, "127.0.0.1", ok); });

// ---- the fake http proxy: what it does with a CONNECT is set per call
let mode = "refuse";
const heads = [];
const OK = "HTTP/1.1 200 Connection established\r\n\r\n";
const proxy = net.createServer((client) => {
  track(client);
  let head = Buffer.alloc(0);
  const onData = (chunk) => {
    head = Buffer.concat([head, chunk]);
    const end = head.indexOf("\r\n\r\n");
    if (end < 0) return;
    client.off("data", onData);
    heads.push(head.subarray(0, end + 4).toString("latin1"));
    const rest = head.subarray(end + 4);
    switch (mode) {
      case "refuse": client.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"); break;
      case "authRequired": client.end("HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\n\r\n"); break;
      case "accepted": client.end("HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n"); break;
      case "badHead": client.end("HTTP/1.1 200 OK\r\nNo Colon Here\r\n\r\n"); break;
      case "notHttp": client.end("SSH-2.0-nope\r\n\r\n"); break;
      case "close": client.destroy(); break;
      // Nothing more is said: the server's own 10 seconds end the call,
      // wherever the proxy stopped.
      case "hang": break;
      case "hangInsideReply": client.write("HTTP/1.1 200 Connec"); break;
      case "replyByteByByte": {
        client.write("HTTP/1.1 200 OK\r\nX-Pad: ");
        const timer = setInterval(() => { if (client.destroyed) clearInterval(timer); else client.write("p"); }, 1000);
        client.on("close", () => clearInterval(timer));
        break;
      }
      case "hangAfterOk": client.write(OK); break;
      // The start of a TLS record in answer to the hello, and no more.
      case "hangInsideHandshake": client.write(OK); client.once("data", () => client.write(Buffer.from([0x16, 0x03, 0x03, 0x00, 0x7a, 0x02, 0x00]))); break;
      case "notTls": client.write(OK); client.once("data", () => client.end("HTTP/1.1 400 Bad Request\r\n\r\n")); break;
      case "tunnel": {
        const up = track(net.connect(tlsPort, "127.0.0.1", () => { client.write(OK); if (rest.length) up.write(rest); client.pipe(up); up.pipe(client); }));
        up.on("error", () => client.destroy());
        break;
      }
      default: client.destroy();
    }
  };
  client.on("data", onData);
});
await listen(proxy, proxyPort);

// ---- the fake SOCKS5 proxy: every message the server sends it, in hex
let socksMode = "open";
const socksSeen = [];
const socks = net.createServer((client) => {
  track(client);
  let stage = "greeting";
  let buf = Buffer.alloc(0);
  const take = (n, label) => { socksSeen.push(`${label} ${buf.subarray(0, n).toString("hex")}`); buf = buf.subarray(n); };
  client.on("data", (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length > 0) {
      if (stage === "greeting") {
        if (buf.length < 2 || buf.length < 2 + buf[1]) return;
        const login = socksMode !== "open" && buf.subarray(2, 2 + buf[1]).includes(2);
        take(2 + buf[1], "greeting");
        if (socksMode === "noMethod") { client.end(Buffer.from([5, 0xff])); return; }
        client.write(Buffer.from([5, login ? 2 : 0]));
        stage = login ? "login" : "connect";
      } else if (stage === "login") {
        if (buf.length < 2 || buf.length < 3 + buf[1] || buf.length < 3 + buf[1] + buf[2 + buf[1]]) return;
        take(3 + buf[1] + buf[2 + buf[1]], "login");
        if (socksMode === "badLogin") { client.end(Buffer.from([1, 1])); return; }
        client.write(Buffer.from([1, 0]));
        stage = "connect";
      } else if (stage === "connect") {
        if (buf.length < 5) return;
        const n = buf[3] === 3 ? 7 + buf[4] : buf[3] === 1 ? 10 : 22;
        if (buf.length < n) return;
        take(n, "connect");
        if (socksMode === "refuse") { client.end(Buffer.from([5, 2, 0, 1, 0, 0, 0, 0, 0, 0])); return; }
        client.write(Buffer.from([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]));
        stage = "tunnel";
      } else if (stage === "tunnel") {
        // Through the tunnel comes a TLS hello; the answer is not TLS, and
        // what the server says to that, if anything, is noted.
        socksSeen.push(`then ${buf[0] === 0x16 ? "a TLS record" : "something else"}`);
        buf = Buffer.alloc(0);
        client.write("HTTP/1.1 400 Bad Request\r\n\r\n");
        setTimeout(() => client.destroy(), 300);
        stage = "answered";
      } else {
        socksSeen.push(`and after the answer ${buf.length} bytes`);
        buf = Buffer.alloc(0);
      }
    }
  });
});
await listen(socks, socksPort);

// ---- a certificate for api.klipy.com made here. No server trusts it
// unless it is told to (the last part).
const keyFile = join(h.runDir, "fake-klipy.key");
const certFile = join(h.runDir, "fake-klipy.crt");
const made = spawnSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=api.klipy.com",
  "-addext", "subjectAltName=DNS:api.klipy.com,DNS:localhost", "-addext", "basicConstraints=critical,CA:FALSE",
  "-keyout", keyFile, "-out", certFile], { encoding: "utf8" });
if (made.status !== 0) {
  // Not skipped: without the certificate half of this script would not run.
  console.error(`gif.mjs needs openssl on PATH to make a certificate: ${made.error ?? made.stderr}`);
  process.exit(1);
}
const identity = { key: readFileSync(keyFile), cert: readFileSync(certFile) };

// ---- something that speaks TLS as api.klipy.com
const page = JSON.stringify({ result: true, data: { data: [{ id: 7, slug: "s7", title: "Seven", file: {
  md: { gif: { url: "https://cdn.test/md.gif", width: 400, height: 300, size: 1 } }, xs: { gif: { url: "https://cdn.test/xs.gif", width: 100, height: 75, size: 1 } } } }], has_next: true } });
const tlsHeads = [];
const namesAskedOfKlipy = new Set();
const tlsServer = tls.createServer({ ...identity, SNICallback: (name, done) => { namesAskedOfKlipy.add(name); done(null, null); } }, (s) => {
  track(s);
  let head = Buffer.alloc(0);
  s.on("data", (chunk) => {
    head = Buffer.concat([head, chunk]);
    const end = head.indexOf("\r\n\r\n");
    if (end < 0) return;
    tlsHeads.push(h.anon(head.subarray(0, end + 4).toString("latin1")));
    head = Buffer.alloc(0);
    s.end(`HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: ${page.length}\r\nConnection: close\r\n\r\n${page}`);
  });
});
tlsServer.on("tlsClientError", () => {});
await listen(tlsServer, tlsPort);

// ---- the https proxy: the TLS hello it is sent says how the server means
// to talk to it. Its certificate is not trusted, so nothing follows.
const namesAskedOfProxy = new Set();
const protocolsOfferedToProxy = [];
let hellosToProxy = 0;
const httpsProxy = tls.createServer({ ...identity,
  SNICallback: (name, done) => { namesAskedOfProxy.add(name); done(null, null); },
  ALPNCallback: ({ protocols }) => { protocolsOfferedToProxy.push(protocols.join(",")); return protocols.includes("http/1.1") ? "http/1.1" : undefined; } }, (s) => { track(s); s.end(); });
httpsProxy.on("connection", (s) => { track(s); hellosToProxy++; });
httpsProxy.on("tlsClientError", () => {});
await listen(httpsProxy, httpsProxyPort);

const get = async (path, headers = {}, method = "GET") => {
  const before = heads.length;
  const start = Date.now();
  const r = await h.call(method, path, undefined, headers);
  const seconds = Math.round((Date.now() - start) / 1000);
  return { status: r.status, body: h.anon(r.text), seconds, connects: heads.slice(before).filter((x) => x.includes("klipy")) };
};
const viaHttp = `http://127.0.0.1:${proxyPort}`;
const env = (extra) => ({ KLIPY_API_KEY: "parity-key", HTTPS_PROXY: viaHttp, HTTP_PROXY: "", NO_PROXY: "", ...extra });

const out = {};
try {
  await h.register(["alice"]);
  const alice = as("alice");

  // ---- no key: both routes are off, before any other check
  await h.restart(env({ KLIPY_API_KEY: "" }));
  for (const [k, p] of Object.entries({
    trending: "/api/gifs/trending", trendingPaged: "/api/gifs/trending?per_page=5&page=2", search: "/api/gifs/search?q=cat",
    searchNoQ: "/api/gifs/search", searchEmptyQ: "/api/gifs/search?q=",
  })) out[`noKey ${k}`] = await get(p, alice);
  out["noKey anonymous"] = await get("/api/gifs/trending");
  out["noKey badToken"] = await get("/api/gifs/search?q=cat", { Authorization: "Bearer nope" });
  out["noKey post"] = await get("/api/gifs/trending", alice, "POST");
  out["noKey head"] = await get("/api/gifs/trending", alice, "HEAD");

  // ---- a key: the checks that need no upstream
  await h.restart(env());
  for (const [k, p] of Object.entries({
    searchNoQ: "/api/gifs/search", searchEmptyQ: "/api/gifs/search?q=&per_page=5", searchSemicolon: "/api/gifs/search?q=a;b",
    searchBadEscape: "/api/gifs/search?q=%zz", searchOtherCase: "/api/gifs/search?Q=cat",
  })) out[`key ${k}`] = await get(p, alice);
  out["key anonymous"] = await get("/api/gifs/trending");
  out["key anonymousSearch"] = await get("/api/gifs/search?q=cat");
  out["key post"] = await get("/api/gifs/search?q=cat", alice, "POST");

  // ---- a key: the way out, one CONNECT per call, and every failure a 502.
  // The modes that stop answer after the server's 10 seconds, to the second.
  const waits = ["hang", "hangInsideReply", "replyByteByByte", "hangAfterOk", "hangInsideHandshake"];
  for (const m of ["refuse", "authRequired", "accepted", "badHead", "notHttp", "close", "notTls", "tunnel", ...waits]) {
    mode = m;
    out[`trending ${m}`] = await get("/api/gifs/trending?per_page=7", alice);
    if (!waits.includes(m)) out[`search ${m}`] = await get("/api/gifs/search?q=cat%20dog&page=3", alice);
  }
  out.requestsOverUntrustedTls = tlsHeads.splice(0).length;
  // Two calls, two tunnels: nothing of a failed attempt is kept.
  mode = "refuse";
  const before = heads.length;
  await Promise.all([get("/api/gifs/trending", alice), get("/api/gifs/search?q=x", alice)]);
  out.connectsForTwoCalls = heads.slice(before).filter((x) => x.includes("klipy")).length;

  // ---- the proxy settings Go reads (golang.org/x/net/http/httpproxy)
  // Credentials go out as Proxy-Authorization.
  await h.restart(env({ HTTPS_PROXY: `http://parity%20user:p%40ss@127.0.0.1:${proxyPort}` }));
  out["proxy credentials"] = await get("/api/gifs/trending", alice);
  // No scheme means http.
  await h.restart(env({ HTTPS_PROXY: `127.0.0.1:${proxyPort}` }));
  out["proxy without a scheme"] = await get("/api/gifs/trending", alice);
  // NO_PROXY entries that look like api.klipy.com and do not name it: a
  // wildcard for another domain, the host on another port, its subdomains
  // only, an address range, a longer name.
  await h.restart(env({ NO_PROXY: "*.klipy.org, klipy.com:8443 ,.api.klipy.com,10.0.0.0/8,[::1],api.klipy.com.evil.test,api.klipy.com:80" }));
  out["proxy kept by NO_PROXY"] = await get("/api/gifs/trending", alice);

  // ---- a SOCKS5 proxy
  const viaSocks = async (m) => {
    socksMode = m;
    const r = await get("/api/gifs/trending", alice);
    return { ...r, socks: socksSeen.splice(0) };
  };
  await h.restart(env({ HTTPS_PROXY: `socks5://127.0.0.1:${socksPort}` }));
  out["socks5 open"] = await viaSocks("open");
  out["socks5 refuse"] = await viaSocks("refuse");
  out["socks5 noMethod"] = await viaSocks("noMethod");
  await h.restart(env({ HTTPS_PROXY: `socks5h://parity:s%20ecret@127.0.0.1:${socksPort}` }));
  out["socks5h login"] = await viaSocks("login");
  out["socks5h badLogin"] = await viaSocks("badLogin");
  out["socks5h noLoginAsked"] = await viaSocks("open");

  // ---- an https proxy, named so that the resolver is asked for it
  await h.restart(env({ HTTPS_PROXY: `https://localhost:${httpsProxyPort}` }));
  out["https proxy"] = await get("/api/gifs/trending", alice);
  out["https proxy hellos"] = hellosToProxy;
  out["https proxy asked for"] = [...namesAskedOfProxy];
  out["https proxy offered"] = protocolsOfferedToProxy;

  // ---- a root to trust: on Windows both answer 502 (see the header; the
  // 200 this was written for needs Linux and a harness that can restart
  // there)
  mkdirSync(join(h.runDir, "no-certs"), { recursive: true });
  await h.restart(env({ SSL_CERT_FILE: certFile, SSL_CERT_DIR: join(h.runDir, "no-certs") }));
  mode = "tunnel";
  out["trusted trending"] = await get("/api/gifs/trending?per_page=7", alice);
  out["trusted search"] = await get("/api/gifs/search?q=cat%20dog&page=3", alice);
  out["trusted requests"] = tlsHeads.splice(0);
  out["klipy asked for"] = [...namesAskedOfKlipy];
} catch (e) {
  out.crash = String(e.stack);
}
for (const s of sockets) s.destroy();
for (const server of [proxy, socks, tlsServer, httpsProxy]) server.close();
h.done(out);
