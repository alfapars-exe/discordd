// The graceful stop while music plays (main.go step 19: StopAll before
// everything else), against a real LiveKit server on this machine: a
// console event on Windows, SIGTERM and SIGINT on Linux.
//
//   one      one bot in the middle of a song, two more queued, a client in
//            the voice channel: the client's frames until its socket ends,
//            the bot's Leave, the two tools, the exit code, the log lines of
//            the stop, the saved queue, and the same bot after the next start
//   joining  the stop comes while a bot waits for LiveKit's join answer. It
//            ends when LiveKit gives the bot up, after 60 s
//   extracting  the stop comes while a Play waits for yt-dlp's metadata
//   paused   the same as `one`, with the song paused
//   two      two bots with four songs each, repeat off and repeat all.
//            StopAll ends every song at once and then stops one bot after the
//            other, so the second bot's play loop runs on for the length of
//            the first one's stop. How far it gets is a race in both servers
//            (stderr has every round). The output says whether each outcome
//            is one of main.go's: a bot stopped in time keeps its queue; in
//            another the interrupted song has failed (one error frame), it is
//            gone from the saved queue once the next one was taken, and the
//            songs after it end at once and count as played, so that
//            `repeat all` queues them again.
//
// Whether the interrupted song's failure is logged is the same race with a
// single bot, so those records go to stderr, as does the order of the log
// lines (the Rust server writes them from two threads) and `bot
// disconnected`, a goroutine's line that Go's exit can overtake. On Windows the tools get the
// console event themselves and the launcher's job ends what is left.
//
// The bots reach LiveKit's signalling through signal-proxy.mjs, whose log
// gives the time of their Leave.
//
// Run once per server and diff the two outputs. Times go to stderr.
// Usage: node contract/parity/music-shutdown.mjs <server-exe> <port> <proxy port> [scenario...]
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and
// MUSIC_AUDIO_LIVEKIT_URL, _KEY, _SECRET and MUSIC_AUDIO_TOOLS as
// music-failures.mjs (rtc.stun_servers must be local). Optional:
//   MUSIC_SHUTDOWN_ROUNDS    rounds of each half of `two` (6)
//   MUSIC_AUDIO_CONTAINER    the server is a Linux program in this container
//                            (harness.mjs); MUSIC_PROXY_CONTROL is then the
//                            control address of a proxy that already runs
//                            (http://127.0.0.1:<port>) and
//                            MUSIC_PROXY_SIGNAL its address for the server
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";
import { localIceOnly } from "./livekit-local.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, proxyPort, ...only] = process.argv.slice(2);
const wanted = (s) => only.length === 0 || only.includes(s);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const here = fileURLToPath(new URL(".", import.meta.url));
const { MUSIC_AUDIO_LIVEKIT_URL: LK, MUSIC_AUDIO_LIVEKIT_KEY: LK_KEY, MUSIC_AUDIO_LIVEKIT_SECRET: LK_SECRET } = process.env;
if (!LK_KEY || !LK_SECRET || !/^ws:\/\/(127\.0\.0\.1|localhost):/.test(LK ?? "")) throw new Error("set MUSIC_AUDIO_LIVEKIT_URL (on this machine), _KEY and _SECRET");
await localIceOnly(LK, LK_KEY, LK_SECRET);
const tools = process.env.MUSIC_AUDIO_TOOLS ?? join(here, "..", "..", "crates", "server", "tools", "music-audio", "target", "release");
const container = process.env.MUSIC_AUDIO_CONTAINER ?? null;
const raw = (name, v) => process.stderr.write(`${name}: ${typeof v === "string" ? v : JSON.stringify(v)}\n`);

