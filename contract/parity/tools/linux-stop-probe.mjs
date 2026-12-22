// The connection-level half of shutdown-linux.mjs, run inside the servers'
// network namespace (a node container started with --network
// container:<pg>). There the sockets are the server's own: a refused
// connect, a FIN and an RST are seen as the server's kernel sent them,
// which Docker Desktop's port forwarder hides from the host.
//
// Usage: node linux-stop-probe.mjs <port> <scenario> <{"alice":"token",...}>
//   Prints "ready" once the connections stand, waits for a line on stdin
//   (written when the signal is sent), prints one JSON line with what each
//   connection saw, and exits.
// Scenarios:
//   drain     a login whose body completes 2.5 s after the signal, next to:
//             a keep-alive connection that had its answer, a connection
//             that never sent a byte and one with half a request line (both
//             more than five seconds old), two WebSocket clients; and a new
//             connect while the drain runs
//   deadline  a login that never completes, a keep-alive connection and a
//             WebSocket client
//   fresh     a connection that never sent a byte, about four seconds old
import net from "node:net";
import { wsClients } from "../wsclient.mjs";

const [portArg, scenario, tokensArg] = process.argv.slice(2);
const P = Number(portArg);
const tokens = JSON.parse(tokensArg || "{}");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let t0 = null;
const watch = (sock) => {
  const c = { data: "", ended: null, at: null, sock };
  const end = (how) => { if (c.ended === null) { c.ended = how; c.at = t0 === null ? -1 : Date.now() - t0; } };
  sock.on("data", (d) => { c.data += d.toString("latin1"); });
  sock.on("end", () => end("fin"));
  sock.on("error", (e) => end(e.code));
  sock.on("close", () => end("closed"));
  return c;
};
const raw = (first) => new Promise((resolve, reject) => {
  const sock = net.connect(P, "127.0.0.1");
  const c = watch(sock);
  sock.once("connect", () => { if (first) sock.write(first); resolve(c); });
  sock.once("error", reject);
});
const LOGIN = JSON.stringify({ username: "nobody-here", password: "wrong-password-1" });
const login = (n) => raw(`POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\nContent-Type: application/json\r\nX-Forwarded-For: 198.51.100.${n}\r\nContent-Length: ${LOGIN.length}\r\n\r\n${LOGIN.slice(0, 5)}`);
const answer = (c) => {
  const lines = c.data.split("\r\n\r\n")[0].split("\r\n");
  return lines[0] ? { status: lines[0], connection: lines.find((l) => /^connection:/i.test(l))?.slice(11).trim() ?? null } : null;
};
const call = async (method, path, body, headers) => {
  const r = await fetch(`http://127.0.0.1:${P}${path}`, { method, body: body || undefined, headers });
  return { json: await r.json() };
};
const ws = wsClients({ call, as: (u) => ({ Authorization: `Bearer ${tokens[u]}` }) }, P);
const openWs = async (u) => {
  const client = await ws.open(u);
  client.take();
  return { client, conn: watch(client.socket) };
};
const wsOut = (w, when) => ({ ended: w.conn.ended, when: when(w.conn.at), closeFrame: w.client.closed });
const signalled = () => new Promise((r) => process.stdin.once("data", () => { t0 = Date.now(); r(); }));
const settled = async (conns, ms) => { for (const until = Date.now() + ms; Date.now() < until && conns.some((c) => c.ended === null);) await sleep(20); };
const health = `GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:${P}\r\n\r\n`;

let out;
if (scenario === "drain") {
  const silent = await raw(null);
  const half = await raw("GET /api/hea");
  await sleep(6000);
  const idle = await raw(health);
  const alice = await openWs("alice"), bob = await openWs("bob");
  const slow = await login(21);
  await sleep(700);
  const idleAnswer = answer(idle)?.status ?? null;
  console.log("ready");
  await signalled();
  await sleep(1500);
  const late = await new Promise((r) => { const s = net.connect(P, "127.0.0.1"); s.on("connect", () => { s.destroy(); r("connected"); }); s.on("error", (e) => r(e.code)); });
  await sleep(1000);
  const bodyAt = Date.now() - t0;
  slow.sock.write(LOGIN.slice(5));
  await settled([silent, half, idle, alice.conn, bob.conn, slow], 10000);
  const when = (ms) => (ms === null ? null : ms < 0 ? "before the signal" : ms < 1500 ? "<1.5 s after the signal" : ms < bodyAt ? "during the drain" : ms < bodyAt + 1000 ? "<1 s after the body" : "later");
  out = { newConnection: late, idle: { answeredBefore: idleAnswer, ended: idle.ended, when: when(idle.at) }, silent: { ended: silent.ended, when: when(silent.at) },
    halfRequest: { ended: half.ended, when: when(half.at), answer: answer(half) }, inFlight: { answer: answer(slow), ended: slow.ended, when: when(slow.at) },
    alice: wsOut(alice, when), bob: wsOut(bob, when) };
  out.rawMs = { idle: idle.at, silent: silent.at, half: half.at, body: bodyAt, slow: slow.at, alice: alice.conn.at, bob: bob.conn.at };
} else if (scenario === "deadline") {
  const idle = await raw(health);
  const alice = await openWs("alice");
  const stuck = await login(22);
  await sleep(700);
  console.log("ready");
  await signalled();
  await settled([idle, alice.conn, stuck], 15000);
  const when = (ms) => (ms === null ? null : ms < 0 ? "before the signal" : ms < 1500 ? "<1.5 s after the signal" : ms < 4500 ? "1.5-4.5 s" : ms < 8000 ? "4.5-8 s" : "later");
  out = { idle: { ended: idle.ended, when: when(idle.at) }, inFlight: { answer: answer(stuck), ended: stuck.ended, when: when(stuck.at) }, alice: wsOut(alice, when) };
  out.rawMs = { idle: idle.at, stuck: stuck.at, alice: alice.conn.at };
} else if (scenario === "fresh") {
  const silent = await raw(null);
  await sleep(3500);
  console.log("ready");
  await signalled();
  await settled([silent], 15000);
  out = { silent: { ended: silent.ended, when: silent.at >= 300 && silent.at < 4800 ? "0.3-4.8 s after the signal" : `${silent.at} ms` } };
  out.rawMs = { silent: silent.at };
}
console.log(JSON.stringify(out));
process.exit(0);
