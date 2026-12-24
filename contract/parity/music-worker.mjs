// The remote yt-dlp executor (HICHAT_MUSIC_WORKER_TOKEN), with the real Go
// helpers on both ends: the server starts hichat-media-exec in place of
// yt-dlp, which asks the server's private socket, and music-worker, which
// has no listening port, connects to the server and runs a stand-in yt-dlp.
//
// What runs:
//   real worker  music-worker: a search over HTTP by a member in voice, and
//                hichat-media-exec with the same arguments for each kind of
//                answer (result, empty, provider refusal, too much output)
//   own worker   this script as the worker (raw frames): audio and metadata,
//                which the Go worker takes only after a DNS lookup of the
//                video's host; frames the server refuses, busy slots, a
//                caller that goes away, a lost control connection, a job that is
//                not collected (10 s), keepalives (15 s)
//   refusals     both routes without, with a wrong and with a good token,
//                every other method, Origin, no upgrade
//   startup      no token, a short one, no hichat-media-exec
//   shutdown     Ctrl+C with a worker and a song: the sockets end and the
//                private directory is gone
// No token or cookie may be in any log or answer.
//
// Run once per server and diff the outputs. No network beyond 127.0.0.1.
// Usage: node contract/parity/music-worker.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs),
// go (the helpers) and rustc (ctrlrun.mjs).
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const raw = (name, v) => process.stderr.write(`${name}: ${JSON.stringify(v)}\n`);
const root = fileURLToPath(new URL("../..", import.meta.url));
const TOKEN = randomBytes(24).toString("hex"), COOKIE = `cookie${randomBytes(12).toString("hex")}`;
const CONTROL = "/api/internal/music-worker/control", JOB = "/api/internal/music-worker/job";

// A short directory: a Unix socket's path has room for 108 bytes. The
// servers make their private directory in `tmp`.
const dir = mkdtempSync(join(tmpdir(), "hmw-"));
const bin = join(dir, "bin"), tmp = join(dir, "t");
mkdirSync(bin); mkdirSync(tmp);
const children = new Set();
process.on("exit", () => {
  for (const c of children) if (c.exitCode === null) spawnSync("taskkill", ["/PID", String(c.pid), "/T", "/F"], { stdio: "ignore" });
  try { rmSync(dir, { recursive: true, force: true }); } catch {}
});

// The stand-in yt-dlp: the search text says what it does.
writeFileSync(join(dir, "ytdlp.go"), `package main

import (
	"fmt"
	"os"
	"strings"
)

func main() {
	args := strings.Join(os.Args[1:], " ")
	_, text, _ := strings.Cut(os.Args[len(os.Args)-1], ":")
	secret := os.Getenv("HICHAT_MUSIC_WORKER_TOKEN") != "" || os.Getenv("HICHAT_MUSIC_WORKER_TOKEN_FILE") != ""
	fail := func(s string) { fmt.Fprintln(os.Stderr, s); os.Exit(1) }
	switch {
	case text == "bot":
		fail("ERROR: [youtube] x: Sign in to confirm you're not a bot. ${COOKIE}")
	case text == "geo":
		fail("ERROR: [youtube] x: The uploader has not made this video available in your country")
	case text == "limit":
		fail("ERROR: HTTP Error 429: Too Many Requests")
	case text == "broken":
		fail("ERROR: something else ${COOKIE}")
	case text == "empty":
	case text == "big":
		os.Stdout.WriteString(strings.Repeat("x", 5<<20))
	default:
		fmt.Printf("{\\"id\\":\\"aaaaaaaaaaa\\",\\"title\\":%q,\\"uploader\\":\\"Band <&>\\",\\"duration\\":215.5,\\"cookies\\":\\"${COOKIE}\\"}\\n", text)
		fmt.Printf("{\\"id\\":\\"bbbbbbbbbbb\\",\\"title\\":\\"cookies=%v secret=%v\\",\\"channel\\":\\"C\\",\\"duration\\":10}\\nnot json\\n", strings.Contains(args, "--cookies"), secret)
	}
}
`);
const build = (out, what, cwd) => {
  const r = spawnSync("go", ["build", "-o", out, what], { cwd, env: { ...process.env, CGO_ENABLED: "0" }, encoding: "utf8" });
  if (r.status !== 0) throw new Error(r.stderr);
};
build(join(bin, "hichat-media-exec.exe"), "./cmd/hichat-media-exec", join(root, "server"));
build(join(dir, "music-worker.exe"), "./cmd/music-worker", join(root, "server"));
build(join(dir, "worker-yt-dlp.exe"), join(dir, "ytdlp.go"), dir);
writeFileSync(join(dir, "token"), `${TOKEN}\n`);
writeFileSync(join(dir, "cookies"), `# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t4102444800\tSID\t${COOKIE}\n`);
// The server's own yt-dlp and ffmpeg fail: only the worker's can answer.
for (const tool of ["yt-dlp", "ffmpeg", "deno"]) writeFileSync(join(bin, `${tool}.cmd`), "@echo local>&2\r\n@exit /b 1\r\n");
const PATH = process.env.PATH;
process.env.PATH = `${bin};${PATH}`;
delete process.env.SPACE_ID; delete process.env.SDK_SPACE;
const ON = { HICHAT_MUSIC_WORKER_TOKEN: TOKEN, TEMP: tmp, TMP: tmp, HICHAT_MUSIC_EXECUTOR_SOCKET: join(dir, "stale.sock") };

