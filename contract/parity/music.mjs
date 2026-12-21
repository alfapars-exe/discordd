// The music bot routes on a fresh database, with no network: yt-dlp and
// ffmpeg on PATH are stubs that fail, LIVEKIT_URL is empty and nobody is in
// voice, so every Speak-gated command stops at the voice check (as Go
// refuses a caller outside the channel). Covered: the paused queues loaded
// at startup (State, requester tombstones, head-only channels), every
// validation step before the permission check, the protocol 2 metadata
// rules (428, 400, the 64 KiB body), the shared play/search limiter with
// Retry-After, legacy and protocol 2 Stop by a ManageChannels member who is
// not in voice (receipts, replays, payload conflicts, stale sessions) and
// the stored rows. Run once per server and diff.
// Usage: node contract/parity/music.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
// Failing yt-dlp / ffmpeg stubs first on PATH: nothing here may reach the
// network even if a request got that far.
const stubs = join(tmpdir(), `hichat-parity-music-${process.pid}`);
rmSync(stubs, { recursive: true, force: true });
mkdirSync(stubs, { recursive: true });
for (const tool of ["yt-dlp", "ffmpeg", "deno"]) writeFileSync(join(stubs, `${tool}.cmd`), "@exit /b 1\r\n");
process.env.PATH = `${stubs};${process.env.PATH}`;
delete process.env.HICHAT_MUSIC_WORKER_TOKEN;
process.on("exit", () => rmSync(stubs, { recursive: true, force: true }));

const h = await open(exe, port);
const { q, call, anon, users, as } = h;
// On Windows, Go's coarse clock can report a fresh 30-second cooldown as 31
// seconds (PARITY.md); the cooldown is normalized.
const cool = (s) => (typeof s === "string" ? s.replace(/\b3[01]\b/g, "30") : s);
const sum = (r) => [r.status, cool(anon(r.json?.error ?? null)), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data)))), cool(r.retry)];

