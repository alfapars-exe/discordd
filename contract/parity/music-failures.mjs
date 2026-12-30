// The music bot's failure paths, end to end, against a real LiveKit server
// that runs on this machine. Every step is one failure; what it gives is
// the HTTP answer, the music frames a client receives, the application log
// records with all their metadata, and what the bot asked LiveKit for.
//
// Groups (all by default):
//   tools    yt-dlp and ffmpeg break in the middle of a song, and ffmpeg
//            writes broken Ogg (crates/server/tools/music-audio/broken.rs);
//            the largest packet that is sent and one byte more; three
//            failures in a row; the 45 s without audio
//   connect  the bot's connect fails at each step that can be reached from
//            outside: the instance lookup, the credentials, a server that
//            accepts and is silent, access lost during the join or during
//            the publication, a room closed between the two and during the
//            second, a publication that is never confirmed
//   room     LiveKit mutes the bot's track; a mute flag that differs, both
//            ways; the bot's right to publish is taken away while it plays
//   recovery the connection breaks while a song plays: the signal socket is
//            cut, LiveKit's Leave with each action, a Leave while the bot
//            resumes, no dial answered, a refreshed token, the media cut for
//            3, 8 and 40 s, LiveKit paused for 21 s. The packets are followed
//            along ffmpeg's pages (music-packets.mjs)
//   cycles   thirty of these in one process, with its threads, handles and
//            memory
// (A refused port, a wrong secret and media ports that cannot be reached:
// music-join.mjs.)
//
// The bot reaches LiveKit through signal-proxy.mjs, which this script
// starts: it logs the signal messages and holds or drops some of them. The
// media passes there too when MUSIC_AUDIO_LIVEKIT_UDP names LiveKit's port
// (groups recovery and cycles need it).
//
// Run once per server and diff the two outputs. Times go to stderr; the
// output says only whether they are in the range named there.
//
// Usage: node contract/parity/music-failures.mjs <server-exe> <port> <proxy port> [group...]
// The proxy takes <proxy port> and the two after it. Needs
// HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and:
//   MUSIC_AUDIO_LIVEKIT_URL, _KEY, _SECRET, MUSIC_AUDIO_TOOLS   as music-audio.mjs;
//                               the LiveKit has room.enable_remote_unmute and a local
//                               rtc.stun_servers set (livekit-local.mjs)
//   MUSIC_FAILURES_ONLY         optional: only the tracks whose id starts so, or
//                               "three": only the three failures in a row; in recovery,
//                               names of steps with commas
//   MUSIC_AUDIO_LIVEKIT_UDP     <address>:<port>, LiveKit's rtc.node_ip and
//                               rtc.udp_port (five digits); the address as
//                               signal-proxy.mjs says
//   MUSIC_FAILURES_LIVEKIT_CONTAINER   optional: LiveKit's container, to pause it
//   MUSIC_AUDIO_KEEP_LOG        optional: a file that keeps the server's log
//   MUSIC_AUDIO_CONTAINER       optional, as music-audio.mjs: exit codes 5 to 9 of
//                               the tools are then signals. The group tools needs
//                               nothing else; for the others signal-proxy.mjs runs
//                               in that network already (SIGNAL_PROXY_BIND=0.0.0.0),
//                               with its control address in MUSIC_PROXY_CONTROL
//                               (http://127.0.0.1:<port>), and <proxy port> is its
//                               port in there
import { spawn, spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import { copyFileSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { open } from "./harness.mjs";
import { localIceOnly } from "./livekit-local.mjs";
import { listen } from "./music-listener.mjs";
import { follow, headers, publications, readRuns } from "./music-packets.mjs";
import { bytes, number } from "./signal-proxy.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, proxyPort, ...groups] = process.argv.slice(2);
const wanted = (g) => groups.length === 0 || groups.includes(g);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const here = fileURLToPath(new URL(".", import.meta.url));
const LK = process.env.MUSIC_AUDIO_LIVEKIT_URL;
const LK_KEY = process.env.MUSIC_AUDIO_LIVEKIT_KEY, LK_SECRET = process.env.MUSIC_AUDIO_LIVEKIT_SECRET;
if (!LK_KEY || !LK_SECRET) throw new Error("set MUSIC_AUDIO_LIVEKIT_KEY and MUSIC_AUDIO_LIVEKIT_SECRET");
if (!/^ws:\/\/(127\.0\.0\.1|localhost):/.test(LK ?? "")) throw new Error("MUSIC_AUDIO_LIVEKIT_URL must be a LiveKit on this machine");
await localIceOnly(LK, LK_KEY, LK_SECRET);
const LK_UDP = /^(.+):(\d{5})$/.exec(process.env.MUSIC_AUDIO_LIVEKIT_UDP ?? "");
const tools = process.env.MUSIC_AUDIO_TOOLS ?? join(here, "..", "..", "crates", "server", "tools", "music-audio", "target", "release");
const container = process.env.MUSIC_AUDIO_CONTAINER ?? null;
const control = container ? process.env.MUSIC_PROXY_CONTROL ?? null : `http://127.0.0.1:${Number(proxyPort) + 1}`;
if (!control && (groups.length !== 1 || groups[0] !== "tools")) throw new Error("in a container without MUSIC_PROXY_CONTROL only the group tools runs");
const raw = (name, v) => process.stderr.write(`${name}: ${typeof v === "string" ? v : JSON.stringify(v)}\n`);

const bin = join(tmpdir(), `hichat-parity-music-failures-${process.pid}`);
rmSync(bin, { recursive: true, force: true });
mkdirSync(join(bin, "pages"), { recursive: true });
process.on("exit", () => { try { rmSync(bin, { recursive: true, force: true }); } catch {} });
if (!container) {
  for (const t of ["yt-dlp.exe", "ffmpeg.exe"]) copyFileSync(join(tools, t), join(bin, t));
  writeFileSync(join(bin, "deno.cmd"), "@exit /b 1\r\n");
}
process.env.PATH = `${bin};${process.env.PATH}`;
// In a container the tools write their pages there; `ownPages` fetches them.
const PAGES = "/tmp/music-failures-pages";
const docker = (...args) => { const d = spawnSync("docker", args, { encoding: "utf8" }); if (d.status !== 0) throw new Error(`docker ${args[0]}: ${d.stderr}`); return d.stdout; };
const ownPages = () => { if (container) docker("cp", `${container}:${PAGES}/.`, join(bin, "pages")); return join(bin, "pages"); };
if (container) docker("exec", container, "sh", "-c", `rm -rf ${PAGES}; mkdir -p ${PAGES}`);
process.env.MUSIC_AUDIO_PAGE_LOG = container ? PAGES : join(bin, "pages");
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;
delete process.env.MUSIC_AUDIO_FFMPEG_REAL;

// ---- the proxy
let proxy = null;
const PROXY = `ws://127.0.0.1:${proxyPort}`;
const ctl = async (path, body = {}) => (await (await fetch(`${control}/${path}`, { method: "POST", body: JSON.stringify(body) })).json());
if (!container) {
  proxy = spawn(process.execPath, [join(here, "signal-proxy.mjs"), proxyPort, String(Number(proxyPort) + 1), new URL(LK).port, ...(LK_UDP ? [LK_UDP[2], String(Number(proxyPort) + 2), LK_UDP[1]] : [])], { stdio: ["ignore", "pipe", "inherit"] });
  process.on("exit", () => proxy.kill());
  await new Promise((ok, no) => { proxy.stdout.once("data", ok); proxy.once("exit", () => no(new Error("the proxy ended"))); });
}
// What the bot asked for, in order: offers with their audio section, mutes,
// leaves; its answers and candidates are left out.
// The first offer leaves 20 ms after the subscriber's answer, and the
// track's request at about that time: before it, after it, or so early that
// one offer has both the data channels and the track. Rust does that now and
// then at a first join, Go was seen to do it only after a full reconnect (the
// group recovery compares that offer: the same media sections and mids). So the offer without audio next to the request is left out here.
const firstOffer = (list) => { const i = list.indexOf("add_track"); return i < 0 ? list : list.filter((x, n) => x !== "offer" || Math.abs(n - i) !== 1); };
const asked = (log) => firstOffer(log.filter((e) => (e.dir === "out" && ["offer", "add_track", "mute", "leave"].includes(e.name)) || e.name === "dial")
  .map((e) => {
    if (e.name === "offer") return e.audio ? `offer ${e.audio.direction} msid=${e.audio.msid} ssrc=${e.audio.ssrc}` : "offer";
    if (e.name === "mute") return `mute ${e.muted}`;
    if (e.name === "leave") return `leave reason=${e.reason}`;
    return e.name;
  }));

// In a container the script's requests come from the bridge's address, whose
// X-Forwarded-For (one for each registration) the server must accept.
const h = await open(exe, port, container ? { container: { name: container, env: { PATH: `${tools}:/usr/local/bin:/usr/bin:/bin`, TRUSTED_PROXIES: "172.16.0.0/12", MUSIC_AUDIO_PAGE_LOG: PAGES } } } : {});
const { q, call, anon, users, as } = h;
const ws = wsClients(h, port);

// ---- LiveKit's room service, not through the proxy
const b64url = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const room = async (method, body) => {
  const now = Math.floor(Date.now() / 1000);
  const claims = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: LK_KEY, sub: "music-failures-test", nbf: now - 5, exp: now + 600, video: { roomAdmin: true, roomList: true, roomCreate: true, room: "s1:v1" } })}`;
  const r = await fetch(`${LK.replace(/^ws/, "http")}/twirp/livekit.RoomService/${method}`, { method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${claims}.${createHmac("sha256", LK_SECRET).update(claims).digest("base64url")}` }, body: JSON.stringify({ room: "s1:v1", ...body }) });
  return { status: r.status, json: await r.json().catch(() => null) };
};
const bot = async () => ((await room("ListParticipants", {})).json?.participants ?? []).find((p) => p.identity?.startsWith("__music_bot__:")) ?? null;
const botView = (p) => (p === null ? null : { state: p.state ?? "JOINING", canPublish: p.permission?.can_publish ?? false, tracks: (p.tracks ?? []).map((t) => ({ name: t.name, muted: t.muted ?? false })) });

