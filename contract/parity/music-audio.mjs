// The music bot's audio, end to end, against a real LiveKit server that
// runs on this machine: the bot joins the voice room, publishes its track
// and plays a queue while a listener (crates/server/tools/music-audio/
// subscriber.rs, on webrtc-rs) joins with the token and the E2EE key the
// server hands a client and records what a client sees.
//
// First the packets (`packets`, music-packets.mjs): every RTP packet the
// listener received, decrypted, is the Ogg page ffmpeg wrote, in order, run
// after run (P1, whose failure stops the script, once early in track A and
// once at the end); how many there were and that none came while paused
// (P2); sequence, timestamp, marker and header extensions (P3); the E2EE
// trailer (P4); the pace (P5) and the bitrate (P6). The numbers P1 to P7
// are those of the plan (parity-notes/music.md, "The packets").
//
// Covers: the bot participant and its track as the room reports them,
// E2EE with the room key (the listener holds the key only in the slot the
// server named, also after two key rotations), stereo separation, play,
// queue, pause, resume, seek, end-of-track advance, skip, repeat, a track
// that fails, stop, the last listener leaving, the position the state
// route reports against the position heard, the music frames a client
// receives, the stored rows, the application log records with their error
// texts, and the room's active speakers: the bot is never one (it sends no
// audio level), while the listener's own short tone is reported, so the
// room does report speakers.
//
// The figures that have a tolerance are checked here (`heardChecks`,
// `timing`): level, channel separation, the answer and leave times. The
// raw values go to stderr.
//
// Run once per server and diff the two outputs. Stdout is what must match;
// `knownDifferences` holds what does not, each listed in
// crates/server/parity-notes/music.md. Raw measurements (the timeline in
// 100 ms steps, levels, receiver statistics) go to stderr.
//
// Usage: node contract/parity/music-audio.mjs <server-exe> <port> [real-ffmpeg]
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and:
//   MUSIC_AUDIO_LIVEKIT_URL     ws://127.0.0.1:17880, a LiveKit server of your own
//   MUSIC_AUDIO_LIVEKIT_KEY / MUSIC_AUDIO_LIVEKIT_SECRET   its API key pair
//   MUSIC_AUDIO_TOOLS           the directory with yt-dlp.exe, ffmpeg.exe and
//                               music-subscriber.exe: the crate
//                               crates/server/tools/music-audio, built with
//                               `cargo build --release` there (default: its
//                               target/release)
//   MUSIC_AUDIO_FFMPEG_DIR      with "real-ffmpeg": the directory of a real ffmpeg,
//                               which the stand-in runs instead of encoding itself,
//                               so that its pages are logged too
//   MUSIC_AUDIO_PAGE_LOG        optional: a directory that keeps the page logs
//                               (emptied first)
//   MUSIC_AUDIO_KEEP_LINES      optional: a file that keeps the listener's lines
//   MUSIC_AUDIO_KEEP_LOG        optional: a file that keeps the server's log
//   MUSIC_AUDIO_CONTAINER       optional: a running Linux container of your own in
//                               which the server (<server-exe> is its path there),
//                               the tools and the listener run instead (harness.mjs,
//                               opts.container). It shares the LiveKit container's
//                               network, so MUSIC_AUDIO_LIVEKIT_URL is the same
//                               inside and outside. MUSIC_AUDIO_TOOLS is then the
//                               directory there with yt-dlp, ffmpeg, music-subscriber
//                               and an empty `deno`; the logs are written in its own
//                               /tmp and copied out
// yt-dlp is always the stand-in (the servers accept only YouTube URLs, and
// nothing here may fetch from the network). Both servers resolve
// www.youtube.com through the system resolver before a track plays (their
// URL guard); that lookup is the only thing that leaves this machine.
import { spawn, spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import dns from "node:dns/promises";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { open } from "./harness.mjs";
import { afterLeave, follow, headers, pacing, publications, readRuns, rounded } from "./music-packets.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, mode] = process.argv.slice(2);
const realFfmpeg = mode === "real-ffmpeg";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const root = fileURLToPath(new URL("../..", import.meta.url));
const LK = process.env.MUSIC_AUDIO_LIVEKIT_URL ?? "ws://127.0.0.1:17880";
const LK_KEY = process.env.MUSIC_AUDIO_LIVEKIT_KEY, LK_SECRET = process.env.MUSIC_AUDIO_LIVEKIT_SECRET;
if (!LK_KEY || !LK_SECRET) throw new Error("set MUSIC_AUDIO_LIVEKIT_KEY and MUSIC_AUDIO_LIVEKIT_SECRET");
if (!/^ws:\/\/(127\.0\.0\.1|localhost):/.test(LK)) throw new Error("MUSIC_AUDIO_LIVEKIT_URL must be a LiveKit on this machine");
const tools = process.env.MUSIC_AUDIO_TOOLS ?? join(root, "crates", "server", "tools", "music-audio", "target", "release");
const container = process.env.MUSIC_AUDIO_CONTAINER ?? null;
if (!container) for (const t of ["yt-dlp.exe", "ffmpeg.exe", "music-subscriber.exe"]) {
  if (!existsSync(join(tools, t))) throw new Error(`${join(tools, t)} is missing: build crates/server/tools/music-audio (crates/server/README.md) or set MUSIC_AUDIO_TOOLS`);
}
const raw = (name, v) => process.stderr.write(`${name}: ${typeof v === "string" ? v : JSON.stringify(v)}\n`);

// The URL guard of both servers needs the name to resolve.
try { await dns.lookup("www.youtube.com"); } catch { throw new Error("www.youtube.com does not resolve: the servers' URL guard would refuse every track"); }

// ---- the tools first on PATH
const bin = join(tmpdir(), `hichat-parity-music-audio-${process.pid}`);
rmSync(bin, { recursive: true, force: true });
mkdirSync(bin, { recursive: true });
process.on("exit", () => rmSync(bin, { recursive: true, force: true }));
if (!container) {
  copyFileSync(join(tools, "yt-dlp.exe"), join(bin, "yt-dlp.exe"));
  writeFileSync(join(bin, "deno.cmd"), "@exit /b 1\r\n");
  copyFileSync(join(tools, "ffmpeg.exe"), join(bin, "ffmpeg.exe"));
}
delete process.env.MUSIC_AUDIO_FFMPEG_REAL;
if (realFfmpeg) {
  const real = join(process.env.MUSIC_AUDIO_FFMPEG_DIR ?? "", "ffmpeg.exe");
  if (!process.env.MUSIC_AUDIO_FFMPEG_DIR || !existsSync(real)) throw new Error("set MUSIC_AUDIO_FFMPEG_DIR to the directory of ffmpeg.exe");
  process.env.MUSIC_AUDIO_FFMPEG_REAL = real;
}
const pageLog = process.env.MUSIC_AUDIO_PAGE_LOG ?? join(bin, "pages");
mkdirSync(pageLog, { recursive: true });
for (const f of readdirSync(pageLog)) if (f.endsWith(".pages")) rmSync(join(pageLog, f));
process.env.MUSIC_AUDIO_PAGE_LOG = pageLog;
process.env.PATH = `${bin};${process.env.PATH}`;
const argvLog = join(bin, "argv.log");
process.env.MUSIC_AUDIO_ARGV_LOG = argvLog;
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;

// The logs of a server in a container: a shared directory would do, but its
// writes are slow and two programs' lines in one file overwrite each other.
const INSIDE = "/tmp/music-audio";
const docker = (...args) => { const r = spawnSync("docker", args, { encoding: "utf8" }); if (r.status !== 0) throw new Error(`docker ${args[0]}: ${r.stderr}`); };
const fetchLogs = () => { if (container) { docker("cp", `${container}:${INSIDE}/pages/.`, pageLog); docker("cp", `${container}:${INSIDE}/argv.log`, argvLog); } };
if (container) docker("exec", container, "sh", "-c", `rm -rf ${INSIDE}; mkdir -p ${INSIDE}/pages; : > ${INSIDE}/argv.log`);
const h = await open(exe, port, container ? { container: { name: container, env: { PATH: `${tools}:/usr/local/bin:/usr/bin:/bin`,
  MUSIC_AUDIO_ARGV_LOG: `${INSIDE}/argv.log`, MUSIC_AUDIO_PAGE_LOG: `${INSIDE}/pages`, HICHAT_PUMP_LOG: process.env.HICHAT_PUMP_LOG ?? "" } } } : {});
const { q, call, anon, users, as } = h;
const ws = wsClients(h, port);

// ---- the LiveKit room service (Twirp, JSON)
const b64url = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const adminJwt = (room) => {
  const now = Math.floor(Date.now() / 1000);
  const body = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: LK_KEY, sub: "music-audio-test", nbf: now - 5, exp: now + 600, video: { roomAdmin: true, roomList: true, room } })}`;
  return `${body}.${createHmac("sha256", LK_SECRET).update(body).digest("base64url")}`;
};
const httpBase = LK.replace(/^ws/, "http");
const participants = async (room) => {
  const r = await fetch(`${httpBase}/twirp/livekit.RoomService/ListParticipants`, { method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${adminJwt(room)}` }, body: JSON.stringify({ room }) });
  if (!r.ok) return [];
  return (await r.json()).participants ?? [];
};
const botOf = (list) => list.find((p) => p.identity?.startsWith("__music_bot__:")) ?? null;
// The bot as the room reports it: every field a client can read, with the
// server-assigned ids and times reduced to their shape.
const botView = (p) => (p === null ? null : {
  identity: p.identity, name: p.name ?? "", metadata: p.metadata ?? "", attributes: p.attributes ?? {}, state: p.state ?? "JOINING",
  kind: p.kind ?? "STANDARD", kind_details: p.kind_details ?? [], is_publisher: p.is_publisher ?? false,
  permission: { can_subscribe: false, can_publish: false, can_publish_data: false, hidden: false, can_update_metadata: false, can_subscribe_metrics: false,
    can_publish_sources: [], recorder: false, agent: false, ...(p.permission ?? {}) },
  tracks: (p.tracks ?? []).map((t) => ({
    sid: /^TR_/.test(t.sid ?? "") ? "TR_*" : t.sid, type: t.type ?? "AUDIO", name: t.name ?? "", source: t.source ?? "UNKNOWN", muted: t.muted ?? false,
    mime_type: t.mime_type ?? "", stereo: t.stereo ?? false, disable_dtx: t.disable_dtx ?? false, disable_red: t.disable_red ?? false,
    encryption: t.encryption ?? "NONE", simulcast: t.simulcast ?? false, stream: t.stream ?? "", audio_features: [...(t.audio_features ?? [])].sort(),
    // The media section and the client's track id of each codec; its fmtp
    // is in no field of the room service (`received` has it).
    codecs: (t.codecs ?? []).map((c) => ({ mime_type: c.mime_type ?? "", mid: c.mid ?? "", cid: (c.cid ?? "").replace(/^TR_.+/, "TR_*"), sdp_cid: c.sdp_cid ?? "",
      layers: (c.layers ?? []).length })),
    mid: t.mid ?? "", layers: (t.layers ?? []).length, width: t.width ?? 0, height: t.height ?? 0,
    backup_codec_policy: t.backup_codec_policy ?? "PREFER_REGRESSION",
  })),
});

