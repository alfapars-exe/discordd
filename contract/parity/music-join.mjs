// The music bot's join when the room's transports cannot connect: the
// LiveKit server answers the signalling (the join response arrives), but
// its media ports are not reachable, so no peer connection ever comes up.
//
// lksdk bounds the whole join by its connect timeout (10 s): the bot's
// first Play then fails with "could not connect after timeout", the
// record "connectBotToRoom: livekit dial failed" is logged with that
// text, and the half-joined participant leaves the room at once.
//
// Then the signal join itself fails, once for a wrong API secret and once
// for a port nobody listens on: lksdk asks <url>/rtc/validate and reports
// what that request gives ("unauthorized: " and the server's text, or the
// dial error with the validate URL), in the same log record.
//
// Run once per server and diff the two outputs. Raw timings go to stderr.
//
// Usage: node contract/parity/music-join.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs) and:
//   MUSIC_AUDIO_LIVEKIT_URL     ws://127.0.0.1:17880, a LiveKit server of your
//                               own whose media ports (TCP and UDP) are NOT
//                               reachable from this machine: for the container
//                               of crates/server/README.md, publish 17880 only,
//                               and with a local rtc.stun_servers (livekit-local.mjs)
//   MUSIC_AUDIO_LIVEKIT_KEY / MUSIC_AUDIO_LIVEKIT_SECRET   its API key pair
//   MUSIC_AUDIO_TOOLS           as for music-audio.mjs (yt-dlp.exe is used)
import { createHmac } from "node:crypto";
import dns from "node:dns/promises";
import { copyFileSync, existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { open } from "./harness.mjs";
import { localIceOnly } from "./livekit-local.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const root = fileURLToPath(new URL("../..", import.meta.url));
const LK = process.env.MUSIC_AUDIO_LIVEKIT_URL ?? "ws://127.0.0.1:17880";
const LK_KEY = process.env.MUSIC_AUDIO_LIVEKIT_KEY, LK_SECRET = process.env.MUSIC_AUDIO_LIVEKIT_SECRET;
if (!LK_KEY || !LK_SECRET) throw new Error("set MUSIC_AUDIO_LIVEKIT_KEY and MUSIC_AUDIO_LIVEKIT_SECRET");
if (!/^ws:\/\/(127\.0\.0\.1|localhost):/.test(LK)) throw new Error("MUSIC_AUDIO_LIVEKIT_URL must be a LiveKit on this machine");
await localIceOnly(LK, LK_KEY, LK_SECRET);
const tools = process.env.MUSIC_AUDIO_TOOLS ?? join(root, "crates", "server", "tools", "music-audio", "target", "release");
if (!existsSync(join(tools, "yt-dlp.exe"))) throw new Error(`${join(tools, "yt-dlp.exe")} is missing: build crates/server/tools/music-audio or set MUSIC_AUDIO_TOOLS`);
const raw = (name, v) => process.stderr.write(`${name}: ${typeof v === "string" ? v : JSON.stringify(v)}\n`);
try { await dns.lookup("www.youtube.com"); } catch { throw new Error("www.youtube.com does not resolve: the servers' URL guard would refuse every track"); }

const bin = join(tmpdir(), `hichat-parity-music-join-${process.pid}`);
rmSync(bin, { recursive: true, force: true });
mkdirSync(bin, { recursive: true });
process.on("exit", () => { try { rmSync(bin, { recursive: true, force: true }); } catch {} });
for (const t of ["yt-dlp.exe", "ffmpeg.exe"]) copyFileSync(join(tools, t), join(bin, t));
writeFileSync(join(bin, "deno.cmd"), "@exit /b 1\r\n");
process.env.PATH = `${bin};${process.env.PATH}`;
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const ws = wsClients(h, port);

const b64url = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const adminJwt = (room) => {
  const now = Math.floor(Date.now() / 1000);
  const body = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: LK_KEY, sub: "music-join-test", nbf: now - 5, exp: now + 600, video: { roomAdmin: true, roomList: true, room } })}`;
  return `${body}.${createHmac("sha256", LK_SECRET).update(body).digest("base64url")}`;
};
const participants = async (room) => {
  const r = await fetch(`${LK.replace(/^ws/, "http")}/twirp/livekit.RoomService/ListParticipants`, { method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${adminJwt(room)}` }, body: JSON.stringify({ room }) });
  if (!r.ok) throw new Error(`ListParticipants: HTTP ${r.status}`);
  return (await r.json()).participants ?? [];
};
const bot = async () => (await participants("s1:v1")).find((p) => p.identity?.startsWith("__music_bot__:")) ?? null;
const maskTimes = (s) => s.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, "TS");
const view = (v) => JSON.parse(maskTimes(anon(JSON.stringify(v))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : view(r.json.data))];
const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));
const M = (rest) => `/api/servers/s1/channels/v1/music/${rest}`;