const control = container ? process.env.MUSIC_PROXY_CONTROL : `http://127.0.0.1:${Number(proxyPort) + 1}`;
const signalling = container ? process.env.MUSIC_PROXY_SIGNAL : `ws://127.0.0.1:${proxyPort}`;
const ctl = async (path, body = {}) => (await fetch(`${control}/${path}`, { method: "POST", body: JSON.stringify(body) })).json();
if (!container) {
  const bin = join(tmpdir(), `hichat-parity-music-shutdown-${process.pid}`);
  mkdirSync(bin, { recursive: true });
  process.on("exit", () => { try { rmSync(bin, { recursive: true, force: true }); } catch {} });
  for (const t of ["yt-dlp.exe", "ffmpeg.exe"]) copyFileSync(join(tools, t), join(bin, t));
  writeFileSync(join(bin, "deno.cmd"), "@exit /b 1\r\n");
  process.env.PATH = `${bin};${process.env.PATH}`;
  const proxy = spawn(process.execPath, [join(here, "signal-proxy.mjs"), proxyPort, String(Number(proxyPort) + 1), new URL(LK).port], { stdio: ["ignore", "pipe", "inherit"] });
  process.on("exit", () => proxy.kill());
  await new Promise((ok, no) => { proxy.stdout.once("data", ok); proxy.once("exit", () => no(new Error("the proxy ended"))); });
}
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;

const h = await open(exe, port, container ? { container: { name: container, env: { PATH: `${tools}:/usr/local/bin:/usr/bin:/bin`, TRUSTED_PROXIES: "172.16.0.0/12" } } } : { wrap: ctrlrun() });
const { q, call, anon, users, as } = h;
const ws = wsClients(h, port);
const inside = (cmd) => spawnSync("docker", ["exec", container, "sh", "-c", cmd], { encoding: "utf8" });

// ---- views
const maskTimes = (s) => s.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, "TS");
const mask = (s) => maskTimes(anon(s));
const track = (t) => (t ? t.video_id : null);
const brief = (f) => {
  if (f.op !== "music_bot_state") return JSON.parse(mask(JSON.stringify(f, (k, v) => (k === "seq" ? undefined : v))));
  const s = f.d.state;
  if (!s) return ["state", null];
  return ["state", s.is_active ? "active" : "gone", track(s.current_track ?? null), (s.queue ?? []).map(track), s.is_paused ? "paused" : "", `revision ${s.revision}`].join(" ");
};
const saved = () => Object.fromEntries(q(`SELECT channel_id || '|' || repeat_mode || '|' || revision || '|' || queue_json FROM music_sessions ORDER BY channel_id`).split("\n").filter(Boolean)
  .map((l) => { const [channel, repeat, revision, ...json] = l.split("|"); return [channel, { repeat, revision: Number(revision), queue: JSON.parse(json.join("|")).map(track) }]; }));
const alive = (pids) => {
  if (!pids.length) return [];
  if (container) return pids.filter((p) => inside(`test -d /proc/${p} && ! grep -q '^State:.Z' /proc/${p}/status`).status === 0);
  return pids.filter((p) => { try { process.kill(Number(p), 0); return true; } catch { return false; } });
};
const pidsIn = (text) => [...text.matchAll(/pipeline started.*?ytdlp_pid=(\d+) ffmpeg_pid=(\d+)/g)].flatMap((m) => [m[1], m[2]]);

// The metadata runs of the video whose extraction does not end (yt-dlp.rs).
const SLOW = "slow0000000";
const extractions = () => (container ? inside(`grep -l "[s]${SLOW.slice(1)}" /proc/[0-9]*/cmdline 2>/dev/null`).stdout.match(/\d+/g)
  : spawnSync("powershell", ["-NoProfile", "-Command", `(Get-CimInstance Win32_Process -Filter "Name='yt-dlp.exe'" | Where-Object CommandLine -like '*${SLOW}*').ProcessId`], { encoding: "utf8" }).stdout.match(/\d+/g)) ?? [];