const h = await open(exe, port, { env: ON, wrap: ctrlrun() });
const { q, call, as, users } = h;
const ws = wsClients(h, port);
const out = {};
const dirs = () => readdirSync(tmp).filter((n) => n.startsWith("hichat-music-"));
const socket = () => join(tmp, dirs()[0], "executor.sock");
const until = async (what, test, ms = 20000) => {
  for (const end = Date.now() + ms; Date.now() < end; await sleep(25)) { const v = await test(); if (v) return v; }
  throw new Error(`waited for ${what}`);
};

// One plain request on its own connection: status, the headers that say
// something and the body.
const ask = (method, path, headers = {}) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, method, path, headers, agent: false });
  req.on("error", reject);
  req.on("upgrade", (res, s) => { s.destroy(); resolve([101]); });
  req.on("response", (res) => { let b = ""; res.on("data", (d) => { b += d; }); res.on("end", () =>
    resolve([res.statusCode, res.headers["content-type"] ?? null, res.headers["x-content-type-options"] ?? null,
      res.headers.allow ?? null, res.headers["sec-websocket-version"] ?? null, b])); });
  req.end();
});
const bearer = { Authorization: `Bearer ${TOKEN}` };
const UPGRADE = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==" };

// A worker's connection: frames in and out, each frame as it was cut.
const dial = (path, headers = {}) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path, headers: { ...UPGRADE, ...bearer, ...headers }, agent: false });
  req.on("error", reject);
  req.on("response", (res) => { let b = ""; res.on("data", (d) => { b += d; }); res.on("end", () => resolve({ refused: [res.statusCode, b] })); });
  req.on("upgrade", (res, s, head) => {
    const c = { frames: [], pings: [], ended: false, socket: s, accept: res.headers["sec-websocket-accept"], status: res.statusMessage };
    let buf = head;
    const parse = () => {
      for (;;) {
        if (buf.length < 2) return;
        let len = buf[1] & 0x7f, off = 2;
        if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
        if (buf.length < off + len) return;
        const f = { fin: buf[0] >> 7, op: buf[0] & 15, masked: buf[1] >> 7, data: buf.subarray(off, off + len) };
        // The server closes a control connection that sends no pong for 45 s.
        if (f.op === 9) { c.pings.push(f); c.send(10, f.data); } else c.frames.push(f);
        buf = buf.subarray(off + len);
      }
    };
    s.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
    s.on("error", () => {});
    s.on("close", () => { c.ended = true; });
    c.send = (op, data, fin = 0x80) => {
      const p = Buffer.from(data), mask = randomBytes(4);
      const h2 = p.length < 126 ? Buffer.from([fin | op, 0x80 | p.length]) : p.length < 65536 ? Buffer.from([fin | op, 0xfe, p.length >> 8, p.length & 255])
        : Buffer.from([fin | op, 0xff, 0, 0, 0, 0, p.length >>> 24, (p.length >> 16) & 255, (p.length >> 8) & 255, p.length & 255]);
      return s.write(Buffer.concat([h2, mask, p.map((b, i) => b ^ mask[i & 3])]));
    };
    c.next = (ms) => until("a frame", () => c.frames.shift() ?? null, ms);
    c.closed = () => until("the end", () => c.ended);
    parse();
    resolve(c);
  });
  req.end();
});
const shown = (f) => ({ fin: f.fin, op: f.op, masked: f.masked, text: f.data.toString().replace(/[0-9a-f]{64}/g, "HEX64") });

