// GET /api/gifs/trending and /api/gifs/search (handlers/gif.go) as far as a
// running server can be compared without reaching Klipy: the answers
// without KLIPY_API_KEY, the checks made before anything is sent, and, with
// a key, the way out. Klipy's host is a constant in the server, so the
// script sets HTTPS_PROXY to a fake proxy on 127.0.0.1 and compares the
// CONNECT request each server sends and its answer when the proxy refuses,
// closes, stalls, or tunnels to something that is not Klipy. What Klipy's
// answers turn into is compared by replaying recorded scenarios instead
// (crates/server/tools/klipy_golden_test.go, uploads/klipy.rs tests).
// Usage: node contract/parity/gif.mjs <server-exe> <port>
// Uses <port>+10 (the fake proxy) and <port>+12 (a TLS server with a
// certificate nobody trusts; needs openssl on PATH, skipped without it).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import net from "node:net";
import { join } from "node:path";
import tls from "node:tls";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const proxyPort = Number(port) + 10;
const tlsPort = Number(port) + 12;
const h = await open(exe, port);
const { as } = h;

// ---- the fake proxy: what it does with a CONNECT is set per call
let mode = "refuse";
const heads = [];
const sockets = new Set();
const OK = "HTTP/1.1 200 Connection established\r\n\r\n";
const proxy = net.createServer((client) => {
  sockets.add(client);
  client.on("error", () => {});
  client.on("close", () => sockets.delete(client));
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
      case "hang": break;
      case "hangAfterOk": client.write(OK); break;
      case "notTls": client.write(OK); client.once("data", () => client.end("HTTP/1.1 400 Bad Request\r\n\r\n")); break;
      case "untrusted": {
        const up = net.connect(tlsPort, "127.0.0.1", () => { client.write(OK); if (rest.length) up.write(rest); client.pipe(up); up.pipe(client); });
        sockets.add(up);
        up.on("error", () => client.destroy());
        up.on("close", () => sockets.delete(up));
        break;
      }
      default: client.destroy();
    }
  };
  client.on("data", onData);
});
await new Promise((ok, fail) => { proxy.once("error", fail); proxy.listen(proxyPort, "127.0.0.1", ok); });

// ---- something that speaks TLS as api.klipy.com with a certificate made
// here: no server may accept it
let requestsOverTls = 0;
let tlsServer = null;
const made = spawnSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=api.klipy.com",
  "-addext", "subjectAltName=DNS:api.klipy.com", "-keyout", join(h.runDir, "fake-klipy.key"), "-out", join(h.runDir, "fake-klipy.crt")], { encoding: "utf8" });
if (made.status === 0) {
  tlsServer = tls.createServer({ key: readFileSync(join(h.runDir, "fake-klipy.key")), cert: readFileSync(join(h.runDir, "fake-klipy.crt")) }, (s) => {
    s.on("error", () => {});
    s.on("data", () => {
      requestsOverTls++;
      const body = '{"result":true,"data":{"data":[],"has_next":false}}';
      s.end(`HTTP/1.1 200 OK\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n${body}`);
    });
  });
  tlsServer.on("tlsClientError", () => {});
  await new Promise((ok, fail) => { tlsServer.once("error", fail); tlsServer.listen(tlsPort, "127.0.0.1", ok); });
}

const get = async (path, headers = {}, method = "GET") => {
  const before = heads.length;
  const start = Date.now();
  const r = await h.call(method, path, undefined, headers);
  const seconds = Math.round((Date.now() - start) / 1000);
  return { status: r.status, body: h.anon(r.text), seconds, connects: heads.slice(before).filter((x) => x.includes("klipy")) };
};

const out = {};
try {
  await h.register(["alice"]);
  const alice = as("alice");

  // ---- no key: both routes are off, before any other check
  await h.restart({ KLIPY_API_KEY: "", HTTPS_PROXY: `http://127.0.0.1:${proxyPort}`, HTTP_PROXY: "", NO_PROXY: "" });
  for (const [k, p] of Object.entries({
    trending: "/api/gifs/trending", trendingPaged: "/api/gifs/trending?per_page=5&page=2", search: "/api/gifs/search?q=cat",
    searchNoQ: "/api/gifs/search", searchEmptyQ: "/api/gifs/search?q=",
  })) out[`noKey ${k}`] = await get(p, alice);
  out["noKey anonymous"] = await get("/api/gifs/trending");
  out["noKey badToken"] = await get("/api/gifs/search?q=cat", { Authorization: "Bearer nope" });
  out["noKey post"] = await get("/api/gifs/trending", alice, "POST");
  out["noKey head"] = await get("/api/gifs/trending", alice, "HEAD");

  // ---- a key: the checks that need no upstream
  await h.restart({ KLIPY_API_KEY: "parity-key", HTTPS_PROXY: `http://127.0.0.1:${proxyPort}`, HTTP_PROXY: "", NO_PROXY: "" });
  for (const [k, p] of Object.entries({
    searchNoQ: "/api/gifs/search", searchEmptyQ: "/api/gifs/search?q=&per_page=5", searchSemicolon: "/api/gifs/search?q=a;b",
    searchBadEscape: "/api/gifs/search?q=%zz", searchOtherCase: "/api/gifs/search?Q=cat",
  })) out[`key ${k}`] = await get(p, alice);
  out["key anonymous"] = await get("/api/gifs/trending");
  out["key anonymousSearch"] = await get("/api/gifs/search?q=cat");
  out["key post"] = await get("/api/gifs/search?q=cat", alice, "POST");

  // ---- a key: the way out, one CONNECT per call, and every failure a 502
  const modes = ["refuse", "authRequired", "accepted", "badHead", "notHttp", "close", "notTls", ...(tlsServer ? ["untrusted"] : []), "hang", "hangAfterOk"];
  for (const m of modes) {
    mode = m;
    out[`trending ${m}`] = await get("/api/gifs/trending?per_page=7", alice);
    if (m !== "hang" && m !== "hangAfterOk") out[`search ${m}`] = await get("/api/gifs/search?q=cat%20dog&page=3", alice);
  }
  if (!tlsServer) out.untrusted = "skipped: no openssl";
  out.requestsOverTls = requestsOverTls;
  // Two calls, two tunnels: nothing of a failed attempt is kept.
  mode = "refuse";
  const before = heads.length;
  await Promise.all([get("/api/gifs/trending", alice), get("/api/gifs/search?q=x", alice)]);
  out.connectsForTwoCalls = heads.slice(before).filter((x) => x.includes("klipy")).length;
} catch (e) {
  out.crash = String(e.stack);
}
for (const s of sockets) s.destroy();
proxy.close();
tlsServer?.close();
h.done(out);