let started = 0; // where the log of the current start begins
const EVENTS = container ? ["TERM", "INT"] : ["break", "c"];
// Raises the event and follows the stop to the process's end.
const stopWith = async (event, clients, more = []) => {
  const mark = h.log().length, proc = h.proc();
  const seen = Object.fromEntries(Object.entries(clients).map(([n]) => [n, { frames: [], closedAt: null }]));
  // On Windows the launcher's job ends whatever outlives the server, so the
  // tools are watched while it still runs.
  const pids = container ? [] : [...pidsIn(h.log().slice(started)), ...more], gone = {};
  const t0 = Date.now();
  const exited = new Promise((r) => (proc.exitCode !== null ? r({ code: proc.exitCode, at: t0 }) : proc.once("exit", (code) => r({ code, at: Date.now() }))));
  let over = false;
  const watch = (async () => {
    while (!over) {
      for (const p of pids) if (!(p in gone) && !alive([p]).length) gone[p] = Date.now() - t0;
      for (const [n, c] of Object.entries(clients)) {
        for (const f of c.take()) if (f.op?.startsWith("music_")) seen[n].frames.push({ at: Date.now() - t0, f: brief(f) });
        if (seen[n].closedAt === null && (c.closed || c.socket.destroyed)) seen[n].closedAt = Date.now() - t0;
      }
      await sleep(2);
    }
  })();
  if (container) inside(`kill -${event} $(cat /tmp/server.pid)`); else proc.stdin.write(`${event}\n`);
  const end = await Promise.race([exited, sleep(90000).then(() => ({ code: "still running after 90 s", at: Date.now() }))]);
  const { log } = await ctl("log");
  const left = container ? alive([...pidsIn(h.log().slice(started)), ...more]) : pids.filter((p) => !(p in gone));
  const toolsGone = Math.max(0, ...Object.values(gone));
  await sleep(300);
  over = true;
  await watch;
  const leaves = log.filter((e) => e.dir === "out" && e.name === "leave").map((e) => ({ at: e.t - t0, conn: e.conn, reason: e.reason }));
  const lines = h.log().slice(mark).split(/\r?\n/).filter((l) => /music|shutting down|stopped gracefully/i.test(l) && !/http request/.test(l));
  return { exit: end.code, ms: end.at - t0, leaves, left, toolsGone, seen, lines };
};
// The stop's log lines about music, by what they say.
const said = (lines) => lines.map((l) => /(shutting down|stopped gracefully|stopping active bots for shutdown|bot stopped|bot disconnected|music playback failed|playTrack failed|playTrack: [a-z ]+|persist [a-z ]+)/.exec(l)?.[1]).filter(Boolean);

