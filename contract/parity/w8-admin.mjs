// Three admin and account details on a fresh database, with a fake Resend
// API and a fake LiveKit on this machine (nothing leaves 127.0.0.1):
// - the platform-ban notice e-mail: when it is sent (a reason, an address
//   and a configured sender), the request the provider receives, and a
//   failed send (the ban stands, one service.admin_user error row); the
//   hard-delete and server-delete notices' failure rows ride along;
// - the admin user and server lists while users sit in voice channels:
//   last_activity is "now" (Go's "2006-01-02 15:04:05" form) for a user in
//   voice and for a server whose channel holds a voice session, the stored
//   value otherwise, also once the channel row is gone and after a leave;
// - AnonymizeMusicRequester after account deletion and application removal:
//   the music_bot_state each voice audience receives, what the state route
//   and the stored queues show afterwards, and after a restart;
// - the order of what a retirement sends: each socket's group_dm_refresh and
//   music_bot_state frames are compared in arrival order, and so are its
//   voice frames. The two kinds are listed apart: Go hands voice frames to
//   its fan-out worker (voice_state_fanout.go), so where a leave lands
//   between the other two is timing on Go itself. What Go fixes is that
//   the voice session is gone when the request is answered; the reads
//   right after a ban and a deletion check that;
// - the five-second limits of the privacy publication, with the channels
//   table locked while an account with tracks in two queues is deleted.
// Run once per server and diff. The run ends with exit code 1 and a
// `preconditionsFailed` list when a voice or music precondition did not
// hold (nobody in voice, no "now" in the lists, no music_bot_state, no
// lock): a diff of two such runs proves nothing.
// Usage: node contract/parity/w8-admin.mjs <server-exe> <port>
// The fakes listen on <port>+4 (Resend) and <port>+8 (LiveKit).
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Failing yt-dlp / ffmpeg stubs first on PATH (as music.mjs): no music
// command here may start a real tool.
const stubs = join(tmpdir(), `hichat-parity-w8-admin-${process.pid}`);
rmSync(stubs, { recursive: true, force: true });
mkdirSync(stubs, { recursive: true });
for (const tool of ["yt-dlp", "ffmpeg", "deno"]) writeFileSync(join(stubs, `${tool}.cmd`), "@exit /b 1\r\n");
process.env.PATH = `${stubs};${process.env.PATH}`;
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;
for (const k of ["RESEND_API_KEY", "RESEND_FROM", "RESEND_BASE_URL"]) delete process.env[k];
process.on("exit", () => rmSync(stubs, { recursive: true, force: true }));

// ---- the fake Resend API: the answer follows a marker in the reason.
const mails = [];
const resend = http.createServer((req, res) => {
  const chunks = [];
  req.on("data", (c) => chunks.push(c));
  req.on("end", () => {
    const body = Buffer.concat(chunks).toString("utf8");
    mails.push({ method: req.method, url: req.url, body, headers: req.headers, raw: req.rawHeaders });
    const json = (status, obj, extra = {}) => { res.writeHead(status, { "Content-Type": "application/json", ...extra }); res.end(JSON.stringify(obj)); };
    if (body.includes("fail500")) return json(500, { statusCode: 500, name: "application_error", message: "boom" });
    if (body.includes("fail422")) return json(422, { statusCode: 422, name: "validation_error", message: "Invalid `to` field" });
    if (body.includes("fail429")) return json(429, { statusCode: 429, name: "rate_limit_exceeded", message: "Too many requests" },
      { "ratelimit-limit": "2", "ratelimit-remaining": "0", "ratelimit-reset": "1", "retry-after": "1" });
    if (body.includes("failtext")) { res.writeHead(503, { "Content-Type": "text/plain" }); return res.end("down for maintenance"); }
    if (body.includes("noid")) return json(200, {});
    // 2xx answers resend-go cannot decode into {id string}, and three it can.
    const raw = (text, type = "application/json") => { res.writeHead(200, { "Content-Type": type }); res.end(text); };
    if (body.includes("ok2xxempty")) return raw("");
    if (body.includes("ok2xxtext")) return raw("ok", "text/plain");
    if (body.includes("ok2xxtyped")) return raw('{"id":5}');
    if (body.includes("ok2xxcut")) return raw('{"id":');
    if (body.includes("ok2xxarray")) return raw("[]");
    if (body.includes("ok2xxnull")) return raw("null");
    if (body.includes("ok2xxtrail")) return raw('{"id":"re_trail"} trailing');
    return json(200, { id: `re_${mails.length}` });
  });
});
await new Promise((r) => resend.listen(Number(port) + 4, "127.0.0.1", r));

