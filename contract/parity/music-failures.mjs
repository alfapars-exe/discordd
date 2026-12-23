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
// (A refused port, a wrong secret and media ports that cannot be reached:
// music-join.mjs.)
//
// The bot reaches LiveKit through signal-proxy.mjs, which this script
// starts: it logs the signal messages and holds or drops some of them. The
// media goes directly.
//
// Run once per server and diff the two outputs. Times go to stderr; the
// output says only whether they are in the range named there.
//
// Usage: node contract/parity/music-failures.mjs <server-exe> <port> <proxy port> [group...]
// The proxy takes <proxy port> and the one after it. Needs
// HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and:
//   MUSIC_AUDIO_LIVEKIT_URL, _KEY, _SECRET, MUSIC_AUDIO_TOOLS   as music-audio.mjs;
//                               the LiveKit has room.enable_remote_unmute set
//   MUSIC_FAILURES_ONLY         optional: only the tracks whose id starts so, or
//                               "three": only the three failures in a row
//   MUSIC_AUDIO_KEEP_LOG        optional: a file that keeps the server's log
//   MUSIC_AUDIO_CONTAINER       optional, as music-audio.mjs (group tools):
//                               exit codes 5 to 9 are then signals
import { spawn, spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import { copyFileSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { open } from "./harness.mjs";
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
const tools = process.env.MUSIC_AUDIO_TOOLS ?? join(here, "..", "..", "crates", "server", "tools", "music-audio", "target", "release");
const container = process.env.MUSIC_AUDIO_CONTAINER ?? null;
if (container && (groups.length !== 1 || groups[0] !== "tools")) throw new Error("in a container only the group tools runs");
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
process.env.MUSIC_AUDIO_PAGE_LOG = join(bin, "pages");
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;
delete process.env.MUSIC_AUDIO_FFMPEG_REAL;

// ---- the proxy
let proxy = null;
const PROXY = `ws://127.0.0.1:${proxyPort}`;
const ctl = async (path, body = {}) => (await (await fetch(`http://127.0.0.1:${Number(proxyPort) + 1}/${path}`, { method: "POST", body: JSON.stringify(body) })).json());
if (!container) {
  proxy = spawn(process.execPath, [join(here, "signal-proxy.mjs"), proxyPort, String(Number(proxyPort) + 1), new URL(LK).port], { stdio: ["ignore", "pipe", "inherit"] });
  process.on("exit", () => proxy.kill());
  await new Promise((ok, no) => { proxy.stdout.once("data", ok); proxy.once("exit", () => no(new Error("the proxy ended"))); });
}
// What the bot asked for, in order: offers with their audio section, mutes,
// leaves; its answers and candidates are left out.
// The first offer, 20 ms after the subscriber's answer, and the track's
// request leave in either order, with Go as well: the offer goes first here.
const firstOffer = (list) => { const i = list.indexOf("add_track"); return i > 0 && list[i + 1] === "offer" ? [...list.slice(0, i), "offer", "add_track", ...list.slice(i + 2)] : list; };
const asked = (log) => firstOffer(log.filter((e) => (e.dir === "out" && ["offer", "add_track", "mute", "leave"].includes(e.name)) || e.name === "dial")
  .map((e) => {
    if (e.name === "offer") return e.audio ? `offer ${e.audio.direction} msid=${e.audio.msid} ssrc=${e.audio.ssrc}` : "offer";
    if (e.name === "mute") return `mute ${e.muted}`;
    if (e.name === "leave") return `leave reason=${e.reason}`;
    return e.name;
  }));

// In a container the script's requests come from the bridge's address, whose
// X-Forwarded-For (one for each registration) the server must accept.
const h = await open(exe, port, container ? { container: { name: container, env: { PATH: `${tools}:/usr/local/bin:/usr/bin:/bin`, TRUSTED_PROXIES: "172.16.0.0/12" } } } : {});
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
const mask = (s) => maskTimes(anon(s)).replace(/eyJ[\w-]+\.eyJ[\w-]+\.[\w-]+/g, "JWT").replace(/(127\.0\.0\.1:)(\d{5})(->)/g, "$1PORT$3").replaceAll(`127.0.0.1:${proxyPort}`, "127.0.0.1:LK");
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
  const rows = q(`SELECT id || '|' || level || '|' || category || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE id::text > '' ORDER BY created_at, id`).split("\n").filter(Boolean);
  // By id: one batch's records can sort before those already taken.
  const fresh = rows.filter((r) => !logged.has(r.slice(0, r.indexOf("|"))));
  for (const r of fresh) logged.add(r.slice(0, r.indexOf("|")));
  return fresh.map((r) => mask(r.slice(r.indexOf("|") + 1))).filter((r) => /music|playTrack|connectBotToRoom|LiveKit|livekit/i.test(r)).sort();
};
// One step: `act` runs, then the frames, the records and the requests that
// came of it.
const step = async (name, act, settle = 700) => {
  take(); frames = [];
  if (proxy) await ctl("clear");
  const r = await act();
  await sleep(settle);
  const f = take().map(({ op, d }) => brief(view({ op, d })));
  failures += f.filter((x) => x.op === "music_bot_error" && !x.d.fatal).length;
  await recorded(failures);
  const s = { ...r, frames: f, logs: logs() };
  if (proxy) { const { log } = await ctl("log"); s.asked = asked(log); raw(`${name}: signal`, log.filter((e) => e.name !== "trickle").map((e) => `${e.t - log[0].t} ${e.dir ?? ""} ${e.name}${e.hold ? " (held)" : ""}${e.drop ? " (dropped)" : ""}${e.injected ? " (injected)" : ""}`)); }
  out[name] = s;
};
const stop = async () => { await send("POST", "stop", undefined, "alice"); await sleep(700); logs(); };

try {
  await h.register(NAMES);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: container ? LK : PROXY, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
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
      // One that plays, then four that do not: the bot gives up at the
      // third and leaves the fourth.
      await step("threeInARow", async () => {
        const answers = [];
        for (const t of ["t02L044R088", "xfc00100000", "xye00000000", "xfk00000000", "t02L066R088"]) answers.push(sum(await play(t)));
        await waitFor((f) => f.op === "music_bot_error" && f.d.fatal, "giving up");
        // Its last records are in the next batch.
        await sleep(6000);
        return { answers, state: sum(await send("GET", "state", undefined, "alice")), bot: container ? null : botView(await bot()) };
      });
      // How far the 2 s track is when each of the others is queued, and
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
  // Play, with what happens to the connection meanwhile.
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
    await attempt("accessLostDuringTheJoin", 0, 4000, async (u) => { await seen((e) => e.name === "join", "join"); member(u, false); await ctl("release"); return {}; }).finally(() => {});
    for (const u of NAMES) q(`INSERT INTO server_members(server_id,user_id,position) SELECT 's1','${id(u)}',1 WHERE NOT EXISTS (SELECT 1 FROM server_members WHERE server_id='s1' AND user_id='${id(u)}')`);
    // The same while the publication waits: the last check.
    await ctl("set", { rules: [{ dir: "in", field: 6, action: "hold" }] });
    await attempt("accessLostDuringThePublication", 0, 4000, async (u) => { await seen((e) => e.name === "track_published", "publication"); member(u, false); await ctl("release"); return {}; });
    for (const u of NAMES) q(`INSERT INTO server_members(server_id,user_id,position) SELECT 's1','${id(u)}',1 WHERE NOT EXISTS (SELECT 1 FROM server_members WHERE server_id='s1' AND user_id='${id(u)}')`);

    // The publication is never confirmed.
    await ctl("set", { rules: [{ dir: "in", field: 6, action: "drop" }] });
    await attempt("publicationNotConfirmed", 10000, 12500);
    // The room is closed while the bot waits for it.
    await attempt("roomClosedDuringThePublication", 0, 12500, async () => { await seen((e) => e.name === "add_track", "publication"); await sleep(300); return { deleted: (await room("DeleteRoom", {})).status }; });
    await ctl("set", {});
    // The room is closed after the join, while the check after it waits
    // for the database.
    await ctl("set", { rules: [{ dir: "in", field: 1, action: "hold" }] });
    await attempt("roomClosedBeforeThePublication", 0, 6000, async () => {
      await seen((e) => e.name === "join", "join");
      const lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q("SELECT current_database()"), "-c", "BEGIN; LOCK TABLE server_members IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(3); COMMIT"], { stdio: "ignore" });
      await sleep(500);
      await ctl("release");
      await sleep(1200);
      const deleted = (await room("DeleteRoom", {})).status;
      await new Promise((r) => lock.once("exit", r));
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
    await attempt("accessStays", 0, 3000);
    await stop();
    for (const n of [1, 2, 3, 4]) {
      q(`TRUNCATE parity_reads; UPDATE parity_refuse SET from_read = ${n}`);
      await attempt(`accessLostAtCheck${n}`, 0, 3000);
      const r = out[`accessLostAtCheck${n}`];
      r.checks = q(`SELECT count(*) FROM parity_reads WHERE kind = 'member' AND n > (SELECT max(n) FROM parity_reads WHERE kind = 'lookup')`);
      q(`UPDATE parity_refuse SET from_read = NULL`);
    }
    // Nothing of it stays behind: the next Play works.
    await attempt("worksAfterwards", 0, 3000);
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
    await step("playsAgain", async () => ({ answers: [sum(await play("t60L044R088")), sum(await play("t20L066R088"))] }), 2500);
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
} catch (e) {
  out.failed = String(e?.stack ?? e);
  raw("server log tail", h.log().split("\n").slice(-60).join("\n"));
} finally {
  ws.closeAll();
}
if (process.env.MUSIC_AUDIO_KEEP_LOG) writeFileSync(process.env.MUSIC_AUDIO_KEEP_LOG, h.log());
h.done(out);
