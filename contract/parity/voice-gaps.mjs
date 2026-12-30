// The voice gaps of wave 3, against a fake LiveKit (a local HTTP server that
// records every Twirp call and answers GetParticipant from a script; nothing
// reaches a real LiveKit, the music bot's join goes to that fake too):
// - the webhook's stream-start notifications (a fresh screen-share
//   track_published verified with GetParticipant, the deliveries and
//   notifications written, notification_create, 503 on failures);
// - the voice access recheck after kick, ban, leave, member-role changes,
//   role deletion and role permission edits (voice_force_disconnect and the
//   leave fanout, the LiveKit removals);
// - the music routes with the caller in voice (the voice gate passes, the
//   bot's join fails against the fake; the audience frames). The bot's
//   audio against a real LiveKit is music-audio.mjs.
// Run once per server and diff.
// Usage: node contract/parity/voice-gaps.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { createHash, createHmac } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const b64url = (b) => Buffer.from(b).toString("base64url");

// Failing yt-dlp / ffmpeg stubs first on PATH (as music.mjs).
const stubs = join(tmpdir(), `hichat-parity-vgaps-${process.pid}`);
rmSync(stubs, { recursive: true, force: true });
mkdirSync(stubs, { recursive: true });
for (const tool of ["yt-dlp", "ffmpeg", "deno"]) writeFileSync(join(stubs, `${tool}.cmd`), "@exit /b 1\r\n");
process.env.PATH = `${stubs};${process.env.PATH}`;
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;
process.on("exit", () => rmSync(stubs, { recursive: true, force: true }));

// ---- protobuf for the fake's GetParticipant answers
const varint = (n) => { const o = []; while (n > 127) { o.push((n & 127) | 128); n >>>= 7; } o.push(n); return Buffer.from(o); };
const ld = (field, buf) => Buffer.concat([varint((field << 3) | 2), varint(buf.length), buf]);
const vi = (field, n) => Buffer.concat([varint(field << 3), varint(n)]);
const trackInfo = ([sid, type, source]) => Buffer.concat([ld(1, Buffer.from(sid)), vi(2, type), ld(3, Buffer.from("screen")), vi(9, source)]);
const participantInfo = (identity, tracks) => Buffer.concat([ld(1, Buffer.from("PA_x")), ld(2, Buffer.from(identity)), ...tracks.map((t) => ld(4, trackInfo(t)))]);
// Reads the identity (field 2) of a RoomParticipantIdentity body.
const fieldString = (buf, want) => {
  let i = 0;
  while (i < buf.length) {
    let tag = 0, shift = 0, b;
    do { b = buf[i++]; tag |= (b & 127) << shift; shift += 7; } while (b & 128);
    const field = tag >>> 3, wire = tag & 7;
    if (wire === 2) {
      let len = 0; shift = 0;
      do { b = buf[i++]; len |= (b & 127) << shift; shift += 7; } while (b & 128);
      if (field === want) return buf.subarray(i, i + len).toString();
      i += len;
    } else if (wire === 0) { do { b = buf[i++]; } while (b & 128); } else return null;
  }
  return null;
};

// ---- the fake LiveKit
const calls = [];
const rtc = [];
// identity -> { tracks: [[sid, type, source]] } | "notfound" | "fail"
const participants = new Map();
const fake = http.createServer((req, res) => {
  const chunks = [];
  req.on("data", (d) => chunks.push(d));
  req.on("end", () => {
    const body = Buffer.concat(chunks);
    if (req.url === "/metrics") { res.writeHead(200, { "Content-Type": "text/plain" }); res.end("go_goroutines 1\n"); return; }
    if (req.url.startsWith("/rtc")) { rtc.push(req.url.split("?")[0]); res.writeHead(404); res.end(); return; }
    calls.push({ method: req.method, path: req.url, type: req.headers["content-type"] ?? null, auth: req.headers.authorization ?? null,
      body: [...body].map((b) => (b >= 0x20 && b < 0x7f && b !== 0x3c ? String.fromCharCode(b) : `<${b.toString(16).padStart(2, "0")}>`)).join("") });
    if (req.url.endsWith("/GetParticipant")) {
      const identity = fieldString(body, 2);
      const p = participants.get(identity);
      if (p === "fail") { res.writeHead(500, { "Content-Type": "application/json" }); res.end(JSON.stringify({ code: "internal", msg: "boom" })); return; }
      if (!p || p === "notfound") { res.writeHead(404, { "Content-Type": "application/json" }); res.end(JSON.stringify({ code: "not_found", msg: "participant not found" })); return; }
      res.writeHead(200, { "Content-Type": "application/protobuf" });
      res.end(participantInfo(identity, p.tracks));
      return;
    }
    res.writeHead(200, { "Content-Type": "application/protobuf" });
    res.end();
  });
});
// The bot's signal connection: both servers dial it and fail here.
fake.on("upgrade", (req, socket) => { rtc.push(`upgrade ${req.url.split("?")[0]}`); socket.destroy(); });
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
const FAKE = `127.0.0.1:${fake.address().port}`;
const LK = `ws://${FAKE}`;
const LK_KEY = "devkey", LK_SECRET = "devsecret-0123456789abcdef0123456789";