const out = {};
try {
  await h.register(["alice"]);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("alice")}',NULL,${T},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ('s1','${id("alice")}',1)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11) | 64 | 128},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','owner1','s1'),('${id("alice")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
  const inVoice = async () => {
    const c = await ws.open("alice");
    await sleep(500);
    c.send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(1200);
    c.take();
    return c;
  };
  const alice = await inVoice();

  // The bot shows up in the room while it tries (the signalling works),
  // and is gone when the Play has failed.
  let seen = false, stop = false;
  const watching = (async () => { while (!stop) { if (await bot().catch(() => null)) seen = true; await sleep(250); } })();
  const t0 = Date.now();
  const play = await send("POST", M("play"), { url: "https://www.youtube.com/watch?v=t12L044R088" }, "alice");
  const took = Date.now() - t0;
  stop = true;
  await watching;
  let gone = null;
  for (let i = 0; i < 100 && gone === null; i++) { if ((await bot()) === null) gone = Date.now() - t0 - took; else await sleep(50); }
  raw("play answered after ms", took);
  raw("bot gone from the room after the answer, ms", gone);
  out.play = sum(play);
  out.botSeenInTheRoomWhileJoining = seen;
  // lksdk's connect timeout, with the time the metadata takes before it.
  out.playAnswersAfterTenSeconds = took >= 10000 && took < 11500;
  out.botGoneWithinASecondOfTheAnswer = gone !== null && gone < 1000;
  await sleep(700);
  out.frames = alice.take().filter((f) => typeof f.op === "string" && f.op.startsWith("music_")).map((f) => view({ op: f.op, d: f.d }));
  out.state = sum(await send("GET", M("state"), undefined, "alice"));
  // A second Play fails the same way: nothing was left behind.
  const t1 = Date.now();
  out.playAgain = sum(await send("POST", M("play"), { url: "https://www.youtube.com/watch?v=t12L044R088" }, "alice"));
  raw("second play answered after ms", Date.now() - t1);
  out.secondPlayAnswersAfterTenSeconds = Date.now() - t1 >= 10000 && Date.now() - t1 < 11500;
  await sleep(1500);
  out.rows = { sessions: view(q(`SELECT channel_id, revision, repeat_mode, queue_json FROM music_sessions ORDER BY channel_id`).split("\n")) };
  const where = `message LIKE '%music%' OR message LIKE '%playTrack%' OR message LIKE '%connectBotToRoom%' OR metadata LIKE '%musicbot%'`;
  raw("app log records", q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE ${where} ORDER BY id`).split("\n").filter(Boolean));
  out.appLogs = q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata::json->>'url','') || '|' || COALESCE(metadata::json->>'error', metadata::json->>'err', '')
    FROM app_logs WHERE ${where} ORDER BY id`).split("\n").filter(Boolean).map(anon);

  // ---- the signal join itself fails. lksdk then asks <url>/rtc/validate
  // (its own query, the token) and reports what that request gives: the
  // server's 401 and its text for a wrong secret, the dial error for a
  // port nobody listens on (17881 is not published in this setup).
  const other = async (env) => {
    q(`UPDATE servers SET livekit_instance_id = NULL WHERE id = 's1'`);
    q(`DELETE FROM livekit_instances`);
    await h.restart(env);
    q(`UPDATE servers SET livekit_instance_id = (SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1) WHERE id = 's1'`);
    return inVoice();
  };
  out.signalJoinFails = {};
  for (const [name, env] of [
    ["wrongSecret", { LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: `wrong${LK_SECRET}` }],
    ["refused", { LIVEKIT_URL: "ws://127.0.0.1:17881", LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET }],
  ]) {
    q(`DELETE FROM app_logs`);
    const c = await other(env);
    const t = Date.now();
    const r = sum(await send("POST", M("play"), { url: "https://www.youtube.com/watch?v=t12L044R088" }, "alice"));
    raw(`${name}: play answered after ms`, Date.now() - t);
    await sleep(1000);
    const logs = q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE ${where} ORDER BY id`).split("\n").filter(Boolean);
    raw(`${name}: app log records`, logs);
    out.signalJoinFails[name] = {
      play: r,
      // The query names the server's OS (runtime.GOOS), and Windows words
      // a refused connection in the system's language: both stay as they
      // are, as both servers print them. LiveKit quotes the token it
      // refused, whose times differ from run to run: it is compared as
      // "a JWT".
      appLogs: q(`SELECT level || '|' || category || '|' || message || '|' || COALESCE(metadata::json->>'url','') || '|' || COALESCE(metadata::json->>'err', '')
        FROM app_logs WHERE ${where} ORDER BY id`).split("\n").filter(Boolean).map(anon)
        .map((l) => l.replace(/eyJ[\w-]+\.eyJ[\w-]+\.[\w-]+/g, "JWT")),
      frames: c.take().filter((f) => typeof f.op === "string" && f.op.startsWith("music_")).map((f) => view({ op: f.op, d: f.d })),
    };
  }
} catch (e) {
  out.failed = String(e?.stack ?? e);
  raw("server log tail", h.log().split("\n").slice(-60).join("\n"));
} finally {
  ws.closeAll();
}
if (process.env.MUSIC_AUDIO_KEEP_LOG) writeFileSync(process.env.MUSIC_AUDIO_KEEP_LOG, h.log());
h.done(out);