// ---- the fake LiveKit: every Twirp call answers an empty message.
const livekit = http.createServer((req, res) => {
  req.on("data", () => {});
  req.on("end", () => {
    if (req.url === "/metrics") { res.writeHead(200, { "Content-Type": "text/plain" }); res.end("go_goroutines 1\n"); return; }
    if (req.url.startsWith("/rtc")) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { "Content-Type": "application/protobuf" });
    res.end();
  });
});
livekit.on("upgrade", (req, socket) => socket.destroy());
await new Promise((r) => livekit.listen(Number(port) + 8, "127.0.0.1", r));
const ENV = {
  RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test", RESEND_BASE_URL: `http://127.0.0.1:${resend.address().port}/`,
  LIVEKIT_URL: `ws://127.0.0.1:${livekit.address().port}`, LIVEKIT_API_KEY: "devkey", LIVEKIT_API_SECRET: "devsecret-0123456789abcdef0123456789",
};

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
// What must hold for the voice and music parts to compare anything.
const failed = [];
const need = (ok, what) => { if (!ok) failed.push(what); };
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? "<no data>" : JSON.parse(anon(JSON.stringify(r.json.data)))), r.text.endsWith("\n")];
const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u));

// One received mail: the request line, the headers resend-go sets and their
// order, the body's fields, and the whole body by hash and by its Reason
// paragraph.
const takeMails = () => mails.splice(0).map((m) => {
  let j = null; try { j = JSON.parse(m.body); } catch {}
  const reason = /font-size:15px;line-height:1\.6;margin:0;">([^]*?)<\/p>/.exec(j?.html ?? "")?.[1] ?? null;
  return {
    method: m.method, url: m.url, authorization: m.headers.authorization ?? null, contentType: m.headers["content-type"] ?? null,
    accept: m.headers.accept ?? null, userAgent: m.headers["user-agent"] ?? null, idempotencyKey: m.headers["idempotency-key"] ?? null,
    acceptEncoding: m.headers["accept-encoding"] ?? null, transferEncoding: m.headers["transfer-encoding"] ?? null, contentLength: m.headers["content-length"] ?? null,
    // Header names in the order sent. "Connection: close" is the Rust
    // client's own (one connection per request; email-notify-export.md).
    headerOrder: m.raw.filter((_, i) => i % 2 === 0).map((k) => k.toLowerCase()).filter((k) => k !== "connection" && k !== "host"),
    keys: j ? Object.keys(j) : null, from: j?.from ?? null, to: j?.to ?? null, subject: j?.subject ?? null, reason,
    title: /<h2[^>]*>([^<]*)<\/h2>/.exec(j?.html ?? "")?.[1] ?? null,
    htmlBytes: j?.html ? Buffer.byteLength(j.html) : null, endsWithNewline: m.body.endsWith("\n"),
    sha256: createHash("sha256").update(m.body).digest("hex"),
  };
});
// The app_logs rows of the admin services and the music bot since a marker.
const logRows = (since) => JSON.parse(anon(q(`SELECT coalesce(json_agg(t ORDER BY t.component, t.message, t.metadata), '[]') FROM (
  SELECT level, category, user_id, server_id, message, metadata, request_id, event_code, component, error_kind, occurrence_count
  FROM app_logs WHERE created_at > '${since}'::timestamptz AND component IN ('service.admin_user','service.admin_server','service.musicbot')) t`) || "[]"));