const send = (method, channel, rest, body, u) => call(method, `/api/servers/s1/channels/${channel}/music/${rest}`, body === undefined ? undefined : JSON.stringify(body), as(u));
const until = async (test, what, timeout = 20000) => {
  for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) { const r = await test(); if (r) return r; }
  throw new Error(`no ${what}`);
};
const out = {};
let clients = {};
// Every user queues at most four songs a minute: a fresh pair for each start.
const USERS = Array.from({ length: 60 }, (_, i) => `u${String(i).padStart(2, "0")}`);
let turn = 0;
const start = async (channels) => {
  started = h.log().length;
  await h.restart({ LIVEKIT_URL: signalling, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  await ctl("clear");
  clients = {};
  for (const channel of channels) {
    const u = USERS[turn++ % USERS.length];
    const c = await ws.open(u);
    c.user = u;
    c.send({ op: "voice_join", d: { channel_id: channel, is_muted: false, is_deafened: false } });
    clients[channel] = c;
  }
  await sleep(700);
  for (const c of Object.values(clients)) c.take();
};
const play = async (channel, ids) => {
  const u = clients[channel].user;
  for (const id of ids) {
    const r = await send("POST", channel, "play", { url: `https://www.youtube.com/watch?v=${id}` }, u);
    if (r.status !== 200) throw new Error(`play ${id}: ${r.status} ${r.text}`);
  }
};
// The song counts: its first packet has gone.
const playing = (channel) => until(async () => (await send("GET", channel, "state", undefined, clients[channel].user)).json?.data?.elapsed_seconds > 0.5, `song in ${channel}`);

try {
  await h.register(USERS);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: signalling, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("u00")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${USERS.map((u) => `('s1','${id(u)}',1)`)}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11) | 64 | 128},1,0,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ${USERS.map((u) => `('${id(u)}','every','s1')`)}`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','One','voice',0,${T}),('v2','s1','Two','voice',1,${T})`);
  const clean = () => q(`DELETE FROM music_sessions; DELETE FROM app_logs`);

  const SONGS = ["t30L044R088", "t30L066R088", "t30L088R132"];
  const single = async (event, before = async () => {}) => {
    clean();
    await start(["v1"]);
    await play("v1", SONGS);
    await playing("v1");
    await before();
    await sleep(500);
    clients.v1.take();
    const r = await stopWith(event, clients);
    const { frames, closedAt } = r.seen.v1, last = frames[frames.length - 1];
    const rows = saved();
    const logged = q(`SELECT level || '|' || message FROM app_logs WHERE message ILIKE '%music%' OR message ILIKE '%playTrack%' ORDER BY message`);
    raw(`${event}: the failure's records`, logged);
    raw(`${event}: ms`, { exit: r.ms, leave: r.leaves, toolsGone: r.toolsGone, frames, closedAt, log: r.lines });
    await start(["v1"]);
    const again = (await send("GET", "v1", "state", undefined, clients.v1.user)).json?.data;
    return { exit: r.exit, within: r.ms < 3000 ? "3 s" : `${Math.round(r.ms / 1000)} s`, leaves: r.leaves.map((l) => l.reason), toolsLeft: r.left.length, said: said(r.lines).filter((l) => !["playTrack failed", "music playback failed", "bot disconnected"].includes(l)).sort(),
      frames: frames.map((f) => f.f), leaveBeforeTheSocketEnds: r.leaves[0]?.at <= closedAt, lastFrameBeforeTheSocketEnds: last?.at <= closedAt,
      saved: rows, afterTheStart: again && brief({ op: "music_bot_state", d: { state: again } }) };
  };
  for (const event of EVENTS) if (wanted("one")) out[`one ${event}`] = await single(event);
  if (wanted("paused")) out.paused = await single(EVENTS[0], async () => { await send("POST", "v1", "pause", undefined, clients.v1.user); });

  if (wanted("joining")) {
    clean();
    await start(["v1"]);
    await ctl("set", { rules: [{ dir: "in", field: 1, action: "hold" }] });
    const answer = play("v1", SONGS.slice(0, 1)).then(() => "200", (e) => /: (\d+ .*)/.exec(String(e))?.[1] ?? "no answer");
    await until(async () => (await ctl("log")).log.some((e) => e.name === "join"), "join");
    const r = await stopWith(EVENTS[0], clients);
    raw("joining: ms", { exit: r.ms, leave: r.leaves, frames: r.seen.v1.frames, log: r.lines });
    await ctl("set", {});
    out.joining = { exit: r.exit, within: r.ms < 3000 ? "3 s" : `about ${Math.round(r.ms / 10000) * 10} s`, answer: mask(await Promise.race([answer, sleep(1000).then(() => "no answer")])), frames: r.seen.v1.frames.map((f) => f.f), saved: saved(), toolsLeft: r.left.length };
  }

  if (wanted("extracting")) {
    clean();
    await start(["v1"]);
    const answer = play("v1", [SLOW]).then(() => "200", (e) => /: (\d+ .*)/.exec(String(e))?.[1] ?? "no answer");
    const pids = await until(async () => { const p = extractions(); return p.length && p; }, "extraction");
    const r = await stopWith(EVENTS[0], clients, pids);
    raw("extracting: ms", { exit: r.ms, toolsGone: r.toolsGone, leave: r.leaves, frames: r.seen.v1.frames, log: r.lines });
    out.extracting = { exit: r.exit, within: r.ms < 3000 ? "3 s" : `${Math.round(r.ms / 1000)} s`, answer: mask(await Promise.race([answer, sleep(1000).then(() => "no answer")])), frames: r.seen.v1.frames.map((f) => f.f), saved: saved(), toolsLeft: container ? r.left.length : "not compared" };
  }

  if (wanted("two")) {
    const rounds = Number(process.env.MUSIC_SHUTDOWN_ROUNDS ?? 6);
    out.two = {};
    for (const repeat of ["off", "all"]) {
      const outcomes = { first: new Map(), second: new Map() }, ends = new Set();
      const note = (m, v) => { const k = JSON.stringify(v); m.set(k, (m.get(k) ?? 0) + 1); };
      for (let i = 0; i < rounds; i++) {
        clean();
        await start(["v1", "v2"]);
        for (const c of ["v1", "v2"]) {
          await play(c, [...SONGS, "t30L044R132"]);
          await playing(c);
          if (repeat === "all") { const r = await send("PUT", c, "repeat", { mode: "all" }, clients[c].user); if (r.status !== 200) throw new Error(`repeat: ${r.status} ${r.text}`); }
        }
        await sleep(400);
        // Which connection is whose: the order of the dials.
        const conns = (await ctl("log")).log.filter((e) => e.name === "dial").map((e) => e.conn);
        const before = Object.fromEntries(["v1", "v2"].map((c) => [c, saved()[c]]));
        for (const c of Object.values(clients)) c.take();
        const r = await stopWith(EVENTS[0], clients);
        const rows = saved();
        const order = r.leaves.map((l) => ["v1", "v2"][conns.indexOf(l.conn)]);
        raw(`two, repeat ${repeat}, round ${i}`, { ms: r.ms, leaves: r.leaves, toolsGone: r.toolsGone, order, rows, frames: Object.fromEntries(Object.entries(r.seen).map(([c, s]) => [c, s.frames])), log: said(r.lines) });
        ends.add(JSON.stringify({ exit: r.exit, within: r.ms < 5000 ? "5 s" : `${Math.round(r.ms / 1000)} s`, leaves: r.leaves.map((l) => l.reason), toolsLeft: container ? r.left.length : "not compared" }));
        raw("tools seen to end before the server: not", r.left.length);
        order.forEach((c, n) => note(n ? outcomes.second : outcomes.first, {
          queue: rows[c]?.queue ?? null, revisions: rows[c] ? rows[c].revision - before[c].revision : null,
          errors: r.seen[c].frames.filter((f) => f.f.op === "music_bot_error").map((f) => f.f.d.reason) }));
      }
      const ALL = [...SONGS, "t30L044R132"], same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
      const lawful = ({ queue, revisions, errors }) => {
        if (errors.length === 0) return same(queue, ALL) && revisions === 0;
        // The failed song is gone once the next one was taken; those played
        // since are at the end again with `repeat all`.
        return same(errors, ["unknown"]) && [0, 1, 2, 3, 4].some((k) => same(queue, repeat === "off" || k === 0 ? ALL.slice(k) : [...ALL.slice(k), ...ALL.slice(1, k)]));
      };
      const judge = (m) => { const bad = [...m.keys()].map((k) => JSON.parse(k)).filter((o) => !lawful(o)); return bad.length ? bad : "as main.go"; };
      for (const n of ["first", "second"]) raw(`two, repeat ${repeat}, ${n} stopped`, [...outcomes[n]].map(([k, v]) => `${v} x ${k}`));
      out.two[repeat] = { ends: [...ends].map((e) => JSON.parse(e)), first: judge(outcomes.first), second: judge(outcomes.second) };
    }
  }
} catch (e) {
  out.failed = String(e?.stack ?? e);
  raw("server log tail", h.log().split("\n").slice(-40).join("\n"));
} finally {
  ws.closeAll();
}
h.done(out);