// ---- the listener
function listener(token, passphrase, index) {
  const args = [LK, token, passphrase, String(index)], stdio = ["pipe", "pipe", "inherit"];
  const child = container
    ? spawn("docker", ["exec", "-i", "-e", "MUSIC_AUDIO_LISTENER_RAW", container, `${tools}/music-subscriber`, ...args], { stdio })
    : spawn(join(tools, "music-subscriber.exe"), args, { stdio });
  const lines = [];
  let buf = "";
  child.stdout.on("data", (d) => {
    buf += d.toString("utf8");
    for (let i; (i = buf.indexOf("\n")) >= 0; buf = buf.slice(i + 1)) {
      const text = buf.slice(0, i).trim();
      if (text) lines.push({ ...JSON.parse(text), at: Date.now() });
    }
  });
  const api = {
    lines,
    send: (v) => child.stdin.write(`${JSON.stringify(v)}\n`),
    mark: (label) => api.send({ cmd: "mark", label }),
    audio: () => lines.filter((l) => l.ev === "audio"),
    last: () => { const a = api.audio(); return a[a.length - 1] ?? null; },
    // Waits until the last heard window satisfies `test`.
    async until(test, what, timeout = 20000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) {
        const l = api.last();
        if (l && test(l)) return l;
      }
      throw new Error(`listener: timed out waiting for ${what}`);
    },
    async event(test, what, timeout = 15000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) {
        const l = lines.find(test);
        if (l) return l;
      }
      throw new Error(`listener: no ${what}`);
    },
    // The track went quiet: a second of silence, or no audio at all.
    async quiet(what, timeout = 20000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(50)) {
        const a = api.audio();
        const tail = a.slice(-10);
        if (tail.length === 10 && tail.every(silent)) return;
        if (a.length && Date.now() - a[a.length - 1].at > 1000) return;
      }
      throw new Error(`listener: timed out waiting for ${what}`);
    },
    async stats(label) {
      api.send({ cmd: "stats", label });
      return api.event((l) => l.ev === "stats" && l.label === label, `stats ${label}`);
    },
    async quit() { if (child.exitCode !== null) return; try { api.send({ cmd: "quit" }); } catch {} await sleep(500); child.kill(); },
  };
  return api;
}
const tones = (l) => (l.l_hz === null && l.r_hz === null ? null : `${l.l_hz}/${l.r_hz}`);
const silent = (l) => l.l_db < -60 && l.r_db < -60;
// Runs of windows that carry the same track without a jump in position.
// Position slots are 100 ms and a window can straddle two, so neighbours
// may differ by 0, 1 or 2 slots.
const segments = (audio) => {
  const out = [];
  for (const l of audio) {
    const kind = silent(l) ? "silence" : tones(l) ?? "noise";
    const cur = out[out.length - 1];
    const joins = cur && cur.kind === kind && (kind === "silence" || (l.pos !== null && cur.to !== null && l.pos - cur.to >= 0 && l.pos - cur.to <= 2));
    if (joins) { cur.to = l.pos; cur.end = l.t; cur.windows++; if (kind !== "silence") { cur.seps.push(Math.min(l.l_sep ?? 99, l.r_sep ?? 99)); cur.level.push(l.l_db, l.r_db); } }
    else out.push({ kind, from: l.pos, to: l.pos, start: l.t, end: l.t, windows: 1, seps: [Math.min(l.l_sep ?? 99, l.r_sep ?? 99)], level: kind === "silence" ? [] : [l.l_db, l.r_db] });
  }
  // The least channel separation and the level of a run, without its
  // first and last two windows: where a track starts, pauses or ends the
  // receiver fades and stretches what it has, and a window holds little
  // of the signal.
  for (const s of out) {
    const inner = s.seps.length > 6 ? s.seps.slice(2, -2) : s.seps;
    s.sep = Math.min(...inner);
    if (s.seps.length > 6) s.level = s.level.slice(4, -4);
    delete s.seps;
  }
  return out;
};
const near = (v, want, tol) => v !== null && Math.abs(v - want) <= tol;
const mean = (a) => (a.length ? a.reduce((x, y) => x + y, 0) / a.length : null);