const marker = () => q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);

// last_activity by shape: Go's voice form within ten seconds of now is
// "NOW"; a stored value is RFC 3339 (seeded 2025 dates shown as written).
const activity = (v) => {
  if (v === undefined) return "<absent>";
  if (v === null) return null;
  if (/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(v)) {
    const age = Math.abs(Date.now() - Date.parse(`${v.replace(" ", "T")}Z`));
    return age < 10000 ? "NOW[2006-01-02 15:04:05]" : `STALE[${v}]`;
  }
  const m = /^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)$/.exec(v);
  if (!m) return `OTHER[${v}]`;
  return v.startsWith("2025-") ? v : `TS[${m[3]},${/^(\.\d{0,5}[1-9])?$/.test(m[2] ?? "") ? "ok" : `frac${m[2]}`}]`;
};
const name = (uid) => Object.entries(users).find(([, u]) => u.id === uid)?.[0] ?? uid;
const userList = (r) => (Array.isArray(r.json?.data) ? r.json.data.map((u) => ({ ...u, id: name(u.id), created_at: activity(u.created_at), last_activity: activity(u.last_activity) })) : sum(r));
const serverList = (r) => (Array.isArray(r.json?.data) ? r.json.data.map((s) => ({ ...s, owner_id: name(s.owner_id), livekit_instance_id: s.livekit_instance_id === null ? null : "lk", created_at: activity(s.created_at), last_activity: activity(s.last_activity) })) : sum(r));
const lists = async () => ({ users: userList(await send("GET", "/api/admin/users", undefined, "root")), servers: serverList(await send("GET", "/api/admin/servers", undefined, "root")) });
const isNow = (x) => String(x?.last_activity).startsWith("NOW");
// Who the lists show as active now.
const activeNow = async () => {
  const l = await lists();
  const pick = (rows) => (rows.every((x) => x && typeof x === "object" && !Array.isArray(x)) ? rows.filter(isNow).map((x) => x.id).sort() : rows);
  return { users: pick(l.users), servers: pick(l.servers) };
};
const voiceStates = async () => (await send("GET", "/api/servers/s1/voice/states", undefined, "owner")).json?.data?.map((s) => `${name(s.user_id)}@${s.channel_id}`).sort() ?? null;
const has = (frames, op) => Array.isArray(frames) && frames.some((f) => JSON.parse(f).op === op);