// hichat-media-exec as the server starts it.
const YT = "%(.{id,title,uploader,channel,duration,thumbnail})j";
const COMMON = ["--ignore-config", "--no-plugin-dirs", "--no-remote-components"];
const args = {
  search: (s) => [...COMMON, "--flat-playlist", "--playlist-end", "5", "--skip-download", "--print", YT, "--socket-timeout", "10", "--extractor-retries", "1", "--use-extractors", "Youtube.*", "--", `ytsearch5:${s}`],
  metadata: (u) => [...COMMON, "--no-playlist", "--flat-playlist", "--lazy-playlist", "--playlist-end", "201", "--skip-download", "--print", YT, "--ignore-errors", "--socket-timeout", "10", "--extractor-retries", "1", "--use-extractors", "Youtube.*", "--", u],
  audio: (u, seek) => [...COMMON, "--no-playlist", "--no-progress", "-f", "bestaudio/best", "--use-extractors", "Youtube.*", ...(seek ? ["--download-sections", `*${seek}-inf`] : []), "-o", "-", "--", u],
};
const start = (argv) => {
  const p = spawn(join(bin, "hichat-media-exec.exe"), argv, { env: { ...process.env, HICHAT_MUSIC_EXECUTOR_SOCKET: socket() }, stdio: ["ignore", "pipe", "pipe"] });
  children.add(p);
  const got = [], err = [];
  p.stdout.on("data", (d) => got.push(d)); p.stderr.on("data", (d) => err.push(d));
  p.size = () => got.reduce((a, b) => a + b.length, 0);
  p.end = new Promise((r) => p.on("close", (code) => { children.delete(p); const b = Buffer.concat(got); r({ code, err: Buffer.concat(err).toString().trim(), bytes: b.length, out: b.length < 2000 ? b.toString() : createHash("sha256").update(b).digest("hex") }); }));
  return p;
};
const run = (argv) => start(argv).end;
const URL1 = "https://www.youtube.com/watch?v=aaaaaaaaaaa";