const h = await open(exe, port);
const { q, call, anon, users, as } = h;

// ---- masking (as voice.mjs)
const inStrings = (s, f) => s.replace(/"(?:[^"\\]|\\.)*"/g, f);
const mask = (s) => s.split(FAKE).join("FAKE_LK")
  .replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
    (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,9})?$/.test(frac) ? "ok" : `frac${frac}`}]`))
  .replace(/"(?:[^"\\]|\\.)*"/g, (x) => x.replace(/\b[0-9a-f]{16}(\b|(?=_))/g, "HEX16").replace(/\b[0-9a-f]{64}\b/g, "HEX64"));
const anonAll = (s) => inStrings(s, (x) => anon(x.replace(/\b([0-9a-f]{16})_ss\b/g, (m, y) => `${anon(y)}_ss`)));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anonAll(JSON.stringify(v)))));
const claimsOf = (jwt) => {
  if (!jwt) return null;
  const [hd, c] = jwt.replace(/^Bearer /, "").split(".");
  try {
    const claims = JSON.parse(Buffer.from(c, "base64url"));
    for (const k of ["exp", "nbf", "iat"]) if (k in claims) claims[k] = typeof claims[k];
    return { header: JSON.parse(Buffer.from(hd, "base64url")), claims: norm(claims) };
  } catch { return "undecodable"; }
};
const takeCalls = () => calls.splice(0).map((c) => JSON.stringify(norm({ ...c, auth: claimsOf(c.auth) }))).sort();
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : norm(r.json?.data ?? null)];
const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u));

const out = {};
// E2EE material is random: its shape is kept.
const shape = (x) => (typeof x === "string" ? `${x.length}:${/^[A-Za-z0-9_-]*$/.test(x) ? "b64url" : "other"}` : x);
const ws = wsClients(h, port, { fix: (f) => {
  for (const k of ["passphrase", "key_context", "e2ee_passphrase", "e2ee_key_context"]) if (f.d && k in f.d) f.d[k] = shape(f.d[k]);
  return f;
} });
try {
  const names = ["owner", "alice", "bob", "carol", "dave", "erin", "frank", "gina", "hank", "ivan"];
  await h.register(names);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);

  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, SEND = 1 << 11, CONNECT = 64, SPEAK = 128, STREAM = 256, MANAGE_CHANNELS = 1, KICK = 1 << 3, BAN = 1 << 4, ROLES = 1 << 1;
  const EVERY = VIEW | SEND | SPEAK | STREAM;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("owner")}',NULL,${T},'${lk1}')`);
  const members = ["owner", "alice", "bob", "carol", "erin", "frank", "gina", "hank", "ivan"];
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${members.map((u) => `('s1','${id(u)}',1)`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${EVERY},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}),
     ('conn','s1','Connect','#00FF00',2,${VIEW | CONNECT},0,0,1,${T}), ('conn2','s1','Connect2','#00FFFF',3,${VIEW | CONNECT},0,0,1,${T}),
     ('mod','s1','Mod','#0000FF',5,${EVERY | CONNECT | MANAGE_CHANNELS | KICK | BAN | ROLES},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("alice")}','mod','s1'),
     ${members.filter((u) => u !== "owner").map((u) => `('${id(u)}','every','s1')`).join(",")},
     ${["bob", "carol", "erin", "frank", "hank", "ivan"].map((u) => `('${id(u)}','conn','s1')`).join(",")},('${id("gina")}','conn2','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T}), ('v2','s1','Games','voice',1,${T}), ('t1','s1','general','text',2,${T})`);
  // alice's friends: bob, carol (stream notifications off), dave (not a
  // member), hank; erin is blocked; ivan only has a pending request.
  const fr = (a, b, status, i) => `('fr${i}','${id(a)}','${id(b)}','${status}')`;
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${[fr("alice", "bob", "accepted", 1), fr("carol", "alice", "accepted", 2), fr("alice", "dave", "accepted", 3),
    fr("hank", "alice", "accepted", 4), fr("alice", "erin", "accepted", 5), fr("erin", "alice", "blocked", 6), fr("ivan", "alice", "pending", 7)].join(",")}`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("alice")}','{"privacy":{"shareStreamUpdates":true}}'),
     ('${id("carol")}','{"notifications":{"streamNotifications":false}}')`);
  // Music: a paused queue on v1, loaded at the second restart.
  const track = (qid, vid, title) => ({ queue_item_id: qid, video_id: vid, title, duration_seconds: 215,
    url: `https://www.youtube.com/watch?v=${vid}`, requested_by_user_id: id("alice"), requested_by_name: "alice" });
  const Q1 = "11111111-1111-4111-8111-111111111111", Q2 = "22222222-2222-4222-8222-222222222222";
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES
     ('v1','s1','${JSON.stringify([track(Q1, "aaaaaaaaaaa", "First"), track(Q2, "bbbbbbbbbbb", "Second")])}','all',7)`);
  await h.restart({ LIVEKIT_URL: LK, LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET });
  takeCalls();
  await sleep(500);

  // ---- everyone in voice
  const c = {};
  for (const u of members) { c[u] = await ws.open(u); await sleep(300); }
  await ws.drain(c, 800);
  for (const u of ["alice", "bob", "carol", "erin", "frank", "gina", "hank"]) {
    c[u].send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } });
    await sleep(500);
  }
  out.joins = await ws.step(c, 1000);
  c.alice.send({ op: "voice_state_update_request", d: { is_streaming: true } });
  out.aliceStreams = await ws.step(c, 800);
  out.joinCalls = takeCalls();

  // ---- webhook stream start
  const hook = async (body) => {
    const now = Math.floor(Date.now() / 1000);
    const claims = { iss: LK_KEY, nbf: now - 5, exp: now + 300, sha256: createHash("sha256").update(body).digest("base64") };
    const unsigned = `${b64url(JSON.stringify({ alg: "HS256", typ: "JWT" }))}.${b64url(JSON.stringify(claims))}`;
    const jwt = `${unsigned}.${createHmac("sha256", LK_SECRET).update(unsigned).digest("base64url")}`;
    const r = await fetch(`http://127.0.0.1:${port}/api/livekit/webhook`, { method: "POST", headers: { "Content-Type": "application/webhook+json", Authorization: jwt }, body });
    return [r.status, await r.text()];
  };
  const published = (identity, track, createdAt = Math.floor(Date.now() / 1000)) => JSON.stringify({ event: "track_published", room: { name: "s1:v1", sid: "RM_1" },
    participant: { identity, sid: "PA_1" }, track, id: "EV_x", createdAt: String(createdAt) });
  const screen = (sid) => ({ sid, type: "VIDEO", source: "SCREEN_SHARE", name: "screen" });
  const stage = async (name, body) => {
    out[name] = { answer: await hook(body) };
    await sleep(400);
    out[name].calls = takeCalls();
    out[name].frames = await ws.step(c, 500);
  };
  const rows = () => ({
    deliveries: norm(q(`SELECT d.publication_id, r.username, a.username, d.notification_id IS NOT NULL FROM stream_start_deliveries d JOIN users r ON r.id=d.recipient_id JOIN users a ON a.id=d.actor_id ORDER BY r.username, d.publication_id`).split("\n")).sort(),
    notifications: norm(q(`SELECT u.username, n.kind, n.actor_id, n.server_id, n.channel_id, n.payload, n.read_at FROM notifications n JOIN users u ON u.id=n.user_id ORDER BY u.username, n.created_at`).split("\n")),
    prefs: norm(q(`SELECT u.username, p.data FROM user_preferences p JOIN users u ON u.id=p.user_id ORDER BY u.username`).split("\n")),
  });
  participants.set(id("alice"), { tracks: [["TR_mic", 0, 2], ["TR_1", 1, 3]] });
  participants.set(`${id("alice")}_ss`, "notfound");
  await stage("streamStart", published(id("alice"), screen("TR_1")));
  out.rowsAfterStart = rows();
  await stage("streamReplay", published(id("alice"), screen("TR_1")));
  await stage("streamStale", published(id("alice"), screen("TR_9"), Math.floor(Date.now() / 1000) - 600));
  await stage("streamFuture", published(id("alice"), screen("TR_9"), Math.floor(Date.now() / 1000) + 3600));
  await stage("streamCamera", published(id("alice"), { sid: "TR_c", type: "VIDEO", source: "CAMERA" }));
  await stage("streamAudio", published(id("alice"), { sid: "TR_a", type: "AUDIO", source: "SCREEN_SHARE_AUDIO" }));
  await stage("streamNoSid", published(id("alice"), { type: "VIDEO", source: "SCREEN_SHARE" }));
  await stage("streamNotInVoice", published(id("dave"), screen("TR_d")));
  await stage("streamNoTrack", JSON.stringify({ event: "track_published", room: { name: "s1:v1" }, participant: { identity: id("alice") }, createdAt: String(Math.floor(Date.now() / 1000)) }));
  // Not visible: neither participant carries the track.
  await stage("streamNotVisible", published(id("alice"), screen("TR_2")));
  // The native share's `_ss` participant carries it.
  participants.set(`${id("alice")}_ss`, { tracks: [["TR_3", 1, 3]] });
  await stage("streamNative", published(`${id("alice")}_ss`, screen("TR_3")));
  // The main participant is missing.
  participants.set(id("alice"), "notfound");
  await stage("streamMainMissing", published(id("alice"), screen("TR_4")));
  // A LiveKit error.
  participants.set(id("alice"), "fail");
  await stage("streamLiveKitError", published(id("alice"), screen("TR_5")));
  participants.set(id("alice"), { tracks: [["TR_6", 1, 3]] });
  // The actor is muted from streaming in the channel... not: a server
  // with more than 200 members is skipped; here the pref turns off.
  q(`UPDATE user_preferences SET data='{"privacy":{"shareStreamUpdates":false}}' WHERE user_id='${id("alice")}'`);
  await stage("streamNoConsent", published(id("alice"), screen("TR_6")));
  q(`UPDATE user_preferences SET data='{"privacy":{"shareStreamUpdates":true}}' WHERE user_id='${id("alice")}'`);
  q(`UPDATE user_preferences SET data='{"notifications":null}' WHERE user_id='${id("bob")}'`);
  participants.set(id("alice"), { tracks: [["TR_7", 1, 3]] });
  await stage("streamBobOff", published(id("alice"), screen("TR_7")));
  out.rowsAfterStream = rows();
  out.appLogs = norm(q(`SELECT level, category, message FROM app_logs WHERE metadata NOT LIKE '%"component"%' AND category <> 'ws' ORDER BY level, message`).split("\n"));

  // ---- music with the caller in voice (alice: Speak + ManageChannels)
  const M = (ch, rest) => `/api/servers/s1/channels/${ch}/music/${rest}`;
  const musicStep = async (name, method, path, body, u = "alice") => {
    out.music[name] = sum(await send(method, path, body, u));
    out.music[`${name}Frames`] = await ws.step(c, 600);
  };
  out.music = {};
  await musicStep("state", "GET", M("v1", "state"));
  await musicStep("skip", "POST", M("v1", "skip"));
  await musicStep("pause", "POST", M("v1", "pause"));
  await musicStep("resume", "POST", M("v1", "resume"));
  await musicStep("seek", "POST", M("v1", "seek"), { seconds: 30 });
  await musicStep("repeat", "PUT", M("v1", "repeat"), { mode: "one" });
  await musicStep("shuffleWrong", "POST", M("v1", "shuffle"), { expected_revision: 3 });
  await musicStep("reorder", "PUT", M("v1", "queue"), { queue_item_ids: [Q2, Q1], expected_revision: 7 });
  await musicStep("remove", "DELETE", M("v1", `queue/${Q1}?revision=8`));
  await musicStep("otherChannel", "POST", M("v2", "skip"));
  await musicStep("notInVoiceViewer", "POST", M("v1", "skip"), undefined, "ivan");
  await musicStep("search", "GET", M("v1", "search?q=hello"));
  // Restore joins the bot for the paused queue: both servers dial the fake
  // LiveKit and fail there.
  await musicStep("restore", "POST", M("v1", "restore"));
  await sleep(1500);
  out.music.restoreLateFrames = await ws.step(c, 600);
  await musicStep("stateAfterRestore", "GET", M("v1", "state"));
  await musicStep("adopt", "POST", M("v1", "control-session"));
  // Protocol 2 edits on the adopted channel: their broadcasts go to the
  // voice audience (the v1 members in voice), not to owner or ivan.
  const S = q(`SELECT session_id FROM music_control_heads WHERE channel_id='v1'`);
  const rid = (n) => `9999999${n}-9999-4999-8999-999999999999`;
  const rev = () => Number(q(`SELECT revision FROM music_control_heads WHERE channel_id='v1'`));
  const p2 = (n, r, extra) => ({ session_id: S, request_id: rid(n), expected_revision: r ?? rev(), ...extra });
  await musicStep("p2Reorder", "PUT", M("v1", "queue"), p2(1, 7, { queue_item_ids: [Q2, Q1] }));
  await musicStep("p2ReorderReplay", "PUT", M("v1", "queue"), p2(1, 7, { queue_item_ids: [Q2, Q1] }));
  await musicStep("p2Repeat", "PUT", M("v1", "repeat"), p2(2, null, { mode: "one" }));
  await musicStep("p2Shuffle", "POST", M("v1", "shuffle"), p2(3));
  await musicStep("p2Stale", "POST", M("v1", "shuffle"), p2(4, rev() - 1));
  await musicStep("p2Remove", "DELETE", M("v1", `queue/${Q1}?session_id=${S}&request_id=${rid(5)}&expected_revision=${rev()}`));
  await musicStep("p2SkipEmpty", "POST", M("v1", "skip"), p2(6, null, { expected_queue_item_id: null }));
  await musicStep("p2NotInVoice", "POST", M("v1", "shuffle"), p2(7), "owner");
  await musicStep("p2StopByMod", "POST", M("v1", "stop"), p2(8));
  await musicStep("stateEnd", "GET", M("v1", "state"));
  out.music.rows = norm(q(`SELECT channel_id, revision, repeat_mode, queue_json FROM music_sessions ORDER BY channel_id`).split("\n"));
  out.music.heads = norm(q(`SELECT channel_id, revision FROM music_control_heads ORDER BY channel_id`).split("\n"));
  // The fake LiveKit's Twirp calls.
  out.music.calls = takeCalls();
  // Each server's SDK dials the fake's signal endpoint once and then asks
  // its validate route why that failed. The paths are the SDKs' own (Go's
  // lksdk: /rtc; the Rust SDK: /rtc/v1), so they go to stderr.
  if (rtc.length) process.stderr.write(`rtc dials: ${rtc.join(", ")}\n`);
  rtc.length = 0;

  // ---- the voice access recheck
  const recheck = async (name, method, path, body, u = "owner") => {
    out.recheck[name] = sum(await send(method, path, body, u));
    out.recheck[`${name}Frames`] = await ws.step(c, 1200);
    out.recheck[`${name}Calls`] = takeCalls();
    out.recheck[`${name}States`] = norm(JSON.parse((await send("GET", "/api/servers/s1/voice/states", undefined, "owner")).text)?.data?.map((s) => s.user_id) ?? null)?.sort() ?? null;
  };
  out.recheck = {};
  await recheck("kickErin", "DELETE", `/api/servers/s1/members/${id("erin")}`);
  await recheck("banCarol", "POST", `/api/servers/s1/members/${id("carol")}/ban`, { reason: "x" });
  await recheck("bobLeaves", "POST", "/api/servers/s1/leave", "", "bob");
  await recheck("frankRoles", "PATCH", `/api/servers/s1/members/${id("frank")}/roles`, { role_ids: ["every"] });
  await recheck("deleteConn2", "DELETE", "/api/servers/s1/roles/conn2");
  await recheck("renameConn", "PATCH", "/api/servers/s1/roles/conn", { name: "Renamed" });
  await recheck("patchConn", "PATCH", "/api/servers/s1/roles/conn", { permissions: VIEW });
  out.recheck.audit = norm(q(`SELECT event_type, metadata FROM audit_logs ORDER BY event_type, metadata`).split("\n"));
  // The metrics poller's history rows depend on timing.
  out.tables = h.tables().replace(/runtime_telemetry=\d+,/, "").replace(/livekit_metrics_history=\d+,/, "");
} catch (e) {
  out.error = String(e.stack ?? e);
}
ws.closeAll();
fake.close();
h.done(out);