// ---- summaries
const maskTimes = (s) => s.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, "TS");
const mask = (s) => maskTimes(anon(s)).replace(/eyJ[\w-]+\.eyJ[\w-]+\.[\w-]+/g, "JWT").replace(/(127\.0\.0\.1:)(\d{5})(->)/g, "$1PORT$3").replaceAll(`127.0.0.1:${proxyPort}`, "127.0.0.1:LK").replace(/("duration_ms":")\d+/g, "$1N");
const view = (v) => JSON.parse(mask(JSON.stringify(v, (k, x) => (k === "elapsed_seconds" && typeof x === "number" ? Math.round(x) : x))));
const sum = (r) => [r.status, mask(r.json?.error ?? ""), r.json?.code ?? null, r.json?.data === undefined ? null : r.json.data?.added_tracks ? r.json.data.added_tracks.map(track) : brief({ op: "music_bot_state", d: { state: view(r.json.data) } })];
const send = (method, rest, body, u) => call(method, `/api/servers/s1/channels/v1/music/${rest}`, body === undefined ? undefined : JSON.stringify(body), as(u));
const between = (name, ms, lo, hi) => { raw(`${name}, ms`, ms); return ms >= lo && ms <= hi ? `${lo} to ${hi} ms` : `${ms} ms`; };

const NAMES = ["alice", "ben", "cem", "dan", "eve", "fay", "gus", "hal", "ida", "jon", "kay", "leo"];
const out = {};
let alice = null, frames = [], turn = 1;
// Play is limited to 5 a minute for each user: they take turns.
const next = () => NAMES[1 + turn++ % (NAMES.length - 1)];
const play = (id, u = next()) => send("POST", "play", { url: `https://www.youtube.com/watch?v=${id}` }, u);
const take = () => { frames.push(...alice.take().filter((f) => typeof f.op === "string" && f.op.startsWith("music_")).map((f) => ({ ...f, at: Date.now() }))); return frames; };
const waitFor = async (test, what, timeout = 30000) => {
  for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) { const f = take().find(test); if (f) return f; }
  throw new Error(`no ${what}; frames: ${JSON.stringify(frames)}`);
};
const state = (f) => (f.op === "music_bot_state" ? f.d.state : null);
const starts = (f) => Boolean(state(f)?.current_track);
const idle = (f) => state(f) !== null && !state(f).current_track && !(state(f).queue ?? []).length;
// A state frame in one line; music-audio.mjs compares its whole shape.
const track = (t) => (t ? t.video_id : null);
const brief = (f) => {
  const s = state(f);
  if (!s) return f;
  return ["state", s.is_active ? "active" : "gone", track(s.current_track ?? null), (s.queue ?? []).map(track), s.started_at ? "started" : "waiting", s.is_paused ? "paused" : "", `${Math.round(s.elapsed_seconds)} s`, `revision ${s.revision}`].join(" ");
};
const logged = new Set();
// Records are written in batches: `failed` tracks' records are waited for.
const recorded = async (failed) => {
  for (const end = Date.now() + 15000; Date.now() < end; await sleep(200)) {
    const n = q(`SELECT count(*) FROM app_logs WHERE message = 'music playback failed'`);
    if (Number(n) >= failed) return sleep(200);
  }
  throw new Error("the failure's records did not come");
};
let failures = 0;
const logs = () => {
  const rows = q(`SELECT id || '|' || occurrence_count || '|' || level || '|' || category || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE id::text > '' ORDER BY created_at, id`).split("\n").filter(Boolean);
  // By id: one batch's records can sort before those already taken.
  const fresh = rows.filter((r) => !logged.has(r.slice(0, r.indexOf("|"))));
  for (const r of fresh) logged.add(r.slice(0, r.indexOf("|")));
  // Equal records of one batch are one row with their number: whether two
  // fall into one batch is chance.
  return fresh.flatMap((r) => { const [, n, ...rest] = r.split("|"); return Array(Number(n)).fill(mask(rest.join("|"))); }).filter((r) => /music|playTrack|connectBotToRoom|LiveKit|livekit/i.test(r)).sort();
};
// One step: `act` runs, then the frames, the records and the requests that
// came of it.
const step = async (name, act, settle = 700) => {
  take(); frames = [];
  if (control) await ctl("clear");
  const r = await act();
  await sleep(settle);
  const seen = take(), f = seen.map(({ op, d }) => brief(view({ op, d })));
  raw(`${name}: frames, ms after the first`, seen.map((x) => x.at - seen[0].at));
  failures += f.filter((x) => x.op === "music_bot_error" && !x.d.fatal).length;
  await recorded(failures);
  const s = { ...r, frames: f, logs: logs() };
  if (control) { const { log } = await ctl("log"); s.asked = asked(log); raw(`${name}: signal`, log.filter((e) => e.name !== "trickle").map((e) => `${e.t - log[0].t} ${e.dir ?? ""} ${e.name}${e.hold ? " (held)" : ""}${e.drop ? " (dropped)" : ""}${e.injected ? " (injected)" : ""}`)); }
  out[name] = s;
};
const stop = async () => { await send("POST", "stop", undefined, "alice"); await sleep(700); logs(); };

try {
  await h.register(NAMES);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: control ? PROXY : LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  anon(lk1); // its label must not depend on which of two records comes first
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("alice")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${NAMES.map((u) => `('s1','${id(u)}',1)`)}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11) | 64 | 128},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','owner1','s1'),${NAMES.map((u) => `('${id(u)}','every','s1')`)}`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
  for (const u of NAMES) {
    const c = await ws.open(u);
    if (u === "alice") alice = c;
    await sleep(300);
    c.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
  }
  await sleep(1200);
  alice.take();
  logs();

  if (wanted("tools")) {
    // [video id, seconds until the frame that ends it, from Play's answer]
    const TRACKS = [
      // ffmpeg: nothing written; the first page; the first two.
      ["xfc00000000", 0], ["xfc00100000", 0], ["xfh00000000", 0], ["xfh00100000", 0],
      // The first page broken: checksum, signature, version, type; cut in
      // the header, after it, after the segment table, in the payload.
      ["xfk00000000", 0], ["xfs00000000", 0], ["xfv00000000", 0], ["xfg00000000", 0], ["xfi00000000", 0], ["xfa00000000", 0], ["xft00000000", 0], ["xfp00000000", 0],
      // The same after two seconds.
      ["xfk02000000", 2], ["xfs02000000", 2], ["xfv02000000", 2], ["xfg02000000", 2], ["xfi02000000", 2], ["xfa02000000", 2], ["xft02000000", 2], ["xfp02000000", 2],
      ["xfi02100000", 2],
      // A bad page, and ffmpeg plays on: it blocks on the pipe nobody reads
      // and is killed after the 3 s of grace.
      ["xfr02000000", 5],
      // The largest packet, and one byte more.
      ["xfl01000000", 1], ["xfx01000000", 1],
      // ffmpeg's exit codes in the middle, crashes and signals, much stderr.
      ["xfc02000000", 2], ["xfc02100000", 2], ["xfc02300000", 2], ["xfc02400000", 2], ["xfc02500000", 2], ["xfc02600000", 2], ["xfc02700000", 2], ["xfc02800000", 2], ["xfc02900000", 2],
      ["xfz02000000", 2],
      // yt-dlp's, at once and after two seconds.
      ["xyc00000000", 0], ["xyc00100000", 0], ["xyc00500000", 0],
      ["xyc02000000", 2], ["xyc02100000", 2], ["xyc02300000", 2], ["xyc02400000", 2], ["xyc02500000", 2], ["xyc02600000", 2], ["xyc02700000", 2], ["xyc02800000", 2], ["xyc02900000", 2],
      ...Array.from({ length: 10 }, (_, n) => [`xye02${n}00000`, 2]),
      ["xyz02000000", 2],
      // No audio, both tools alive: the watchdog.
      ["xfw02000000", 47], ["xyw02000000", 47],
    ].filter(([t]) => !process.env.MUSIC_FAILURES_ONLY || t.startsWith(process.env.MUSIC_FAILURES_ONLY));
    for (const [track, seconds] of TRACKS) {
      await sleep(100);
      await step(track, async () => {
        const answer = sum(await play(track));
        const started = await waitFor(starts, "start");
        const end = await waitFor((f) => f.at >= started.at && idle(f), "end", 70000);
        // The first song of a bot also waits for the publisher.
        const ms = end.at - started.at;
        const first = take().find((f) => f.at >= started.at && state(f)?.started_at);
        if (first) raw(`${track}: first packet after, ms`, first.at - started.at);
        return { answer, endedAfter: seconds > 40 ? between(track, ms, 46000, 55000) : between(track, ms, seconds * 1000 - 100, seconds * 1000 + (container && /^x.c..5/.test(track) ? 9500 : 4500)) };
      }, 400);
    }
    if (["three", "", undefined].includes(process.env.MUSIC_FAILURES_ONLY)) {
      // One that plays, long enough for all to be queued meanwhile, then
      // four that do not: the bot gives up at the third and leaves the fourth.
      await step("threeInARow", async () => {
        const answers = [];
        for (const t of ["t06L044R088", "xfc00100000", "xye00000000", "xfk00000000", "t02L066R088"]) answers.push(sum(await play(t)));
        await waitFor((f) => f.op === "music_bot_error" && f.d.fatal, "giving up");
        // Its last records are in the next batch.
        await sleep(6000);
        return { answers, state: sum(await send("GET", "state", undefined, "alice")), bot: container ? null : botView(await bot()) };
      });
      // How far the first track is when each of the others is queued, and
      // whether its first packet has gone, is not the point here.
      out.threeInARow.frames = out.threeInARow.frames.map((f) => (typeof f === "string" ? f.replace(/ (started|waiting) .*? s /, " ") : f)).filter((f, i, all) => f !== all[i - 1]);
    }
    await stop();
  }

  const good = "t30L044R088";
  const member = (u, yes) => q(yes ? `INSERT INTO server_members(server_id,user_id,position) VALUES ('s1','${id(u)}',1)` : `DELETE FROM server_members WHERE server_id='s1' AND user_id='${id(u)}'`);
  const seen = async (test, what, timeout = 15000) => {
    for (const end = Date.now() + timeout; Date.now() < end; await sleep(10)) { const e = (await ctl("log")).log.find(test); if (e) return e; }
    throw new Error(`the signal log has no ${what}`);
  };
  // Play, with what happens to the connection meanwhile. The limits leave
  // room for a busy machine and are still nearer to what is expected than to
  // one more of the 10 s waits.
  const attempt = async (name, lo, hi, meanwhile = async () => {}, u = next()) => step(name, async () => {
    const t0 = Date.now();
    const [answer, extra] = await Promise.all([play(good, u).then((r) => ({ answer: sum(r), ms: Date.now() - t0 })), meanwhile(u)]);
    const r = { answer: answer.answer, took: between(name, answer.ms, lo, hi), ...extra };
    await sleep(700);
    r.bot = botView(await bot());
    return r;
  }, 600).then(() => {
    // An offer leaves 20 ms after what asks for it, and the refused bot
    // leaves about then too: before it or after, with Go as well.
    if (name.startsWith("accessLost")) out[name].asked = out[name].asked.filter((x) => !x.startsWith("offer"));
  });

  if (wanted("connect")) {
    // connectBotToRoom from its start (music_bot_pipeline.go:45-55).
    const [oldKey] = q(`SELECT api_key FROM livekit_instances WHERE id='${lk1}'`).split("\n");
    q(`UPDATE servers SET livekit_instance_id=NULL WHERE id='s1'`);
    await attempt("noInstance", 0, 1500);
    q(`UPDATE servers SET livekit_instance_id='${lk1}' WHERE id='s1'`);
    q(`UPDATE livekit_instances SET api_key='not encrypted' WHERE id='${lk1}'`);
    await attempt("badCredentials", 0, 1500);
    q(`UPDATE livekit_instances SET api_key='${oldKey}' WHERE id='${lk1}'`);

    // The server accepts and says nothing: 10 s for the dial, then the
    // validate request's own limit.
    await ctl("set", { silent: true });
    await attempt("silentServer", 10000, 16000);
    await ctl("set", {});

    // Access is lost while the join waits: the check after it.
    await ctl("set", { rules: [{ dir: "in", field: 1, action: "hold" }] });
    await attempt("accessLostDuringTheJoin", 0, 8000, async (u) => { await seen((e) => e.name === "join", "join"); member(u, false); await ctl("release"); return {}; }).finally(() => {});
    for (const u of NAMES) q(`INSERT INTO server_members(server_id,user_id,position) SELECT 's1','${id(u)}',1 WHERE NOT EXISTS (SELECT 1 FROM server_members WHERE server_id='s1' AND user_id='${id(u)}')`);
    // The same while the publication waits: the last check.
    await ctl("set", { rules: [{ dir: "in", field: 6, action: "hold" }] });
    await attempt("accessLostDuringThePublication", 0, 8000, async (u) => { await seen((e) => e.name === "track_published", "publication"); member(u, false); await ctl("release"); return {}; });
    for (const u of NAMES) q(`INSERT INTO server_members(server_id,user_id,position) SELECT 's1','${id(u)}',1 WHERE NOT EXISTS (SELECT 1 FROM server_members WHERE server_id='s1' AND user_id='${id(u)}')`);

    // The publication is never confirmed.
    await ctl("set", { rules: [{ dir: "in", field: 6, action: "drop" }] });
    await attempt("publicationNotConfirmed", 10000, 15000);
    // The room is closed while the bot waits for it.
    await attempt("roomClosedDuringThePublication", 0, 15000, async () => { await seen((e) => e.name === "add_track", "publication"); await sleep(300); return { deleted: (await room("DeleteRoom", {})).status }; });
    await ctl("set", {});
    // The room is closed after the join, while the check after it waits
    // for the database.
    await ctl("set", { rules: [{ dir: "in", field: 1, action: "hold" }] });
    // The answer comes when the lock ends, about 5 s after the start and
    // later when docker is slow; a publication that is waited for would add
    // its 10 s.
    await attempt("roomClosedBeforeThePublication", 0, 12000, async () => {
      const t0 = Date.now();
      await seen((e) => e.name === "join", "join");
      const lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q("SELECT current_database()"), "-c", "BEGIN; LOCK TABLE server_members IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(4); COMMIT"], { stdio: "ignore" });
      await sleep(500);
      await ctl("release");
      // Long enough for ICE that connects only in its second round, a
      // second after the first.
      await sleep(2200);
      const deleted = (await room("DeleteRoom", {})).status;
      await new Promise((r) => lock.once("exit", r));
      raw("roomClosedBeforeThePublication: the lock's end, ms", Date.now() - t0);
      return { deleted };
    });
    // Access is lost at each of the four checks (music_bot_pipeline.go:73,
    // 85, 102, 119). Nothing happens on the wire between the instance's
    // lookup and the first, nor between the second and the third, so the
    // database counts: views stand for the two tables, and the caller's
    // membership is gone from the n-th read after the lookup on.
    q(`CREATE TABLE parity_reads(n bigserial, kind text, query text);
       CREATE TABLE parity_refuse(from_read int); INSERT INTO parity_refuse VALUES (NULL);
       CREATE FUNCTION parity_read(k text) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $f$
         DECLARE since bigint; reads int; BEGIN
         IF current_query() LIKE '%parity_%' THEN RETURN true; END IF;
         INSERT INTO parity_reads(kind, query) VALUES (k, current_query());
         SELECT max(n) INTO since FROM parity_reads WHERE kind = 'lookup';
         SELECT count(*) INTO reads FROM parity_reads WHERE kind = 'member' AND n > since;
         RETURN k = 'lookup' OR NOT COALESCE(reads >= (SELECT from_read FROM parity_refuse), false);
       END $f$;
       ALTER TABLE server_members RENAME TO parity_members;
       CREATE VIEW server_members AS SELECT * FROM parity_members WHERE (SELECT parity_read('member'));
       ALTER TABLE livekit_instances RENAME TO parity_instances;
       CREATE VIEW livekit_instances AS SELECT * FROM parity_instances WHERE (SELECT parity_read('lookup'))`);
    await attempt("accessStays", 0, 8000);
    await stop();
    for (const n of [1, 2, 3, 4]) {
      q(`TRUNCATE parity_reads; UPDATE parity_refuse SET from_read = ${n}`);
      await attempt(`accessLostAtCheck${n}`, 0, 8000);
      const r = out[`accessLostAtCheck${n}`];
      r.checks = q(`SELECT count(*) FROM parity_reads WHERE kind = 'member' AND n > (SELECT max(n) FROM parity_reads WHERE kind = 'lookup')`);
      q(`UPDATE parity_refuse SET from_read = NULL`);
    }
    // Nothing of it stays behind: the next Play works.
    await attempt("worksAfterwards", 0, 8000);
    await stop();
  }

  if (wanted("room")) {
    await step("joins", async () => ({ answer: sum(await play(good)) }), 1500);
    const p = await bot(), sid = p.tracks[0].sid;
    const muted = (m) => step(m ? "serverMutes" : "serverUnmutes", async () => {
      const r = await room("MutePublishedTrack", { identity: p.identity, track_sid: sid, muted: m });
      await sleep(500);
      return { answer: [r.status, r.json?.msg ?? null], bot: botView(await bot()) };
    });
    await muted(true);
    await muted(false);
    // The server's word against ours: ours is sent.
    const says = (name, m) => step(name, async () => {
      const track = Buffer.concat([bytes(1, sid), bytes(3, "music"), ...(m ? [number(4, 1)] : [])]);
      const info = Buffer.concat([bytes(1, p.sid), bytes(2, p.identity), number(3, 2), bytes(4, track)]);
      await ctl("inject", { b64: bytes(5, bytes(1, info)).toString("base64") });
      await sleep(300);
      return { bot: botView(await bot()) };
    });
    await says("updateSaysMuted", true);
    await says("updateSaysNotMuted", false);
    await stop();

    // The right to publish is taken away: LiveKit unpublishes the track.
    // The second song is queued once the first is heard: which of the two
    // comes first is chance otherwise.
    await step("playsAgain", async () => {
      const first = sum(await play("t60L044R088"));
      await waitFor((f) => state(f)?.started_at, "start of the song");
      return { answers: [first, sum(await play("t20L066R088"))] };
    }, 2500);
    await step("publishingRevoked", async () => {
      const who = await bot(), t0 = Date.now();
      const r = await room("UpdateParticipant", { identity: who.identity, permission: { can_subscribe: true, can_publish: false, can_publish_data: false } });
      await sleep(1500);
      const after = botView(await bot());
      const error = await waitFor((f) => f.op === "music_bot_error", "error", 60000);
      return { answer: r.status, after, failedAfter: between("failed after the revocation", error.at - t0, 44000, 52000) };
    });
    // The bot stays without a track: the next song stalls as well.
    await step("theNextSongToo", async () => {
      const t0 = Date.now(), error = await waitFor((f) => f.op === "music_bot_error" && f.d.failures === 2, "second error", 60000);
      return { failedAfter: between("the next song failed after", error.at - t0, 43000, 52000), bot: botView(await bot()) };
    });
    // The bot has nothing to play; the next Play reuses it.
    await step("aThirdPlay", async () => ({ answer: sum(await play("t20L066R088")), state: sum(await send("GET", "state", undefined, "alice")) }), 1500);
    await stop();
    await step("aNewBotPlays", async () => ({ answer: sum(await play("t02L066R088")), end: Boolean(await waitFor(idle, "end")), bot: botView(await bot()) }));
    await stop();
  }

  if (wanted("recovery") || wanted("cycles")) {
    if (!LK_UDP) throw new Error("set MUSIC_AUDIO_LIVEKIT_UDP");
    // A listener in the room, from here to the end.
    const pages = join(bin, "pages");
    const token = await call("POST", "/api/servers/s1/voice/token", JSON.stringify({ channel_id: "v1" }), as("alice"));
    const key = token.json.data;
    const joined = async () => { const args = [LK, key.token, key.e2ee_passphrase, String(key.e2ee_key_index)], l = container ? listen("docker", ["exec", "-i", container, `${tools}/music-subscriber`, ...args]) : listen(join(tools, "music-subscriber.exe"), args); await l.event((x) => x.ev === "connected", "connection"); return l; };
    let ear = await joined();
    const packets = (from) => ear.lines.slice(from).filter((l) => l.ev === "packet" && !l.sif);
    const until = async (test, what, timeout = 30000) => {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) { const v = await test(); if (v) return v; }
      throw new Error(`no ${what}`);
    };
    const signals = async () => (await ctl("log")).log;
    const signal = (test, what, timeout) => until(async () => (await signals()).find(test), what, timeout);
    // The audio is back: a second of packets after `at`.
    const heardAfter = (at, timeout = 30000) => until(() => packets(0).filter((l) => l.at > at).length > 50, "audio after the fault", timeout);
    // A bot that has played `track` for six seconds: pion has given up a STUN
    // server that does not answer by then (it restarts ICE only after that).
    let from = 0;
    const playing = async (track = "t60L044R088") => {
      for (const f of readdirSync(pages)) if (f.endsWith(".pages")) rmSync(join(pages, f));
      if (container) docker("exec", container, "sh", "-c", `rm -f ${PAGES}/*`);
      from = ear.lines.length;
      const r = await play(track);
      if (r.status !== 200) throw new Error(`play: ${r.status} ${r.text}`);
      await until(() => packets(from).length > 300, "audio");
      logs();
    };
    const inject = (message) => ctl("inject", { b64: message.toString("base64") });
    const leave = (action, reason = 0) => bytes(8, Buffer.concat([...(reason ? [number(2, reason)] : []), ...(action ? [number(3, action)] : [])]));
    // What was dialled and sent, and what came, each in its order. Tokens
    // and sids by what they are the same as.
    const told = (log, before) => {
      const sids = new Map([[before.sid, "the bot"], [before.track, "the track"], ["", ""]]), tokens = new Map([[before.token, "first"]]);
      const name = (map, v, kind) => { if (v === null || v === undefined) return null; if (!map.has(v)) map.set(v, `${kind} ${map.size}`); return map.get(v); };
      const line = (e) => {
        if (e.name === "dial") return `dial${e.resume ? ` resume=${e.resume} sid=${name(sids, e.sid, "sid")}` : ""} token=${name(tokens, e.token, "token")}`;
        if (e.name === "http") return `${e.path} token=${name(tokens, e.token, "token")}`;
        if (e.name === "refresh_token" || e.name === "room_moved") return `${e.name} ${name(tokens, e.token, "token")}`;
        if (e.name === "offer" || e.name === "answer") return `${e.name} ${(e.sections ?? []).join(", ")}${e.audio ? ` (${e.audio.direction})` : ""}`;
        if (e.name === "leave") return `leave reason=${e.reason} action=${e.action}`;
        if (e.name === "track_published") return `track_published ${name(sids, e.sid, "track")}`;
        if (e.name === "sync_state") {
          const sd = (d) => (d ? `${d.type} ${d.sdp.split("\r\nm=").slice(1).map((s) => `${s.split(" ")[0]} ${s.match(/\r\na=mid:(\S+)/)?.[1]}`).join(", ")}` : null);
          return { sync_state: e.fields, offer: sd(e.offer), answer: sd(e.answer), subscription: { sids: e.subscription.sids.length, subscribe: e.subscription.subscribe }, channels: e.channels, disabled: e.disabled.length,
            tracks: e.tracks.map((t) => ({ cid: t.cid ? "set" : "", sid: name(sids, t.sid, "track"), info: t.info })) };
        }
        return e.name;
      };
      // LiveKit sends its own refresh_token before its offer or after it.
      const skip = ["trickle", "update", "speakers", "quality", "room_update", "track_subscribed", "close", "ping"];
      // The subscriber's answer is made beside the publisher's messages, in
      // both servers: before them, between them or after them. LiveKit gives
      // a bot up at about the time the bot does.
      const beside = (e) => e.dir === "out" && e.name === "answer";
      const rows = log.filter((e) => !skip.includes(e.name) && (e.name !== "refresh_token" || e.injected) && !/^field/.test(e.name)).map((e) => ({ ...e, line: line(e) }));
      return { out: rows.filter((e) => e.dir !== "in" && e.name !== "cut" && !beside(e)).map((e) => e.line), answers: rows.filter(beside).map((e) => e.line),
        in: rows.filter((e) => e.dir === "in" && (e.injected || e.name !== "leave" || e.reason !== 14)).map((e) => (e.injected ? `(injected) ${e.line}` : e.line)) };
    };
    // One fault while a song plays. `fault` breaks something and waits for
    // what has to come of it; then the audio is followed for two seconds.
    const recovery = async (name, fault, { gaps = false, heard = true, lost = [0, 100], silence = [0, 2500], next = null } = {}) => {
      await playing();
      if (next) await play(next);
      const p = await bot();
      const first = (await signals()).filter((e) => e.name === "dial").pop();
      const before = { sid: p.sid, track: p.tracks[0].sid, token: first.token };
      const offset = h.log().length;
      const ended = () => h.log().slice(offset).split("\n").filter((l) => l.includes("bot disconnected")).length;
      await step(name, async () => {
        const t0 = Date.now();
        const extra = (await fault({ p, before, t0, ended })) ?? {};
        if (heard) await heardAfter(Date.now());
        await sleep(1000);
        const { log } = await ctl("log"), { media } = await ctl("media");
        raw(`${name}: from the fault, ms`, log.filter((e) => !["trickle", "speakers", "quality", "ping"].includes(e.name)).map((e) => `${e.t - t0} ${e.dir ?? ""} ${e.name}`));
        // Not the few packets that were on their way.
        const streams = Object.values(media).filter((s) => s.n > 5).sort((a, b) => a.first - b.first);
        raw(`${name}: the bot's RTP, from the fault`, streams.map((s) => ({ n: s.n, first: s.first - t0, last: s.last - t0, gap: s.gap, gapFrom: s.before - t0 })));
        const pubs = publications(ear.lines.slice(from)), runs = readRuns(ownPages());
        // The song that nobody heard before it was started again; how much of
        // it ffmpeg wrote is what the pipe takes.
        const unheard = next ? runs.findIndex((r, i) => i > 0 && runs[i + 1] && r.audio.every((x, k) => (runs[i + 1].audio[k]?.sha ?? x.sha) === x.sha)) : -1;
        const f = follow(pubs, runs.filter((r, i) => i !== unheard), gaps);
        const holes = pubs.flat().sort((a, b) => a.at_us - b.at_us).map((x, i, all) => (i ? (x.at_us - all[i - 1].at_us) / 1000 : 0));
        const missing = f.played.reduce((a, c) => a + (c.lost ?? 0), 0);
        const lines = h.log().slice(offset);
        raw(`${name}: pages lost`, missing);
        raw(`${name}: server log`, lines.split("\n").filter((l) => /lksdk|resum|restart|reconnect|disconnect|via_stdlog|musicbot/i.test(l)).map((l) => mask(l).slice(0, 400)).slice(0, 80));
        const hd = headers(pubs);
        return { ...extra, signal: told(log, before), problem: f.problem, publications: pubs.length, runs: new Set(f.played.map((c) => c.run)).size, streams: streams.length,
          kids: hd.e2ee.kids, everyIvNew: hd.e2ee.everyIvNew, streamsPerPublication: hd.streamsPerPublication,
          pagesLost: missing >= lost[0] && missing <= lost[1] ? lost.join(" to ") : missing, silence: between(`${name}: the longest silence heard`, Math.round(Math.max(...holes)), ...silence),
          botDisconnected: ended(), bot: botView(await bot()) };
      }, 300);
      // Whether Resume's own frame shows the song still queued or already
      // taken is a race with the play loop, in both servers.
      out[name].frames = out[name].frames.filter((f) => !/^state active.* waiting /.test(f));
      await ctl("set", {});
      await stop();
      // LiveKit has forgotten the bot before the next one joins.
      await until(async () => (await bot()) === null, "end of the bot", 40000);
    };
    // A token for the same participant, as LiveKit hands one out.
    const renewed = (p) => {
      const now = Math.floor(Date.now() / 1000);
      const claims = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: LK_KEY, sub: p.identity, name: p.name, nbf: now - 5, exp: now + 900, video: { roomJoin: true, room: "s1:v1", canPublish: true, canSubscribe: true, canPublishData: true } })}`;
      return `${claims}.${createHmac("sha256", LK_SECRET).update(claims).digest("base64url")}`;
    };
    const cut = async () => { await ctl("cut"); await signal((e) => e.dir === "out" && e.name === "sync_state", "SyncState"); };

    if (wanted("recovery")) {
      const only = process.env.MUSIC_FAILURES_ONLY;
      const run = async (name, ...rest) => { if (!only || only.split(",").includes(name)) await recovery(name, ...rest); };
      await run("socketCut", cut);
      await run("leaveResume", async () => { await inject(leave(1)); await signal((e) => e.dir === "out" && e.name === "sync_state", "SyncState"); });
      const republished = () => signal((e) => e.name === "track_published", "publication", 60000);
      await run("leaveReconnect", async () => { await inject(leave(2)); await republished(); });
      // The resume is answered with a Leave, before anything else: the full
      // reconnect follows. Then the same after another first message, with
      // which the bot has resumed.
      await run("leaveAnswersTheResume", async () => {
        await ctl("set", { rules: [{ dir: "in", field: 19, action: "hold" }] });
        await ctl("cut");
        await signal((e) => e.dir === "in" && e.name === "reconnect", "reconnect answer");
        await inject(leave(2));
        await ctl("release");
        await republished();
      });
      await run("leaveAfterTheResume", async () => {
        await ctl("set", { rules: [{ dir: "in", field: 19, action: "drop" }] });
        await ctl("cut");
        await signal((e) => e.dir === "in" && e.name === "reconnect", "reconnect answer");
        await inject(leave(2));
        await republished();
      });
      // DISCONNECT: the bot is gone, the service brings a paused one back,
      // and the song goes on when somebody asks for it.
      const resumes = async () => {
        await until(() => take().some((f) => state(f)?.is_paused), "paused bot", 30000);
        await until(async () => (await signals()).filter((e) => e.name === "track_published").length, "publication", 30000);
        await sleep(1000);
        const waits = botView(await bot())?.tracks ?? null;
        const r = await send("POST", "resume", undefined, "alice"), answer = [r.status, r.json?.error ?? null];
        await heardAfter(Date.now());
        return { waits, answer };
      };
      const newRun = { gaps: true, lost: [0, 200], silence: [1000, 12000] };
      await run("leaveDisconnect", async () => { await inject(leave(0, 5)); return resumes(); }, newRun);
      // A resume is over at once (the connections still count as connected),
      // so the bot waits here for the offer of a full reconnect. The Leave
      // reports the end, and so does the recovery worker when it gives up.
      await run("leaveDisconnectWhileRestarting", async ({ ended }) => {
        await ctl("set", { rules: [{ dir: "in", field: 3, action: "hold" }] });
        await inject(leave(2));
        await signal((e) => e.dir === "in" && e.name === "offer", "offer");
        await sleep(300);
        await inject(leave(0, 5));
        await ctl("set", {});
        const r = await resumes();
        for (const end = Date.now() + 12000; Date.now() < end && ended() < 2; await sleep(100));
        return r;
      }, newRun);
      // The 45 s watchdog ends the song before the recovery gives up; the
      // next one is what is brought back.
      await run("everyDialRefused", async ({ t0, ended }) => {
        await ctl("set", { refuse: true });
        await ctl("cut");
        await until(ended, "end", 120000);
        const at = (await signals()).filter((e) => e.name === "refused").map((e) => e.t);
        raw("everyDialRefused: dials, ms", at.map((t) => t - t0));
        raw("everyDialRefused: gave up after, ms", Date.now() - t0);
        await ctl("set", {});
        return { gaveUpAfter: between("everyDialRefused: gave up", Date.now() - t0, 60000, 64000), ...(await resumes()) };
      }, { ...newRun, silence: [55000, 80000], next: "t60L066R088" });
      await run("refreshedToken", async ({ p }) => { await inject(bytes(16, renewed(p))); await sleep(200); await cut(); });
      await run("movedRoomsToken", async ({ p }) => {
        const info = Buffer.concat([bytes(1, p.sid), bytes(2, p.identity), number(3, 2), bytes(4, Buffer.concat([bytes(1, p.tracks[0].sid), bytes(3, "music")]))]);
        await inject(bytes(24, Buffer.concat([bytes(1, bytes(2, "s1:v1")), bytes(2, renewed(p)), bytes(3, info)])));
        await sleep(200);
        await cut();
      });
      // The media is cut and the signal stays: shorter than ICE takes to
      // notice, until it has noticed, until it has failed.
      for (const [name, ms, lost, silence, back] of [["mediaCutFor3s", 3000, [100, 250], [2800, 4500], false], ["mediaCutFor8s", 8000, [100, 500], [7500, 12000], false], ["mediaCutFor40s", 40000, [100, 800], [39000, 60000], true]]) {
        await run(name, async () => {
          await ctl("set", { deaf: true });
          await sleep(ms);
          await ctl("set", {});
          if (back) await republished();
        }, { gaps: true, lost, silence });
      }
      // Everything stands still: LiveKit's process is paused. The listener
      // loses its connection too, so the bot's RTP is watched, and a new
      // listener has the last word.
      const pausable = process.env.MUSIC_FAILURES_LIVEKIT_CONTAINER;
      if (pausable) await run("serverPausedFor21s", async () => {
        spawnSync("docker", ["pause", pausable]);
        await sleep(21000);
        spawnSync("docker", ["unpause", pausable]);
        const t1 = Date.now(), sent = async () => Object.values((await ctl("media")).media).reduce((a, s) => a + s.n, 0), before = await sent();
        await until(async () => (await sent()) > before + 50, "RTP after the pause", 60000);
        const backAfter = between("serverPausedFor21s: a second of RTP after", Date.now() - t1, 0, 20000);
        await ear.quit();
        ear = await joined();
        from = 0;
        return { backAfter };
      }, { gaps: true, lost: [0, 1500], silence: [0, 200] });
    }

    if (wanted("cycles")) {
      // Thirty faults in one process: what stays behind.
      // Threads, descriptors and private memory, from /proc.
      const inProc = () => {
        const [threads, handles, kb] = docker("exec", container, "sh", "-c", "p=/proc/$(cat /tmp/server.pid); awk '/^Threads/{print $2}' $p/status; ls $p/fd | wc -l; awk '/^RssAnon/{print $2}' $p/status").trim().split(/\s+/).map(Number);
        return { threads, handles, mb: Math.round(kb / 102.4) / 10 };
      };
      const count = () => container ? inProc() : JSON.parse(spawnSync("powershell", ["-NoProfile", "-Command", `$p = Get-Process -Id ${h.proc().pid}; @{ threads = $p.Threads.Count; handles = $p.HandleCount; mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 1) } | ConvertTo-Json -Compress`], { encoding: "utf8" }).stdout);
      const n = Number(process.env.MUSIC_FAILURES_CYCLES ?? 30);
      await playing("t60L044R088");
      for (const t of ["t60L066R088", "t60L088R132", "t60L044R132"]) await play(t);
      await sleep(3000);
      const counts = [count()];
      let resumed = 0, republished = 0;
      const faults = [];
      for (let i = 0; i < n; i++) {
        await ctl("clear");
        faults.push({ at: Date.now(), kind: i % 2 ? "reconnect" : "resume" });
        if (i % 2) { await inject(leave(2)); await signal((e) => e.name === "track_published", `publication ${i}`); republished++; }
        else { await cut(); resumed++; }
        await heardAfter(Date.now());
        if (i % 10 === 9) { await sleep(3000); counts.push(count()); }
      }
      await sleep(20000);
      counts.push(count());
      raw("cycles: before, every ten, 20 s after", counts);
      const f = follow(publications(ear.lines.slice(from)), readRuns(ownPages()), true);
      // Pages nobody heard: within one publication (`seqStep` over 1: sent
      // and lost on the way; 1: never sent) or between two.
      const lost = f.played.flatMap((c, i) => {
        if (!c.lost) return [];
        const before = f.played[i - 1], last = before.packets.at(-1), first = c.packets[0], fault = faults.findLast((x) => x.at <= first.at);
        return [{ lost: c.lost, samePublication: before.pub === c.pub, seqStep: (first.seq - last.seq) & 0xffff, kind: fault?.kind, afterFault: first.at - (fault?.at ?? 0), silence: first.at - last.at }];
      });
      raw("cycles: pages lost", lost);
      out.cycles = { resumed, republished, problem: f.problem, lostWithinAPublication: lost.filter((l) => l.samePublication).length, publications: new Set(f.played.map((c) => c.pub)).size };
      await stop();
      await sleep(15000);
      raw("cycles: after the bot has left", count());
    }
    await ear.quit();
  }
} catch (e) {
  out.failed = String(e?.stack ?? e);
  raw("server log tail", h.log().split("\n").slice(-60).join("\n"));
} finally {
  ws.closeAll();
}
if (process.env.MUSIC_AUDIO_KEEP_LOG) writeFileSync(process.env.MUSIC_AUDIO_KEEP_LOG, h.log());
h.done(out);