const setUp = async () => {
  await h.register(["alice"]);
  const id = users.alice.id, T = "TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'";
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES ('r_owner','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id}','r_owner','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,user_limit,bitrate,created_at) VALUES ('v1','s1','Music','voice',1,0,64000,${T})`);
};
const search = async (text) => {
  const r = await call("GET", `/api/servers/s1/channels/v1/music/search?q=${encodeURIComponent(text)}`, undefined, as("alice"));
  return JSON.parse(h.anon(JSON.stringify([r.status, r.json])));
};

try {
  await setUp();
  out.privateDirectories = dirs().length;

  // --- refusals
  const refusals = {};
  for (const [name, path] of [["control", CONTROL], ["job", JOB]]) {
    refusals[name] = {
      noToken: await ask("GET", path),
      noTokenUpgrade: await ask("GET", path, UPGRADE),
      wrongToken: await ask("GET", path, { ...UPGRADE, Authorization: `Bearer ${"x".repeat(48)}` }),
      otherScheme: await ask("GET", path, { ...UPGRADE, Authorization: `bearer ${TOKEN}` }),
      longer: await ask("GET", path, { ...UPGRADE, Authorization: `Bearer ${TOKEN}0` }),
      origin: await ask("GET", path, { ...UPGRADE, ...bearer, Origin: `http://127.0.0.1:${port}` }),
      head: await ask("HEAD", path, bearer),
      post: await ask("POST", path, bearer),
      options: await ask("OPTIONS", path, { ...bearer, Origin: "http://localhost:3030", "Access-Control-Request-Method": "GET" }),
      noUpgrade: await ask("GET", path, bearer),
      badVersion: await ask("GET", path, { ...bearer, ...UPGRADE, "Sec-WebSocket-Version": "12" }),
      noKey: await ask("GET", path, { ...bearer, ...UPGRADE, "Sec-WebSocket-Key": "" }),
      slash: await ask("GET", `${path}/`, bearer),
    };
  }
  out.refusals = refusals;
  out.offline = await run(args.search("ok"));
  out.badArguments = await run([...args.search("ok").slice(1)]);

  // --- this script as the worker
  const mine = {};
  let control = await dial(CONTROL);
  mine.accept = [control.status, control.accept];
  const hello = await control.next();
  mine.hello = shown(hello);
  let session = JSON.parse(hello.data).session;
  mine.second = (await dial(CONTROL)).refused;
  const attach = (id, s = session) => dial(`${JOB}?id=${id}`, { "X-Music-Worker-Session": s });
  // Starts the helper, takes its job and attaches to it.
  const job = async (argv) => {
    const p = start(argv);
    const f = await control.next();
    const { id } = JSON.parse(f.data);
    return { p, f, id, c: await attach(id) };
  };
  const finish = (j, code) => j.c.send(1, JSON.stringify(code === undefined ? { type: "result" } : { type: "result", code }));

  let j = await job(args.audio(URL1, 90));
  mine.jobFrame = shown(j.f);
  mine.replayed = (await attach(j.id)).refused;
  mine.noJob = (await attach("0".repeat(64))).refused;
  const block = Buffer.alloc(32768, "0123456789abcdef");
  for (let i = 0; i < 40; i++) j.c.send(2, block);
  await until("audio", () => j.p.size() === 40 * block.length);
  // The other slot, while this one plays; then both are taken.
  const m = await job(args.metadata(URL1));
  mine.metadataJob = shown(m.f);
  mine.busy = [await run(args.audio(URL1)), await run(args.search("x"))];
  m.c.send(2, "{\"id\":\"a"); m.c.send(2, ""); m.c.send(2, "bc\"}\n"); finish(m);
  mine.metadata = await m.p.end;
  // A message in three frames counts as one.
  j.c.send(2, "one", 0); j.c.send(0, "two", 0); j.c.send(0, "three");
  finish(j);
  mine.audio = await j.p.end;
  await j.c.closed();
  mine.audioFrames = j.c.frames.map(shown);

  const results = {};
  for (const [name, send] of Object.entries({
    refused: (c) => c.send(1, "{\"type\":\"result\",\"code\":\"bot_check\"}"),
    unknownCode: (c) => c.send(1, `{"type":"result","code":"${COOKIE}"}`),
    otherType: (c) => c.send(1, "{\"type\":\"job\"}"),
    notJson: (c) => c.send(1, COOKIE),
    longResult: (c) => c.send(1, `{"type":"result","code":"${"x".repeat(1024)}"}`),
    nothing: (c) => c.send(1, "{\"type\":\"result\"}"),
    closeFrame: (c) => c.send(8, Buffer.from([3, 232])),
    lost: (c) => c.socket.destroy(),
    unmasked: (c) => c.socket.write(Buffer.from([0x82, 1, 65])),
    fullFrame: (c) => { c.send(2, Buffer.alloc(65536)); c.send(1, "{\"type\":\"result\"}"); },
    pastFrame: (c) => c.send(2, Buffer.alloc(65537)),
    badOpcode: (c) => c.send(3, "x"),
  })) {
    results[name] = [];
    for (const started of [false, true]) {
      for (const argv of [args.audio(URL1), args.metadata(URL1)]) {
        const k = await job(argv);
        if (started) { k.c.send(2, "partial"); if (argv.includes("-f")) await until("a byte", () => k.p.size() > 0); }
        send(k.c);
        const r = await k.p.end;
        await k.c.closed();
        results[name].push([r.code, r.err, r.bytes, k.c.frames.map((f) => [f.op, f.data.toString("hex")])]);
      }
    }
  }
  mine.results = results;
  const big = [];
  for (const extra of [0, 1]) {
    const k = await job(args.metadata(URL1));
    for (let i = 0; i < 128; i++) k.c.send(2, block);
    if (extra) k.c.send(2, "x"); else finish(k);
    big.push(await k.p.end);
  }
  mine.metadataLimit = big;

  // The caller goes: the worker's socket ends and the slot is free.
  j = await job(args.audio(URL1));
  j.c.send(2, "x"); await until("a byte", () => j.p.size() === 1);
  j.p.kill(); await j.c.closed();
  j = await job(args.audio(URL1)); finish(j); await j.p.end;
  mine.afterAKilledCaller = true;

  // Nobody collects a job: ten seconds.
  const t0 = Date.now();
  const lone = start(args.search("lone"));
  const left = JSON.parse((await control.next()).data).id;
  mine.uncollected = await lone.end;
  raw("uncollected job, ms", Date.now() - t0);
  mine.uncollectedAfterTenSeconds = Date.now() - t0 >= 10000 && Date.now() - t0 < 12000;
  mine.collectedLate = (await attach(left)).refused;

  // The control connection is lost: a song goes on, an uncollected job not.
  j = await job(args.audio(URL1));
  j.c.send(2, "one"); await until("a byte", () => j.p.size() === 3);
  const waiting = start(args.search("waiting"));
  const waited = JSON.parse((await control.next()).data).id;
  const old = session;
  control.socket.destroy();
  mine.unclaimed = await waiting.end;
  await until("a free place", async () => { control = await dial(CONTROL); return !control.refused; });
  session = JSON.parse((await control.next()).data).session;
  mine.newSession = session !== old;
  mine.oldSession = (await attach(waited, old)).refused;
  j.c.send(2, "two"); finish(j);
  mine.songOverAReconnect = await j.p.end;

  // 15 s of silence: a keepalive on the job, a ping on control.
  j = await job(args.audio(URL1));
  control.pings.length = 0;
  mine.keepalive = shown(await j.c.next(20000));
  mine.ping = shown(await until("a ping", () => control.pings.shift() ?? null));
  finish(j); await j.p.end;
  // Any message ends the control session; one past 16 KiB with a close frame.
  control.send(1, "{}"); await control.closed();
  mine.controlMessage = control.frames.map(shown);
  await until("a free place", async () => { control = await dial(CONTROL); return !control.refused; });
  await control.next();
  control.send(1, Buffer.alloc(16385, 32)); await control.closed();
  mine.controlTooLong = control.frames.map((f) => [f.op, f.data.toString("hex")]);
  out.mine = mine;

  // --- the Go worker
  const wlog = [];
  const worker = spawn(join(dir, "music-worker.exe"), [], { env: { PATH, SystemRoot: process.env.SystemRoot, TEMP: tmp, TMP: tmp,
    HICHAT_MUSIC_WORKER_ENDPOINT: `http://127.0.0.1:${port}`, HICHAT_MUSIC_WORKER_TOKEN_FILE: join(dir, "token"),
    HICHAT_MUSIC_WORKER_COOKIES_FILE: join(dir, "cookies"), HICHAT_MUSIC_WORKER_YTDLP_PATH: join(dir, "worker-yt-dlp.exe") }, stdio: ["ignore", "pipe", "pipe"] });
  children.add(worker);
  for (const s of [worker.stdout, worker.stderr]) s.on("data", (d) => wlog.push(d.toString()));
  await until("the worker", async () => (await run(args.search("up"))).code === 0);
  const real = {};
  for (const text of ["ok <&> şarkı", "empty", "bot", "geo", "limit", "broken", "big"]) real[text] = await run(args.search(text));
  const alice = await ws.open("alice");
  await sleep(500);
  alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  await sleep(1200);
  real.http = await search("over http");
  real.httpRefused = await search("bot");
  worker.kill(); await until("the worker's end", () => worker.exitCode !== null || worker.signalCode !== null);
  await until("offline", async () => (await run(args.search("ok"))).err.endsWith(":network"));
  real.httpOffline = await search("ok");
  real.workerLog = [...new Set(wlog.join("").split(/\r?\n/).filter(Boolean).map((l) => l.replace(/^\S+ \S+ /, "").replace(/duration_ms=\d+/, "duration_ms=N")))].sort();
  out.real = real;

  // --- shutdown, with a song on
  await until("a free place", async () => { control = await dial(CONTROL); return !control.refused; });
  session = JSON.parse((await control.next()).data).session;
  j = await job(args.audio(URL1));
  j.c.send(2, "song"); await until("a byte", () => j.p.size() === 4);
  ws.closeAll();
  const server = h.proc(), gone = new Promise((r) => server.once("exit", r));
  server.stdin.write("c\n");
  await gone;
  await control.closed(); await j.c.closed();
  out.shutdown = { song: await j.p.end, directories: dirs().length, frames: [control.frames.map((f) => f.op), j.c.frames.map((f) => f.op)] };

  // --- startup
  const text = (from) => h.log().slice(from).split("\n");
  // The harness waits for a healthy server; one that ends is watched here.
  const failing = async (env) => {
    const from = h.log().length;
    h.restart(env).catch(() => {});
    await sleep(1500);
    await until("the server's end", () => h.proc()?.exitCode != null || h.proc()?.signalCode != null, 60000);
    return { ended: true, log: text(from).filter((l) => l.includes("music worker setup failed")).map((l) => l.trim().replace(/^.*? msg=/, "")), directories: dirs().length };
  };
  const startup = { short: await failing({ HICHAT_MUSIC_WORKER_TOKEN: "x".repeat(31) }), long: await failing({ HICHAT_MUSIC_WORKER_TOKEN: "x".repeat(513) }) };
  rmSync(join(bin, "hichat-media-exec.exe"));
  startup.noHelper = await failing({});
  startup.noHelperAndShort = await failing({ HICHAT_MUSIC_WORKER_TOKEN: "x" });
  await h.restart({ HICHAT_MUSIC_WORKER_TOKEN: "" });
  startup.off = { control: await ask("GET", CONTROL, bearer), job: await ask("GET", JOB, { ...bearer, ...UPGRADE }), directories: dirs().length };
  out.startup = startup;

  // --- logs
  const log = h.log();
  out.logged = [...log.matchAll(/level=(\S+) msg="((?:remote music|music worker|private music)[^"]*)"([^\r\n]*)/g)].map((x) => `${x[1]} ${x[2]}${x[3]}`).reduce((a, l) => ({ ...a, [l]: (a[l] ?? 0) + 1 }), {});
  out.access = [...new Set(h.accessLog(/music-worker/))];
  const stored = q("SELECT COALESCE(string_agg(message || metadata, ' '), '') FROM app_logs");
  out.secretsSeen = [TOKEN, COOKIE].map((s) => [log, stored, wlog.join(""), JSON.stringify(out)].some((t) => t.includes(s)));
  if (process.env.MUSIC_WORKER_KEEP_LOG) writeFileSync(process.env.MUSIC_WORKER_KEEP_LOG, log);
  h.done(out);
} catch (e) {
  console.error(e);
  console.error(JSON.stringify(out, null, 1));
  console.error(h.log().slice(-4000));
  process.exit(1);
}