// ---- the packets against ffmpeg's pages
const heardPackets = () => publications(ear.lines);
const samePages = (what) => {
  fetchLogs();
  const pubs = heardPackets(), runs = readRuns(pageLog);
  const f = follow(pubs, runs);
  if (f.problem) {
    raw("ffmpeg runs, pages", runs.map((x) => x.audio.length));
    raw("packets followed", f.played.map(({ packets, ...c }) => c));
    throw new Error(`P1 (${what}): ${f.problem}`);
  }
  return { ...f, pubs, runs };
};

// ---- summaries
const maskTimes = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`);
// elapsed_seconds as the second it is nearest to (the scenario keeps it
// away from the half seconds); the exact values go to stderr.
const elapsed = [];
const view = (v) => JSON.parse(maskTimes(anon(JSON.stringify(v, (k, x) => {
  if (k === "elapsed_seconds" && typeof x === "number") { elapsed.push(x); return Math.round(x); }
  if (k === "token" && typeof x === "string") return "JWT";
  if ((k === "e2ee_passphrase" || k === "passphrase" || k === "e2ee_key_context" || k === "key_context") && typeof x === "string") return `${x.length} chars`;
  return x;
}))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : view(r.json.data))];
const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));
const M = (rest, ch = "v1") => `/api/servers/s1/channels/${ch}/music/${rest}`;
const url = (id) => `https://www.youtube.com/watch?v=${id}`;