const out = {};
try {
  await h.register(["owner", "alice", "bob", "mod", "carol", "ghost"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET display_name='Ghost Name' WHERE id='${id("ghost")}'`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s2','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s1','${id("mod")}'),('s1','${id("ghost")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,4096,1,0,0,${T}),
     ('r_owner','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('r_speak','s1','Speak','#00FF00',3,${4096 | 128},0,0,1,${T}), ('r_mod','s1','Mod','#0000FF',5,${4096 | 1},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("owner")}','r_owner2','s2'),
     ('${id("alice")}','r_speak','s1'),('${id("alice")}','r_every','s1'),('${id("bob")}','r_every','s1'),('${id("mod")}','r_mod','s1'),('${id("mod")}','r_every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,user_limit,bitrate,created_at) VALUES
     ('t1','s1','general','text',0,0,64000,${T}), ('v1','s1','Music','voice',1,0,64000,${T}), ('v2','s1','Adopted','voice',2,0,64000,${T}),
     ('v3','s1','Both','voice',3,0,64000,${T}), ('v4','s1','Empty','voice',4,0,64000,${T}), ('vx','s2','Elsewhere','voice',0,0,64000,${T})`);
  const track = (qid, vid, title, who, name, extra = {}) => ({ queue_item_id: qid, video_id: vid, title, ...extra, duration_seconds: 215,
    url: `https://www.youtube.com/watch?v=${vid}`, requested_by_user_id: who, requested_by_name: name });
  const Q1 = "11111111-1111-4111-8111-111111111111", Q2 = "22222222-2222-4222-8222-222222222222", Q3 = "33333333-3333-4333-8333-333333333333";
  const v1Queue = [track(Q1, "aaaaaaaaaaa", "First <song> & co", id("ghost"), "Ghost Name", { artist: "Band", thumbnail: "https://i.ytimg.com/vi/aaaaaaaaaaa/hqdefault.jpg" }),
    track(Q2, "bbbbbbbbbbb", "Second", id("alice"), "alice")];
  const S2 = "44444444-4444-4444-8444-444444444444", S3 = "55555555-5555-4555-8555-555555555555";
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES
     ('v1','s1','${JSON.stringify(v1Queue)}','all',7),
     ('v3','s1','${JSON.stringify([track(Q3, "ccccccccccc", "Third", id("alice"), "alice")])}','one',5),
     ('v4','s1','null','off',2)`);
  q(`INSERT INTO music_control_heads(channel_id,server_id,session_id,revision) VALUES ('v2','s1','${S2}',3), ('v3','s1','${S3}',5)`);

  const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u));
  const M = (ch, rest, server = "s1") => `/api/servers/${server}/channels/${ch}/music/${rest}`;
  const state = async (ch, u = "alice", server = "s1") => sum(await send("GET", M(ch, "state", server), undefined, u));

  // Before a restart the stored queues are not loaded yet.
  out.stateBeforeRestart = await state("v1");
  q(`UPDATE users SET deleted_at=1741083072 WHERE id='${id("ghost")}'`);
  await h.restart();
  out.stateRestored = await state("v1");
  out.stateRestoredByViewer = await state("v1", "bob");
  out.stateHeadOnly = await state("v2");
  out.stateHeadAndQueue = await state("v3");
  out.stateNullQueue = await state("v4");
  out.stateText = await state("t1");
  out.stateMissing = await state("nope");
  out.stateOtherServer = await state("vx");
  out.stateOutsider = await state("v1", "carol");
  out.stateOwner = await state("v1", "owner");

  // The shared limiter: five calls a minute, then a 30-second cooldown.
  out.playBadJson = sum(await send("POST", M("v1", "play"), "{", "alice"));
  out.playEmpty = sum(await send("POST", M("v1", "play"), "", "alice"));
  out.playNoUrl = sum(await send("POST", M("v1", "play"), { url: "   " }, "alice"));
  out.playScheme = sum(await send("POST", M("v1", "play"), { url: "ftp://x" }, "alice"));
  out.playNotInVoice = sum(await send("POST", M("v1", "play"), { url: " https://www.youtube.com/watch?v=aaaaaaaaaaa " }, "alice"));
  out.playNullBody = sum(await send("POST", M("v1", "play"), "null", "alice"));
  out.searchLimited = sum(await send("GET", M("v1", "search?q=hello"), undefined, "alice"));
  out.playLimited = sum(await send("POST", M("v1", "play"), { url: "https://www.youtube.com/watch?v=aaaaaaaaaaa" }, "alice"));
  out.searchNotInVoice = sum(await send("GET", M("v1", "search?q=hello"), undefined, "bob"));
  out.searchEmptyQuery = sum(await send("GET", M("v1", "search?q=%20"), undefined, "owner"));
  out.searchText = sum(await send("GET", M("t1", "search?q=x"), undefined, "owner"));
  out.searchMissing = sum(await send("GET", M("nope", "search?q=x"), undefined, "owner"));

  // Protocol 2 metadata before the permission check.
  const R1 = "66666666-6666-4666-8666-666666666666", R2 = "77777777-7777-4777-8777-777777777777", R3 = "88888888-8888-4888-8888-888888888888";
  out.guardPartial = sum(await send("POST", M("v1", "skip"), { session_id: S2 }, "bob"));
  out.guardQueueItemOnly = sum(await send("POST", M("v1", "pause"), { expected_queue_item_id: null, request_id: "" }, "bob"));
  out.guardExpectedOnly = sum(await send("POST", M("v1", "pause"), { expected_queue_item_id: "" }, "bob"));
  out.guardSyntax = sum(await send("POST", M("v1", "skip"), "{\"session_id\":", "bob"));
  out.guardTrailing = sum(await send("POST", M("v1", "skip"), "{} {}", "bob"));
  out.guardType = sum(await send("POST", M("v1", "skip"), { session_id: 5 }, "bob"));
  out.guardNegative = sum(await send("POST", M("v1", "skip"), { expected_revision: -1 }, "bob"));
  out.guardFraction = sum(await send("POST", M("v1", "skip"), { expected_revision: 1.5 }, "bob"));
  out.guardArray = sum(await send("POST", M("v1", "skip"), "[]", "bob"));
  out.guardNull = sum(await send("POST", M("v1", "skip"), "null", "bob"));
  out.guardTooBig = sum(await send("POST", M("v1", "skip"), JSON.stringify({ url: "x".repeat(70000) }), "bob"));
  out.guardFullNoSpeak = sum(await send("POST", M("v1", "play"), { session_id: S2, request_id: R1, expected_revision: 3, url: "https://x" }, "bob"));
  out.guardFullNotInVoice = sum(await send("POST", M("v1", "skip"), { session_id: S2, request_id: R1, expected_revision: 3, expected_queue_item_id: Q1 }, "alice"));
  out.guardDeleteBadRevision = sum(await send("DELETE", M("v1", `queue/${Q1}?expected_revision=abc`), undefined, "alice"));
  out.guardDeleteSessionOnly = sum(await send("DELETE", M("v1", `queue/${Q1}?session_id=${S2}`), undefined, "alice"));
  out.guardDeleteFull = sum(await send("DELETE", M("v1", `queue/${Q1}?session_id=${S2}&request_id=${R1}&expected_revision=3`), undefined, "alice"));

  // Legacy validation, then the voice check.
  out.skip = sum(await send("POST", M("v1", "skip"), undefined, "alice"));
  out.pause = sum(await send("POST", M("v1", "pause"), "{}", "alice"));
  out.resume = sum(await send("POST", M("v1", "resume"), undefined, "alice"));
  out.skipViewer = sum(await send("POST", M("v1", "skip"), undefined, "bob"));
  out.seekNegative = sum(await send("POST", M("v1", "seek"), { seconds: -1 }, "alice"));
  out.seekBad = sum(await send("POST", M("v1", "seek"), "x", "alice"));
  out.seek = sum(await send("POST", M("v1", "seek"), { seconds: 30 }, "alice"));
  out.repeatBad = sum(await send("POST", M("v1", "repeat"), "5", "alice"));
  out.repeatPut = sum(await send("PUT", M("v1", "repeat"), "5", "alice"));
  out.repeat = sum(await send("PUT", M("v1", "repeat"), { mode: "one" }, "alice"));
  out.shuffleBad = sum(await send("POST", M("v1", "shuffle"), { expected_revision: "1" }, "alice"));
  out.shuffle = sum(await send("POST", M("v1", "shuffle"), { expected_revision: 7 }, "alice"));
  out.reorderBad = sum(await send("PUT", M("v1", "queue"), { queue_item_ids: "x" }, "alice"));
  out.reorderTooMany = sum(await send("PUT", M("v1", "queue"), { queue_item_ids: Array(201).fill(Q1), expected_revision: 7 }, "alice"));
  out.reorder = sum(await send("PUT", M("v1", "queue"), { queue_item_ids: [Q2, Q1], expected_revision: 7 }, "alice"));
  out.removeNoRevision = sum(await send("DELETE", M("v1", `queue/${Q1}`), undefined, "alice"));
  out.removeBadRevision = sum(await send("DELETE", M("v1", `queue/${Q1}?revision=-1`), undefined, "alice"));
  out.remove = sum(await send("DELETE", M("v1", `queue/${Q1}?revision=7`), undefined, "alice"));
  out.restore = sum(await send("POST", M("v1", "restore"), undefined, "alice"));
  out.restoreOwner = sum(await send("POST", M("v1", "restore"), undefined, "owner"));
  out.adopt = sum(await send("POST", M("v1", "control-session"), undefined, "alice"));
  out.adoptOwner = sum(await send("POST", M("v1", "control-session"), undefined, "owner"));
  out.adoptText = sum(await send("POST", M("t1", "control-session"), undefined, "owner"));
  out.skipOtherServer = sum(await send("POST", M("vx", "skip"), undefined, "owner"));

  // An adopted channel refuses every legacy call before anything else.
  out.legacyOnAdopted = sum(await send("POST", M("v2", "skip"), undefined, "alice"));
  out.legacyPlayOnAdopted = sum(await send("POST", M("v2", "play"), { url: "https://x" }, "alice"));
  out.legacyStopOnAdopted = sum(await send("POST", M("v2", "stop"), undefined, "mod"));
  out.legacyRemoveOnAdopted = sum(await send("DELETE", M("v2", `queue/${Q1}?revision=1`), undefined, "alice"));

  // Legacy Stop: ManageChannels, no voice needed.
  out.stopNoManage = sum(await send("POST", M("v1", "stop"), undefined, "alice"));
  out.stopLegacy = sum(await send("POST", M("v1", "stop"), "{}", "mod"));
  out.rowsAfterLegacyStop = anon(q(`SELECT channel_id,revision FROM music_sessions ORDER BY channel_id`));
  out.stateAfterLegacyStop = await state("v1");
  out.stopLegacyNullRow = sum(await send("POST", M("v4", "stop"), undefined, "mod"));
  out.stopLegacyAgain = sum(await send("POST", M("v1", "stop"), undefined, "owner"));

  // Protocol 2 Stop.
  const stop = (ch, body, u = "mod") => send("POST", M(ch, "stop"), body, u).then(sum);
  out.p2BadSession = await stop("v2", { session_id: "nope", request_id: R1, expected_revision: 3 });
  out.p2BadRequest = await stop("v2", { session_id: S2, request_id: "nope", expected_revision: 3 });
  out.p2MaxRevision = await send("POST", M("v2", "stop"), `{"session_id":"${S2}","request_id":"${R1}","expected_revision":9223372036854775807}`, "mod").then(sum);
  out.p2WrongSession = await stop("v2", { session_id: S3, request_id: R1, expected_revision: 3 });
  out.p2WrongRevision = await stop("v2", { session_id: S2, request_id: R1, expected_revision: 2 });
  out.p2NoHead = await stop("v1", { session_id: S2, request_id: R1, expected_revision: 3 });
  out.p2NoManage = await stop("v2", { session_id: S2, request_id: R1, expected_revision: 3 }, "alice");
  out.p2Stop = await stop("v2", { session_id: S2, request_id: R1, expected_revision: 3 });
  out.p2Replay = await stop("v2", { session_id: S2, request_id: R1, expected_revision: 3 });
  out.p2ReplayWithSpaces = await send("POST", M("v2", "stop"), ` {"expected_revision": 3, "request_id":"${R1}", "session_id":"${S2}"} `, "mod").then(sum);
  out.p2OtherPayload = await stop("v2", { session_id: S2, request_id: R1, expected_revision: 3, mode: "x" });
  out.p2StaleSession = await stop("v2", { session_id: S2, request_id: R2, expected_revision: 4 });
  const head2 = q(`SELECT session_id||'|'||revision FROM music_control_heads WHERE channel_id='v2'`).split("|");
  out.head2 = [anon(head2[0]), head2[1]];
  out.p2Second = await stop("v2", { session_id: head2[0], request_id: R2, expected_revision: Number(head2[1]) });
  out.stateAfterP2 = await state("v2");
  out.p3WrongRevision = await stop("v3", { session_id: S3, request_id: R3, expected_revision: 4 });
  out.p3Stop = await stop("v3", { session_id: S3, request_id: R3, expected_revision: 5 });
  out.stateAfterP3 = await state("v3");
  out.p3ReplayByOwner = await stop("v3", { session_id: S3, request_id: R3, expected_revision: 5 }, "owner");
  // The request hash is sha256 of json.Marshal({Action, Command}); a stored
  // session id differs per run, so the hash is checked, not printed.
  out.receipts = anon(q(`SELECT channel_id,actor_id,request_id,session_id,request_hash=encode(sha256(convert_to('{"Action":"stop","Command":{"session_id":"'||session_id||'","request_id":"'||request_id||'","expected_revision":'||expected_revision||'}}','UTF8')),'hex'),expected_revision,result_json FROM music_operation_receipts ORDER BY channel_id,request_id,actor_id`));
  out.heads = anon(q(`SELECT channel_id,server_id,session_id,revision,minimum_protocol FROM music_control_heads ORDER BY channel_id`));
  out.sessions = anon(q(`SELECT channel_id,server_id,queue_json,repeat_mode,revision FROM music_sessions ORDER BY channel_id`));

  // After another restart nothing is left to restore.
  await h.restart();
  out.stateV3AfterRestart = await state("v3");
  out.stateV1AfterRestart = await state("v1");
  // The remote yt-dlp executor's sockets exist only with a worker token.
  out.workerControl = sum(await call("GET", "/api/internal/music-worker/control"));
  out.workerJob = sum(await call("GET", "/api/internal/music-worker/job"));
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