const out = {};
const ws = wsClients(h, port);
try {
  const names = ["root", "mod", "owner", "alice", "bob", "carol", "dave", "erin", "frank", "gina", "hank", "ivan", "early",
    "lis1", "lis2", "idle", "gone", "plain", "boss", "bot1", "victim", "sowner", "vban", "slow", "dec1", "dec2", "dec3", "dec4", "dec5", "dec6", "dec7"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`UPDATE users SET is_platform_admin=1 WHERE id IN ('${id("root")}','${id("mod")}')`);

  // ---------------------------------------------------------------- e-mail off
  // No RESEND_* yet: a ban with a reason sends nothing.
  const ban = async (u, body, by = "root") => sum(await send("POST", `/api/admin/users/${typeof u === "string" && users[u] ? id(u) : u}/ban`, body, by));
  out.banMailOff = await ban("early", { reason: "No sender configured" });
  out.banMailOffRow = q(`SELECT is_platform_banned, platform_ban_reason FROM users WHERE id='${id("early")}'`);
  out.mailsOff = takeMails();

  // ---------------------------------------------------------------- seeds
  const VIEW = 1 << 12, SEND = 1 << 11, CONNECT = 64, SPEAK = 128, STREAM = 256;
  const EVERY = VIEW | SEND | CONNECT | SPEAK | STREAM;
  q(`UPDATE users SET email=NULL WHERE id='${id("dave")}'`);
  q(`UPDATE users SET email='' WHERE id='${id("erin")}'`);
  q(`UPDATE users SET is_bot=1, owner_user_id='${id("boss")}', display_name='Bot One' WHERE id='${id("bot1")}'`);
  q(`UPDATE users SET display_name='Gone Name' WHERE id='${id("gone")}'`);
  await h.restart(ENV);
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`);
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES
     ('s1','Main','${id("owner")}',NULL,TIMESTAMPTZ '2025-03-04 10:11:12+00','${lk1}'),
     ('s2','Second','${id("owner")}',NULL,TIMESTAMPTZ '2025-03-05 10:11:12+00','${lk1}'),
     ('s3','Quiet','${id("owner")}',NULL,TIMESTAMPTZ '2025-03-06 10:11:12+00',NULL),
     ('s4','Doomed <&>','${id("sowner")}',NULL,TIMESTAMPTZ '2025-03-07 10:11:12+00',NULL)`);
  const members = ["owner", "alice", "bob", "frank", "gina", "hank", "ivan", "lis1", "lis2", "idle", "gone", "plain", "boss", "bot1", "vban", "slow"];
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${members.map((u) => `('s1','${id(u)}',1)`).join(",")},
     ('s2','${id("owner")}',1),('s2','${id("hank")}',1),('s3','${id("owner")}',1),('s4','${id("sowner")}',1)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every1','s1','@everyone','#99AAB5',0,${EVERY},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}),
     ('every2','s2','@everyone','#99AAB5',0,${EVERY},1,0,0,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('every3','s3','@everyone','#99AAB5',0,${EVERY},1,0,0,${T}), ('owner3','s3','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),('${id("owner")}','owner3','s3'),
     ${members.filter((u) => u !== "owner").map((u) => `('${id(u)}','every1','s1')`).join(",")},('${id("hank")}','every2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T}), ('v2','s1','Games','voice',1,${T}),
     ('t1','s1','general','text',2,${T}), ('w1','s2','Second voice','voice',0,${T}), ('x1','s3','Quiet voice','voice',0,${T}), ('t3','s3','quiet','text',1,${T})`);
  // Stored activity: a message in s3 and one by ivan; frank's and s3's
  // last voice activity.
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t3','${id("ivan")}','hi',TIMESTAMPTZ '2025-04-01 08:00:00.5+00')`);
  q(`UPDATE users SET last_voice_activity=TIMESTAMPTZ '2025-05-01 09:00:00+00' WHERE id='${id("frank")}'`);
  q(`UPDATE servers SET last_voice_activity=TIMESTAMPTZ '2025-05-02 09:00:00.25+00' WHERE id='s3'`);
  // Paused music queues, loaded at the next start: v1 holds a track the
  // application requested; v2 one each by gone, bob and the application.
  // slow has a track in both.
  const track = (qid, vid, title, who, shown, extra = {}) => ({ queue_item_id: qid, video_id: vid, title, ...extra, duration_seconds: 215,
    url: `https://www.youtube.com/watch?v=${vid}`, requested_by_user_id: id(who), requested_by_name: shown });
  const Q = ["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222", "33333333-3333-4333-8333-333333333333",
    "44444444-4444-4444-8444-444444444444", "55555555-5555-4555-8555-555555555555", "66666666-6666-4666-8666-666666666666",
    "77777777-7777-4777-8777-777777777777"];
  for (const x of Q) h.label(x);
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES
     ('v1','s1','${JSON.stringify([track(Q[0], "aaaaaaaaaaa", "By the app", "bot1", "Bot One"), track(Q[1], "bbbbbbbbbbb", "By alice", "alice", "alice"),
       track(Q[5], "fffffffffff", "By slow", "slow", "slow")])}','off',3),
     ('v2','s1','${JSON.stringify([track(Q[2], "ccccccccccc", "By gone <&>", "gone", "Gone Name", { artist: "Band" }), track(Q[3], "ddddddddddd", "By bob", "bob", "bob"),
       track(Q[4], "eeeeeeeeeee", "By the app too", "bot1", "Bot One"), track(Q[6], "ggggggggggg", "By slow too", "slow", "slow")])}','all',7)`);
  await h.restart(ENV);
  await sleep(1500);
  const since = marker();

  // ---------------------------------------------------------------- the ban notice
  out.banNotAdmin = await ban("alice", { reason: "x" }, "bob");
  out.banSelf = await ban("root", { reason: "x" });
  out.banMissing = await ban("nobody", { reason: "x" });
  out.banAdmin = await ban("mod", { reason: "x" });
  out.banBadBody = await ban("alice", "{");
  out.mailsRefused = takeMails();
  out.banReason = await ban("alice", { reason: "Broke <rules> & \"more\" — 'twice' ✓" });
  out.mailsReason = takeMails();
  out.banAgain = await ban("alice", { reason: "again" });
  out.banNoReason = await ban("bob", {});
  out.banEmptyReason = await ban("carol", { reason: "", delete_messages: true });
  out.banNoAddress = await ban("dave", { reason: "has no address" });
  out.mailsNone = takeMails();
  out.banEmptyAddress = await ban("erin", { reason: "empty address" });
  out.mailsEmptyAddress = takeMails();
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m2','t1','${id("frank")}','bye',${T})`);
  out.banDeleteMessages = await ban("frank", { reason: "spam, messages removed\nline two", delete_messages: true });
  out.mailsDeleteMessages = takeMails();
  out.frankMessages = q(`SELECT count(*) FROM messages WHERE user_id='${id("frank")}'`);
  // A reason the provider answers with a failure: the ban still stands.
  out.banFail500 = await ban("gina", { reason: "fail500 provider error" });
  out.banFail422 = await ban("hank", { reason: "fail422 provider validation" });
  out.banFail429 = await ban("ivan", { reason: "fail429 provider rate limit" });
  out.banFailText = await ban("idle", { reason: "failtext provider down" });
  out.banNoId = await ban("plain", { reason: "noid answer without an id" });
  out.mailsFailing = takeMails();
  out.bannedRows = q(`SELECT string_agg(username || ':' || is_platform_banned || ':' || platform_ban_reason, ' | ' ORDER BY username) FROM users
     WHERE username IN ('alice','bob','carol','dave','erin','frank','gina','hank','ivan','idle','plain')`);
  // The sibling notices' failure rows.
  out.hardDeleteMailFails = sum(await send("DELETE", `/api/admin/users/${id("victim")}`, { reason: "fail500 on delete" }, "root"));
  out.serverDeleteMailFails = sum(await send("DELETE", `/api/admin/servers/s4`, { reason: "fail500 on server delete" }, "root"));
  out.mailsDeletes = takeMails();
  await sleep(2500);
  out.mailLogRows = logRows(since);
  // 2xx answers that do not decode: the ban stands and Go logs the JSON
  // decoder's own text (EOF, unexpected EOF, invalid character ..., json:
  // cannot unmarshal ...). null, and a value followed by more text, decode.
  const since2 = marker();
  const kinds = ["ok2xxempty", "ok2xxtext", "ok2xxtyped", "ok2xxcut", "ok2xxarray", "ok2xxnull", "ok2xxtrail"];
  out.undecodable2xx = { bans: {} };
  for (const [i, k] of kinds.entries()) out.undecodable2xx.bans[k] = await ban(`dec${i + 1}`, { reason: `${k} answer` });
  out.undecodable2xx.mails = takeMails().length;
  await sleep(2500);
  out.undecodable2xx.logRows = logRows(since2).map((r) => JSON.stringify(r)).sort();
  // Unban everyone but alice: the voice and music parts need them.
  for (const u of ["bob", "frank", "gina", "hank", "ivan", "idle", "plain"]) await send("DELETE", `/api/admin/users/${id(u)}/ban`, undefined, "root");
  for (const u of ["bob", "frank", "gina", "hank", "ivan", "idle", "plain"]) {
    const r = await call("POST", "/api/auth/login", JSON.stringify({ username: u, password: "password123" }), { "X-Forwarded-For": `198.51.100.${names.indexOf(u) + 1}` });
    users[u].token = r.json?.data?.access_token ?? users[u].token;
  }
  takeMails();

  // ---------------------------------------------------------------- lists and voice
  out.listsNotAdmin = { users: sum(await send("GET", "/api/admin/users", undefined, "bob")), servers: sum(await send("GET", "/api/admin/servers", undefined, "bob")) };
  out.listsNobodyInVoice = await lists();
  const c = {};
  for (const u of ["bob", "hank", "lis1", "lis2", "idle", "owner"]) { c[u] = await ws.open(u); await sleep(200); }
  await ws.drain(c, 600);
  const join = async (u, channel) => { c[u].send({ op: "voice_join", d: { channel_id: channel, is_muted: false, is_deafened: false } }); await sleep(700); };
  await join("lis1", "v1");
  await join("lis2", "v2");
  await join("hank", "w1");
  await ws.drain(c, 800);
  out.voiceStates = await voiceStates();
  need(["lis1@v1", "lis2@v2"].every((x) => out.voiceStates?.includes(x)), "lis1 and lis2 are in voice");
  // lis1, lis2 and hank are in voice: they, s1 and s2 are active now.
  out.listsInVoice = await lists();
  need(["lis1", "lis2", "hank"].every((u) => out.listsInVoice.users.some((x) => x?.id === u && isNow(x))), "the user list shows the three voice users as active now");
  need(["s1", "s2"].every((sv) => out.listsInVoice.servers.some((x) => x?.id === sv && isNow(x))), "the server list shows s1 and s2 as active now");
  // The channel row of hank's session is gone: its server is no longer
  // resolved, hank himself still counts.
  q(`DELETE FROM channels WHERE id='w1'`);
  out.listsChannelGone = await lists();
  // lis1 leaves: one listener is left in s1.
  c.lis1.send({ op: "voice_leave", d: {} });
  await sleep(1200);
  out.listsAfterLeave = await lists();
  await join("lis1", "v1");
  await ws.drain(c, 800);

  // Each socket's frames in the order they arrived, not sorted: Go queues
  // group_dm_refresh and music_bot_state from the request's own goroutine,
  // so their order is part of the behaviour. The voice frames of the same
  // wait are kept apart in `voiceFrames` (see the head of this file).
  const DIRECT = new Set(["group_dm_refresh", "music_bot_state", "music_bot_error"]);
  const VOICE = new Set(["voice_state_update", "screen_share_viewer_update"]);
  let voiceFrames = {};
  const step = async (wait = 1500) => {
    await sleep(wait);
    const r = {};
    voiceFrames = {};
    for (const [u, client] of Object.entries(c)) {
      const all = client.take().map((f) => { const g = structuredClone(f); g.seq = "N"; return [f.op, anon(JSON.stringify(g))]; });
      r[u] = all.filter(([op]) => DIRECT.has(op)).map(([, f]) => f);
      voiceFrames[u] = all.filter(([op]) => VOICE.has(op)).map(([, f]) => f);
    }
    return r;
  };
  // A socket outside `c`: its own frames race with its close on Go.
  const sit = async (u, channel) => {
    const client = await ws.open(u);
    await sleep(200);
    client.send({ op: "voice_join", d: { channel_id: channel, is_muted: false, is_deafened: false } });
    await sleep(700);
    await ws.drain(c, 800);
    return client;
  };

  // ---------------------------------------------------------------- a ban in voice
  // The banned user's voice session ends before the answer: the others
  // have the leave frame and the next list read no longer shows the user
  // as active.
  const vb = await sit("vban", "v1");
  out.voiceStatesBeforeBan = await voiceStates();
  need(out.voiceStatesBeforeBan?.includes("vban@v1"), "vban is in voice before the ban");
  out.banInVoice = await ban("vban", {});
  out.activeAfterBan = await activeNow();
  out.voiceStatesRightAfterBan = await voiceStates();
  out.framesBanInVoice = await step();
  out.voiceFramesBanInVoice = voiceFrames;
  need(has(voiceFrames.lis1, "voice_state_update"), "the ban's voice leave reached lis1");
  out.banInVoiceSocket = vb.closed;

  // ---------------------------------------------------------------- music requester retirement
  const state = async (ch, u = "owner") => sum(await send("GET", `/api/servers/s1/channels/${ch}/music/state`, undefined, u));
  const queues = () => anon(q(`SELECT string_agg(channel_id || '=' || queue_json || '#' || repeat_mode || '#' || revision, ' | ' ORDER BY channel_id) FROM music_sessions`));
  out.musicBefore = { v1: await state("v1"), v2: await state("v2"), byListener: await state("v2", "lis2"), queues: queues() };
  await step(300);
  // An account with no queued track: only the group refresh goes out.
  out.deleteIdle = sum(await send("POST", "/api/users/me/delete", { expected_user_id: id("idle"), password: "password123", confirm: true, confirm_text: "DELETE" }, "idle"));
  out.framesDeleteIdle = await step();
  // A refused deletion and a refused removal publish nothing and leave
  // the names alone.
  out.deleteGoneWrongPassword = sum(await send("POST", "/api/users/me/delete", { expected_user_id: id("gone"), password: "wrong-password", confirm: true, confirm_text: "DELETE" }, "gone"));
  out.removeAppWrongPassword = sum(await send("POST", `/api/bots/${id("bot1")}/remove`,
    { expected_user_id: id("boss"), expected_application_id: id("bot1"), password: "wrong-password", confirm: true, confirm_text: "REMOVE" }, "boss"));
  out.removeAppByStranger = sum(await send("POST", `/api/bots/${id("bot1")}/remove`,
    { expected_user_id: id("owner"), expected_application_id: id("bot1"), password: "password123", confirm: true, confirm_text: "REMOVE" }, "owner"));
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.framesRefused = await step();
  out.musicAfterRefused = { v2: await state("v2"), queues: queues() };
  // gone requested a track in v2 and sits in it: the server sees the leave
  // first, then the group refresh, then v2's audience gets the tombstoned
  // state.
  const cg = await sit("gone", "v2");
  out.voiceStatesBeforeDelete = await voiceStates();
  need(out.voiceStatesBeforeDelete?.includes("gone@v2"), "gone is in voice before the deletion");
  out.deleteGone = sum(await send("POST", "/api/users/me/delete", { expected_user_id: id("gone"), password: "password123", confirm: true, confirm_text: "DELETE" }, "gone"));
  out.voiceStatesRightAfterDelete = await voiceStates();
  out.framesDeleteGone = await step();
  out.voiceFramesDeleteGone = voiceFrames;
  need(has(voiceFrames.lis2, "voice_state_update") && has(out.framesDeleteGone.lis2, "music_bot_state"), "gone's deletion sent the leave and music_bot_state to lis2");
  out.deleteGoneSocket = cg.closed;
  out.musicAfterDelete = { v1: await state("v1"), v2: await state("v2"), byListener: await state("v2", "lis2"), queues: queues() };
  // The application requested tracks in both channels. (It cannot sit in
  // voice here: an application account gets no socket ticket.)
  out.removeApp = sum(await send("POST", `/api/bots/${id("bot1")}/remove`,
    { expected_user_id: id("boss"), expected_application_id: id("bot1"), password: "password123", confirm: true, confirm_text: "REMOVE" }, "boss"));
  out.framesRemoveApp = await step();
  need(has(out.framesRemoveApp.lis1, "music_bot_state") && has(out.framesRemoveApp.lis2, "music_bot_state"), "the removal sent music_bot_state to lis1 and lis2");
  out.musicAfterRemove = { v1: await state("v1"), v2: await state("v2"), queues: queues() };
  // ---------------------------------------------------------------- the publication's time limits
  // slow has a track in both queues. With the channels table locked, the
  // audience lookup of the first channel cannot read its channel row: Go
  // gives up after five seconds (broadcastMusicAudience). By then the
  // five seconds of the whole publication are over too, so the second
  // channel is not published and one "sanitize retired music publication"
  // record is written. The deletion answers 200 after about five seconds
  // and nobody gets a music_bot_state. The lock is released when the
  // answer is in, or after 14 seconds if it never comes.
  const lock = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", q("SELECT current_database()"), "-At", "-v", "ON_ERROR_STOP=1"],
    { stdio: ["pipe", "ignore", "ignore"] });
  const lockGone = new Promise((r) => lock.on("exit", r));
  lock.stdin.write("BEGIN;\nLOCK TABLE channels IN ACCESS EXCLUSIVE MODE;\n");
  let locked = false;
  for (let i = 0; i < 80 && !locked; i++) {
    await sleep(100);
    locked = q(`SELECT count(*) FROM pg_locks l JOIN pg_class k ON k.oid=l.relation WHERE k.relname='channels' AND l.mode='AccessExclusiveLock' AND l.granted`) === "1";
  }
  need(locked, "the channels table is locked for the time-limit case");
  let released = false;
  const release = () => { if (!released) { released = true; lock.stdin.end("ROLLBACK;\n"); } };
  const guard = setTimeout(release, 14000);
  const started = Date.now();
  out.deleteSlow = sum(await send("POST", "/api/users/me/delete", { expected_user_id: id("slow"), password: "password123", confirm: true, confirm_text: "DELETE" }, "slow"));
  const took = Date.now() - started;
  out.deleteSlowTook = took >= 4500 && took < 8000 ? "about 5 s" : `${Math.round(took / 1000)} s`;
  out.deleteSlowLockHeld = !released;
  clearTimeout(guard);
  release();
  await lockGone;
  out.framesDeleteSlow = await step();
  out.musicAfterSlow = { v1: await state("v1"), v2: await state("v2"), queues: queues() };
  out.retiredRows = ["gone", "idle", "bot1", "slow"].map((u) => `${u}:${q(`SELECT (deleted_at IS NOT NULL) || ':' || (email IS NULL) FROM users WHERE id='${id(u)}'`)}`);
  // The listeners leave; the paused queues stay.
  c.lis1.send({ op: "voice_leave", d: {} });
  await sleep(700);
  c.lis2.send({ op: "voice_leave", d: {} });
  out.framesLeave = await step();
  out.voiceFramesLeave = voiceFrames;
  out.musicAfterLeave = { v1: await state("v1"), v2: await state("v2"), queues: queues() };
  await sleep(1500);
  out.musicLogRows = logRows(since).filter((r) => r.component === "service.musicbot");
  ws.closeAll();
  await h.restart(ENV);
  out.musicAfterRestart = { v1: await state("v1"), v2: await state("v2"), queues: queues() };
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
ws.closeAll();
resend.close(); livekit.close();
if (failed.length && !out.error) {
  // Both servers failing the same precondition would otherwise diff as
  // "identical" with nothing compared.
  out.preconditionsFailed = failed;
  console.log(JSON.stringify(out, null, 1));
  console.error(`w8-admin: preconditions not met: ${failed.join("; ")}`);
  process.exit(1);
}
if (out.error) {
  console.log(JSON.stringify(out, null, 1));
  console.error(`w8-admin: ${out.error}`);
  process.exit(1);
}
h.done(out);