// What the stand-in yt-dlp produces: a tone of amplitude 0.35 and the
// position tone of 0.15 in each channel, -11.4 dBFS together.
const SOURCE_DB = -11.4;
const out = { knownDifferences: {}, timing: {} };
let ear = null;
try {
  await h.register(["alice", "bob"]);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, CONNECT = 64, SPEAK = 128;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("alice")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ('s1','${id("alice")}',1),('s1','${id("bob")}',1)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | (1 << 11) | CONNECT | SPEAK},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','owner1','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
  const ROOM = "s1:v1";

  const c = {};
  for (const u of ["alice", "bob"]) { c[u] = await ws.open(u); await sleep(500); }
  // The music frames alice's client received since the last step, with
  // elapsed_seconds reduced as in `view`.
  const frames = async (wait = 500) => {
    await sleep(wait);
    return c.alice.take().filter((f) => typeof f.op === "string" && f.op.startsWith("music_")).map((f) => view({ op: f.op, d: f.d }));
  };
  c.alice.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  c.bob.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  await sleep(1200);
  const key = async () => {
    const r = await send("POST", "/api/servers/s1/voice/token", { channel_id: "v1" }, "alice");
    if (r.status !== 200) throw new Error(`voice token: ${r.status} ${r.text}`);
    return r.json.data;
  };
  const k0 = await key();
  out.key0 = { index: k0.e2ee_key_index, epoch: k0.e2ee_key_epoch };
  ear = listener(k0.token, k0.e2ee_passphrase, k0.e2ee_key_index);
  const me = (await ear.event((l) => l.ev === "connected", "connection")).identity;
  // The listener speaks for a moment, before any music: the room must
  // report it as an active speaker, or the check that the bot never is one
  // would pass on a room that reports nobody.
  ear.send({ cmd: "speak", ms: 1500 });
  await ear.event((l) => l.ev === "spoke" || l.ev === "speak_failed", "the listener's tone", 10000);
  await sleep(1000);
  c.alice.take();

  // ---- track A plays; B and a failing track are queued behind it
  const A = "t12L044R088", B = "t08L066R132", F = "fail0000001", C = "t06L044R132", D = "t20L066R088", E = "t20L044R088";
  const tPlay = Date.now();
  out.playA = sum(await send("POST", M("play"), { url: url(A) }, "alice"));
  const tPlayed = Date.now();
  raw("play A answered after ms", tPlayed - tPlay);
  await ear.until((l) => tones(l) === "440/880", "track A");
  const tHeard = Date.now();
  raw("first audio after the play answer, ms", tHeard - tPlayed);
  // The join is part of the first Play; the first frame follows when the
  // publishing transport is up (about 1 s later with Go, 0.2 s with Rust:
  // parity-notes/music.md).
  out.timing.firstPlayAnswersWithinTwoSeconds = tPlayed - tPlay < 2000;
  out.timing.firstAudioWithinTwoSecondsOfTheAnswer = tHeard - tPlayed < 2000;
  const joined = await participants(ROOM);
  raw("bot as ListParticipants returns it", botOf(joined));
  out.bot = botView(botOf(joined));
  out.roomIdentities = joined.map((p) => (p.identity.startsWith("__music_bot__") ? p.identity : anon(p.identity))).sort();
  out.heardBot = ear.lines.filter((l) => ["participant", "track_published", "track_subscribed"].includes(l.ev) && l.identity.startsWith("__music_bot__"))
    // is_encrypted of the participant event depends on whether the track
    // was already known when it was read; track_subscribed carries it too.
    .map(({ t, at, ...rest }) => (rest.ev === "participant" ? { ...rest, is_encrypted: undefined } : rest));
  out.playAFrames = await frames(200);
  // The steps below are timed so that every elapsed_seconds a frame
  // carries is a few hundred milliseconds away from a half second.
  await ear.until((l) => l.pos >= 8, "0.8 s of track A");
  // P1 on what came so far: nothing below means anything if it fails.
  if (samePages("the first second").played.length !== 1) throw new Error("P1: no packet of track A");
  out.playB = sum(await send("POST", M("play"), { url: url(B) }, "bob"));
  out.playF = sum(await send("POST", M("play"), { url: url(F) }, "bob"));
  out.queuedFrames = await frames(300);

  // ---- pause at 3 s, resume after 2 s
  await ear.until((l) => l.pos >= 30, "3 s of track A");
  ear.mark("pause");
  out.pause = sum(await send("POST", M("pause"), undefined, "alice"));
  ear.mark("paused");
  await sleep(1000);
  out.statePaused = sum(await send("GET", M("state"), undefined, "alice"));
  await sleep(1000);
  out.pauseFrames = await frames(0);
  ear.mark("resume");
  out.resume = sum(await send("POST", M("resume"), undefined, "alice"));
  ear.mark("resumed");
  out.resumeFrames = await frames(600);

  // ---- the position the state route reports against the position heard
  await ear.until((l) => l.pos >= 44, "4.4 s of track A");
  const heardAt = ear.last();
  const st = await send("GET", M("state"), undefined, "alice");
  const lag = st.json.data.elapsed_seconds - heardAt.pos / 10;
  raw("state elapsed minus heard position, s", lag.toFixed(3));
  out.positionReported = { startedAt: maskTimes(JSON.stringify(st.json.data.started_at ?? null)), withinHalfSecondOfHeard: Math.abs(lag) < 0.5 };

  // ---- seek to 9 s: the track plays from there to its end, then B starts
  await ear.until((l) => l.pos >= 50, "5 s of track A");
  ear.mark("seek");
  out.seek = sum(await send("POST", M("seek"), { seconds: 9 }, "alice"));
  out.seekFrames = await frames(1200);
  // Seek broadcasts after it lets the session go, and the play loop takes
  // the session to set the position (prepareSeekReplay): whichever runs
  // first decides whether Seek's own frame shows the old position (with
  // started_at) or the target. Go gives either (seen on v1.9.12), so that
  // frame's position is not compared; the replay's frame after it is.
  const own = out.seekFrames[0]?.d?.state;
  if (own) {
    raw("seek's own frame: elapsed, started_at", [own.elapsed_seconds, own.started_at ?? null]);
    delete own.started_at;
    own.elapsed_seconds = "old position or the target";
  }
  await ear.until((l) => tones(l) === "660/1320", "track B");
  out.advanceFrames = await frames(700);
  out.repeat = sum(await send("PUT", M("repeat"), { mode: "all" }, "alice"));
  out.repeatFrames = await frames(300);

  // ---- skip B at 2 s: the failing track is next, then the queue is empty
  await ear.until((l) => tones(l) === "660/1320" && l.pos >= 20, "2 s of track B");
  ear.mark("skip");
  out.skip = sum(await send("POST", M("skip"), undefined, "alice"));
  out.skipAndFailFrames = await frames(2500);
  out.stateDrained = sum(await send("GET", M("state"), undefined, "alice"));
  out.botStaysIdle = botView(botOf(await participants(ROOM))) !== null;

  // ---- the room key rotates (bob is removed): the bot follows it
  const rotate = async (clear) => {
    c.alice.send({ op: "voice_disconnect_user", d: { target_user_id: id("bob") } });
    for (let i = 0; i < 100; i++) {
      await sleep(30);
      const k = await key();
      if (k.e2ee_key_index !== clear) {
        ear.send({ cmd: "key", passphrase: k.e2ee_passphrase, index: k.e2ee_key_index, clear: [clear] });
        ear.mark(`cleared ${clear}`);
        return { index: k.e2ee_key_index, epoch: k.e2ee_key_epoch };
      }
    }
    throw new Error("the room key did not rotate");
  };
  out.key1 = await rotate(0);
  await sleep(300);
  c.alice.take();
  out.playC = sum(await send("POST", M("play"), { url: url(C) }, "alice"));
  await ear.until((l) => tones(l) === "440/1320", "track C");
  // A second rotation while the track plays.
  c.bob.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  await ear.until((l) => tones(l) === "440/1320" && l.pos >= 20, "2 s of track C");
  ear.mark("rotate");
  out.key2 = await rotate(1);
  // Repeat is "all": C ends and starts again.
  await ear.until((l) => tones(l) === "440/1320" && l.pos >= 50, "5 s of track C");
  await ear.until((l) => tones(l) === "440/1320" && l.pos <= 3, "track C repeating");
  await ear.until((l) => tones(l) === "440/1320" && l.pos >= 7 && l.pos <= 20, "0.7 s of track C again");
  out.rotationAndRepeatFrames = await frames(0);
  out.repeatOff = sum(await send("PUT", M("repeat"), { mode: "off" }, "alice"));

  // ---- D is queued, C is skipped, D plays; stop while it plays: the bot
  // leaves the room
  out.playD = sum(await send("POST", M("play"), { url: url(D) }, "alice"));
  out.queuedDFrames = await frames(300);
  out.skipToD = sum(await send("POST", M("skip"), undefined, "alice"));
  await ear.until((l) => tones(l) === "660/880" && l.pos >= 20, "2 s of track D");
  out.skipToDFrames = await frames(0);
  // The receiver's counters for the one publication that carried A to D.
  const carried = await ear.stats("before stop").catch(() => null);
  raw("receiver stats before stop", carried);
  out.received = carried?.inbound?.length === 1
    ? { packetsLost: carried.inbound[0].packets_lost, codec: carried.codecs.map((x) => `${x.mime_type} ${x.channels}ch ${x.fmtp}`) }
    : null;
  ear.mark("stop");
  const tStop = Date.now();
  out.stop = sum(await send("POST", M("stop"), undefined, "alice"));
  const tStopped = Date.now();
  let goneAfterStop = null;
  for (let i = 0; i < 100 && goneAfterStop === null; i++) { if (botOf(await participants(ROOM)) === null) goneAfterStop = Date.now() - tStopped; else await sleep(20); }
  // Stop does not wait for anything but the bot's Leave being written.
  out.timing.stopAnswersWithinHalfASecond = tStopped - tStop < 500;
  out.timing.botGoneWhenStopAnswers = goneAfterStop !== null && goneAfterStop < 250;
  raw("stop answered after ms", tStopped - tStop);
  raw("bot gone from the room after the stop answer, ms", goneAfterStop);
  const left = await ear.event((l) => l.ev === "participant_left" && l.identity.startsWith("__music_bot__") && l.t > 0, "bot leaving");
  out.heardBotLeave = ear.lines.filter((l) => ["track_unpublished", "track_unsubscribed", "participant_left"].includes(l.ev) && l.identity?.startsWith("__music_bot__"))
    .map((l) => l.ev).sort();
  raw("bot left (listener clock) ms", left.t);
  out.stopFrames = await frames(700);
  out.stateStopped = sum(await send("GET", M("state"), undefined, "alice"));

  // ---- the last listener leaves while E plays
  out.playE = sum(await send("POST", M("play"), { url: url(E) }, "alice"));
  await ear.until((l) => tones(l) === "440/880" && l.pos >= 20 && l.t > left.t, "2 s of track E");
  out.botBack = botView(botOf(await participants(ROOM))) !== null;
  out.statePlayingE = sum(await send("GET", M("state"), undefined, "bob"));
  const stats = await ear.stats("end").catch(() => null);
  ear.mark("leave");
  const tLeave = Date.now();
  c.alice.send({ op: "voice_leave", d: {} });
  let goneAfter = null;
  for (let i = 0; i < 100 && goneAfter === null; i++) { await sleep(50); if (botOf(await participants(ROOM)) === null) goneAfter = Date.now() - tLeave; }
  raw("bot gone after the last listener left, ms", goneAfter);
  out.timing.botLeavesWithLastListener = goneAfter !== null && goneAfter < 1000;
  await sleep(800);
  out.stateAfterLeave = sum(await send("GET", M("state"), undefined, "bob"));

  // ---- the packets. The listener ends first: what it could not decrypt
  // is written then. (The bot is gone, so is its audio.)
  await ear.quit();
  const { played: got, pubs, runs } = samePages("the whole run");
  // What was played, in order, and whether the scenario cut it. The bot
  // joins for A and again for E, and the listener's subscription follows
  // the first packets: only those two runs may be joined late.
  const RUNS = [["A until the seek", "cut", "joined"], ["A from 9 s", "whole"], ["B until the skip", "cut"], ["C", "whole"],
    ["C again until the skip", "cut"], ["D until the stop", "cut"], ["E until the listener left", "cut", "joined"]];
  const bytes = (packets) => packets.reduce((a, p) => a + p.plain_len, 0);
  out.packets = {
    everyPacketIsItsPage: got.map((g, i) => {
      const [name, end, start] = RUNS[i] ?? [`run ${i}`, "whole"];
      return { run: name, publication: g.pub, fromTheFirstPage: start === "joined" ? "not asked" : g.start === 0,
        ...(end === "whole" ? { toTheLastPage: g.left === 0, packets: g.packets.length, payloadBytes: bytes(g.packets), otherPages: runs[g.run].other } : {}) };
    }),
    ...headers(pubs),
  };
  out.packets.e2ee.everyKidIsItsEpoch = [out.key0, out.key1, out.key2].every((k) => k.index === k.epoch % 256)
    && JSON.stringify(out.packets.e2ee.kids) === JSON.stringify([out.key0, out.key1, out.key2].map((k) => k.index));
  // P4 at the rotations, packet by packet in the order they were sent: the
  // new key's index stays once it is there, and no packet arrives under a
  // key whose slot the listener has cleared. (40 ms: two packets that were
  // on their way when the server changed the key.) That every packet of the
  // rotated run decrypts, and that none is missing, is P1 above.
  const cleared = Object.fromEntries(ear.lines.filter((l) => l.ev === "mark" && l.label.startsWith("cleared ")).map((l) => [l.label.slice(8), l.at_us]));
  const sent = pubs.flat().filter((p) => p.kid !== undefined);
  const late = sent.filter((p) => p.at_us > (cleared[p.kid] ?? Infinity) + 40000);
  const used = (kid) => sent.filter((p) => p.kid === kid).map((p) => p.at_us / 1000);
  out.packets.e2ee.underAClearedKey = late.length;
  out.packets.e2ee.keySlotsCleared = Object.keys(cleared).length;
  raw("at the second rotation, ms from the listener's new key: last packet under the old, first under the new",
    [used(out.key1.index).at(-1), used(out.key2.index)[0]].map((t) => (t - cleared[out.key1.index] / 1000).toFixed(1)));
  raw("packets under each key", [out.key0, out.key1, out.key2].map((k) => used(k.index).length));
  raw("packets after the last listener left, with their key index", afterLeave(ear.lines).map((l) => l.kid));
  raw("packets per run", got.map(({ packets, ...g }, i) => ({ run: RUNS[i]?.[0], ...g, packets: packets.length, bytesPerSecond: Math.round(bytes(packets) / packets.length * 50) })));
  // The first publication's times around the pause. A packet sent before
  // Pause was answered may still be under way for a moment.
  // The marks have the listener's clock, as the packets have.
  const times = Object.fromEntries(ear.lines.filter((l) => l.ev === "mark").map((l) => [l.label, l.at_us / 1000]));
  const at = pubs[0].map((p) => p.at_us / 1000);
  const whilePaused = at.filter((t) => t > times.paused + 40 && t < times.resume);
  const lastBefore = at.filter((t) => t < times.resume).at(-1), firstAfter = at.find((t) => t >= times.resume);
  raw("last packet after the pause answer, first after the resume answer, ms", [lastBefore - times.paused, firstAfter - times.resumed].map((x) => x.toFixed(1)));
  const pace = got.map((g) => pacing(g.packets, [times.resume * 1000]));
  raw("pace per run, ms", pace.map((p, i) => ({ run: RUNS[i]?.[0], ...rounded(p) })));
  const overall = pace.reduce((a, p) => ({ n: a.n + p.n, sum: a.sum + p.mean * p.n }), { n: 0, sum: 0 });
  raw("mean gap over all runs, ms", (overall.sum / overall.n).toFixed(3));
  out.packets.pace = {
    nonePaused: whilePaused.length === 0,
    firstWithin40msOfTheResumeAnswer: firstAfter - times.resumed <= 40,
    // A run can be 60 packets short, and one stall of the machine then
    // moves its own mean by more than half a millisecond.
    meanIs20ms: near(overall.sum / overall.n, 20, 0.5) && pace.every((p) => near(p.mean, 20, 1)),
    // Six is what the schedule itself can give (a packet that is late by
    // less than one, then five on time); one more is the network's jitter.
    atMostSevenIn100ms: pace.every((p) => p.burst <= 7),
  };

  // ---- what was heard
  const audio = ear.audio().filter((l) => l.identity.startsWith("__music_bot__"));
  const segs = segments(audio);
  raw("segments", segs.filter((s) => s.kind !== "silence" || s.windows >= 2).map((s) => ({ ...s, level: mean(s.level)?.toFixed(1) ?? null, start: Math.round(s.start / 100) * 100, end: Math.round(s.end / 100) * 100 })));
  raw("marks", ear.lines.filter((l) => l.ev === "mark" || l.ev === "key_set" || l.ev === "e2ee").map((l) => ({ ...l, t: Math.round(l.t / 100) * 100 })));
  raw("elapsed_seconds seen", elapsed);
  if (stats) raw("receiver stats", stats);
  // A listener's decoder may conceal for a moment after packets stop (a
  // skip, a stop, the end of a track): it repeats the last sound, fading,
  // so the position does not move and the level is far below the track's.
  // That is not audio the bot sent. A run of such windows is left out;
  // audio that stops in the middle of a track still splits what was heard.
  const fade = (s) => s.from === s.to && mean(s.level) !== null && mean(s.level) < SOURCE_DB - 10;
  raw("concealment after the sender stopped", segs.filter((s) => s.kind !== "silence" && s.windows >= 3 && fade(s)).map((s) => ({ kind: s.kind, at: s.from, windows: s.windows, level: mean(s.level).toFixed(1) })));
  const played = segs.filter((s) => s.kind !== "silence" && s.windows >= 3 && !fade(s));
  const span = (s) => ({ track: s.kind, fromSecond: Math.round(s.from / 10), toSecond: Math.round((s.to + 1) / 10) });
  // The listener learns a rotated key by asking the server, a moment
  // after the bot started to use it: the frames in between cannot be
  // decrypted (the listener reports MissingKey for the bot), and in some
  // runs the listener then loses a window or two, so track
  // C is heard in two runs with 0.1 to 0.3 s between them. That is the
  // listener's doing, so the two runs count as one span, only there: the
  // same track, a cut within a second of a MissingKey for the bot, and at
  // most 0.3 s of the track skipped. Any other cut stays a gap.
  const missingKey = ear.lines.filter((l) => l.ev === "e2ee" && l.identity.startsWith("__music_bot__") && l.state !== "Ok").map((l) => l.t);
  const spans = [];
  for (const s of played) {
    const p = spans[spans.length - 1];
    const atRotation = p && p.kind === s.kind && missingKey.some((t) => t >= p.end - 1000 && t <= s.start)
      && s.start - p.end < 600 && s.from - p.to >= -3 && s.from - p.to <= 3;
    if (atRotation) { raw("cut at the key rotation, ms", s.start - p.end); p.to = s.to; p.end = s.end; }
    else spans.push({ kind: s.kind, from: s.from, to: s.to, start: s.start, end: s.end });
  }
  // In order: A 0-3, A 3-5 (after the pause), A 9-12 (after the seek),
  // B 0-2, C 0-6, C again from 0 (repeat), D 0-2, E 0-2.
  // The repeat of C is heard until the skip to D reaches the listener:
  // how long that is depends on how fast the Play of D and the skip are
  // answered (1.2 to 1.5 s measured, up to 1.9 s on a busy machine, on
  // either server), not on the audio. Its end is checked against 0.8 to
  // 2.6 s, not rounded.
  out.heard = spans.map((s, i) => {
    const repeat = s.kind === "440/1320" && s.from <= 3 && spans.slice(0, i).some((p) => p.kind === "440/1320");
    if (!repeat) return span(s);
    raw("repeat of C heard until, s", (s.to + 1) / 10);
    return { track: s.kind, fromSecond: Math.round(s.from / 10), heardUntilTheSkip: s.to >= 7 && s.to <= 25 };
  });
  out.heardChecks = {
    // Each channel carries its own tone, the other's at least 30 dB lower.
    everyTrackInStereo: played.every((s) => s.sep >= 30),
    // No gain anywhere in the chain: every track within 1 dB of what the
    // source holds, and the median window within 0.5 dB (so the two
    // servers are within 1 dB of each other).
    everyTrackWithinOneDbOfTheSource: played.every((s) => near(mean(s.level), SOURCE_DB, 1.0)),
    medianLevelWithinHalfADbOfTheSource: (() => {
      const all = played.flatMap((s) => s.level).sort((a, b) => a - b);
      raw("median level, dBFS", all[all.length >> 1]);
      return near(all[all.length >> 1] ?? null, SOURCE_DB, 0.5);
    })(),
    noOtherSound: segs.every((s) => s.kind !== "noise" || s.windows < 3),
    pauseSilenceTwoSeconds: (() => {
      const a = played.filter((s) => s.kind === "440/880");
      return a.length >= 2 && near((a[1].start - a[0].end) / 1000, 2.0, 0.5);
    })(),
    resumeContinuesWhereItPaused: (() => {
      const a = played.filter((s) => s.kind === "440/880");
      // Within 200 ms: a position is heard to 100 ms, and the receiver
      // stretches the last packets into the pause.
      return a.length >= 2 && Math.abs(a[1].from - a[0].to) <= 2;
    })(),
    seekLandsOnNineSeconds: played.some((s) => s.kind === "440/880" && near(s.from, 90, 2) && near(s.to, 119, 2)),
  };
  const levels = Object.fromEntries([...new Set(played.map((s) => s.kind))].map((k) => [k, mean(played.filter((s) => s.kind === k).flatMap((s) => s.level))]));
  raw("level per track, dBFS", levels);
  raw("least channel separation per segment, dB", played.map((s) => [s.kind, s.sep]));

  // ---- who the room reported as speaking, over the whole run
  const spoke = new Set(ear.lines.filter((l) => l.ev === "speakers").flatMap((l) => l.identities));
  raw("speaker updates", ear.lines.filter((l) => l.ev === "speakers").map((l) => ({ t: Math.round(l.t), identities: l.identities })));
  out.activeSpeakers = {
    listenerReportedWhileItSpoke: spoke.has(me),
    botEverReported: [...spoke].some((i) => i.startsWith("__music_bot__")),
    others: [...spoke].filter((i) => i !== me && !i.startsWith("__music_bot__")).length,
  };

  // ---- what is stored, and what the tools were asked
  out.rows = {
    sessions: view(q(`SELECT channel_id, revision, repeat_mode, queue_json FROM music_sessions ORDER BY channel_id`).split("\n")),
    heads: view(q(`SELECT channel_id, revision FROM music_control_heads ORDER BY channel_id`).split("\n")),
  };
  await sleep(1500);
  const logWhere = `message LIKE '%music%' OR message LIKE '%playTrack%' OR message LIKE '%pumpOgg%' OR message LIKE '%connectBotToRoom%' OR metadata LIKE '%musicbot%'`;
  raw("app log records", q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE ${logWhere} ORDER BY id`).split("\n").filter(Boolean));
  // Each record with its reason and its error text (`error` or `err`),
  // one line each; a process id in a text is masked.
  const logs = q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata::json->>'reason','') || '|' || COALESCE(metadata::json->>'video_id','')
      || '|' || replace(replace(COALESCE(metadata::json->>'error', metadata::json->>'err', ''), E'\\n', ' '), E'\\r', '') FROM app_logs
    WHERE ${logWhere} ORDER BY id`).split("\n").filter(Boolean);
  out.appLogs = logs.map((l) => anon(l).replace(/\bpid \d+/g, "pid N")).sort();
  fetchLogs();
  const argv = existsSync(argvLog) ? readFileSync(argvLog, "utf8").trim().split("\n").map((l) => JSON.parse(l)) : [];
  const version = (a) => a.length === 2 && /^--?version$/.test(a[1]);
  out.ytDlpCalls = argv.filter((a) => a[0] === "yt-dlp" && !version(a)).map((a) => a.slice(1).join(" "));
  out.ffmpegRuns = argv.filter((a) => a[0] === "ffmpeg" && !version(a)).length;
  // Both servers ask ffmpeg for Ogg/Opus with one command line and forward
  // its packets as they are.
  out.ffmpegCall = [...new Set(argv.filter((a) => a[0] === "ffmpeg" && !version(a)).map((a) => a.slice(1).join(" ")))];
  // Go runs both tools once at startup for their version; Rust looks them
  // up on PATH.
  out.knownDifferences.versionChecksAtStartup = argv.filter(version).map((a) => a.join(" "));
} catch (e) {
  out.failed = String(e?.stack ?? e);
  if (ear) raw("listener stats", await ear.stats("failed").catch(() => null));
  if (ear) raw("listener events", ear.lines.filter((l) => l.ev !== "audio" && l.ev !== "stats"));
  if (ear) raw("listener heard", segments(ear.audio()).map((x) => ({ ...x, level: mean(x.level)?.toFixed(1) ?? null })));
  if (ear) raw("listener sample", ear.audio().filter((l) => !silent(l)).slice(20, 23));
  raw("server log tail", h.log().split("\n").slice(-60).join("\n"));
} finally {
  if (ear) await ear.quit();
  ws.closeAll();
}
if (process.env.MUSIC_AUDIO_KEEP_LINES && ear) writeFileSync(process.env.MUSIC_AUDIO_KEEP_LINES, ear.lines.map((l) => `${JSON.stringify(l)}\n`).join(""));
if (process.env.MUSIC_AUDIO_KEEP_LOG) writeFileSync(process.env.MUSIC_AUDIO_KEEP_LOG, h.log());
h.done(out);
