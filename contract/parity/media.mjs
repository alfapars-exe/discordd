// Media extras on a fresh database: private media labels (channel, DM and
// group sources, every validation refusal, the version handshake), profile
// cosmetics (catalogue, grants, equip in both scopes, plain servers, the
// public lookups, every refusal and the equip limiter), the game-join and
// clip-recording checks that run before the in-memory voice/WS state, and
// the soundboard play precondition, and the voice usage delivery worker. Uploads (soundboard and entrance
// sounds) are in media-uploads.mjs. Run once per server and diff.
// Usage: node contract/parity/media.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

// Label versions are 32 random hex digits; each gets a label in the order
// first seen. Live times keep only their zone and fraction shape.
const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `V${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/\b[0-9a-f]{32}\b/g, (m) => label(m));
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(relabel(anon(JSON.stringify(v))))));
// A limiter answer just after the lockout starts waits 30 seconds, or 31
// when the clock has not moved since the lockout began (Windows' coarse Go
// clock): both are the same wait.
const wait = (s) => (typeof s === "string" ? s.replace(/please wait 3[01] second/, "please wait 30|31 second") : s);
const sum = (r) => [r.status, wait(anon(r.json?.error ?? null)), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.retry === "31" ? "30" : (r.retry ?? null), r.cache ?? null, r.json === null ? anon(r.text) : norm(r.json?.data)];
const send = (method, path, body, u, headers = {}) =>
  call(method, path, body === null ? null : (typeof body === "string" ? body : JSON.stringify(body)), { ...(u ? as(u) : {}), ...headers });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s2','${id("owner")}'),('s2','${id("carol")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('every2','s2','@everyone','#99AAB5',0,0,1,0,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}),
     ('t2','s1','hidden','text',1,${T}), ('tx','s2','other','text',0,${T}), ('v1','s1','voice','voice',2,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("owner")}','hi',${T}),
     ('m2','t2','${id("owner")}','secret',${T}), ('m3','t1','${id("alice")}','mine',${T}), ('mx','tx','${id("owner")}','x',${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,edited_at,created_at) VALUES ('me','t1','${id("owner")}','edited',TIMESTAMPTZ '2025-05-06 07:08:09.1+00',${T})`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('d1','${id("alice")}','${id("owner")}',${T})`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content,created_at) VALUES ('dm1','d1','${id("owner")}','yo',${T}), ('dm2','d1','${id("alice")}','own',${T})`);
  q(`INSERT INTO group_dm_channels(id,owner_id,name,call_room_key,created_at) VALUES ('g1','${id("owner")}','Group','room-g1',${T})`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('g1','${id("owner")}'),('g1','${id("alice")}')`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,content,key_epoch,created_at) VALUES ('gm1','g1','${id("owner")}','g',1,${T})`);

  // ------------------------------------------------------------ media labels
  const FP = "a".repeat(64);
  const L = "/api/users/me/media-label";
  const ref = (o = {}) => ({ source_kind: "channel", channel_id: "t1", message_id: "m1", revision: "original", fingerprint: FP, ...o });
  const qs = (o) => "?" + new URLSearchParams(ref(o)).toString();
  const get = async (o = {}, u = "alice") => sum(await send("GET", L + qs(o), null, u));
  out.labelNoAuth = sum(await call("GET", L + qs({})));
  out.labelEmpty = await get();
  for (const [k, o] of Object.entries({
    kind: { source_kind: "server" }, chanEmpty: { channel_id: "" }, chanSpace: { channel_id: " t1" },
    msgLong: { message_id: "m".repeat(129) }, revBad: { revision: "yesterday" }, revLong: { revision: "2025-01-01T00:00:00." + "1".repeat(50) + "Z" },
    fpUpper: { fingerprint: "A".repeat(64) }, fpShort: { fingerprint: "a".repeat(62) },
    otherChannel: { channel_id: "t2" }, noMessage: { message_id: "zz" }, hidden: { channel_id: "t2", message_id: "m2" },
    own: { message_id: "m3" }, stale: { message_id: "me" }, edited: { message_id: "me", revision: "2025-05-06T07:08:09.1Z" },
    editedOffset: { message_id: "me", revision: "2025-05-06T09:08:09.1+02:00" },
    dm: { source_kind: "dm", channel_id: "d1", message_id: "dm1" }, dmOwn: { source_kind: "dm", channel_id: "d1", message_id: "dm2" },
    dmMissing: { source_kind: "dm", channel_id: "d1", message_id: "nope" }, dmWrongChan: { source_kind: "dm", channel_id: "d9", message_id: "dm1" },
    group: { source_kind: "group", channel_id: "g1", message_id: "gm1" }, groupMissing: { source_kind: "group", channel_id: "g1", message_id: "x" },
  })) out[`labelGet_${k}`] = await get(o);
  out.labelGetGroupOutsider = await get({ source_kind: "group", channel_id: "g1", message_id: "gm1" }, "bob");
  out.labelGetDmOutsider = await get({ source_kind: "dm", channel_id: "d1", message_id: "dm1" }, "bob");
  out.labelGetBadQuery = sum(await send("GET", L + "?source_kind=channel&channel_id=%zz", null, "alice"));

  const put = async (body, u = "alice", m = "PUT") => sum(await send(m, L, body, u));
  out.labelPutNoVersion = await put(ref({ label: "sexual" }));
  out.labelPutNull = await put("null");
  out.labelPutEmpty = await put("");
  out.labelPutTrailing = await put(JSON.stringify(ref({ label: "sexual", expected_version: "" })) + " {}");
  out.labelPutUnknown = await put({ ...ref({ label: "sexual", expected_version: "" }), extra: 1 });
  out.labelPutBig = await put(JSON.stringify({ ...ref({ label: "sexual", expected_version: "" }) }) + " ".repeat(4100));
  out.labelPutTypeErr = await put({ ...ref({ label: "sexual", expected_version: "" }), version: 5 });
  out.labelPutBadLabel = await put(ref({ label: "nsfw", expected_version: "" }));
  out.labelPutNoLabel = await put(ref({ expected_version: "" }));
  out.labelPutBadExpected = await put(ref({ label: "sexual", expected_version: "ABC" }));
  out.labelPutCase = await put({ Source_Kind: "channel", CHANNEL_ID: "t1", message_id: "m1", revision: "original", fingerprint: FP, label: "sexual", expected_version: "" });
  out.labelAfterCreate = await get();
  out.labelPutAgainEmpty = await put(ref({ label: "both", expected_version: "" }));
  out.labelPutLegacyStale = await put(ref({ label: "both", expected_version: "legacy" }));
  const ver = q(`SELECT version FROM private_media_labels WHERE message_id='m1'`);
  out.labelPutUpdate = await put(ref({ label: "disturbing", expected_version: ver }));
  out.labelAfterUpdate = await get();
  out.labelPutOwn = await put(ref({ message_id: "m3", label: "sexual", expected_version: "" }));
  out.labelPutHidden = await put(ref({ channel_id: "t2", message_id: "m2", label: "sexual", expected_version: "" }));
  out.labelPutDm = await put(ref({ source_kind: "dm", channel_id: "d1", message_id: "dm1", label: "ordinary", expected_version: "" }));
  out.labelPutGroup = await put(ref({ source_kind: "group", channel_id: "g1", message_id: "gm1", label: "ordinary", expected_version: "" }));
  out.labelPutEdited = await put(ref({ message_id: "me", revision: "2025-05-06T07:08:09.1Z", label: "ordinary", expected_version: "" }));
  out.labelDeleteNoVersion = await put(ref({}), "alice", "DELETE");
  out.labelDeleteBad = await put(ref({ fingerprint: "x", expected_version: "" }), "alice", "DELETE");
  out.labelDeleteEmptyExisting = await put(ref({ expected_version: "" }), "alice", "DELETE");
  out.labelDeleteEmptyMissing = await put(ref({ message_id: "nothing", expected_version: "" }), "alice", "DELETE");
  out.labelDeleteWrongVersion = await put(ref({ expected_version: "0".repeat(32) }), "alice", "DELETE");
  const ver2 = q(`SELECT version FROM private_media_labels WHERE message_id='m1'`);
  out.labelDeleteOk = await put(ref({ expected_version: ver2 }), "alice", "DELETE");
  out.labelDeleteAgain = await put(ref({ expected_version: ver2 }), "alice", "DELETE");
  out.labelDeleteNoAccess = await put(ref({ source_kind: "group", channel_id: "g1", message_id: "gm1", expected_version: "legacy" }), "bob", "DELETE");
  out.labelRows = relabel(anon(q(`SELECT string_agg(concat_ws(' ', user_id, source_kind, channel_id, message_id, revision, label, length(version), updated_at ~ '^\\d{4}-\\d\\d-\\d\\d \\d\\d:\\d\\d:\\d\\d'), E'\n' ORDER BY message_id) FROM private_media_labels`)));

  // ------------------------------------------------------------ cosmetics
  q(`INSERT INTO cosmetic_items (id,server_id,type,format,name,description,asset_json,file_url,animated_url,animated,availability,created_by,sort_order,created_at) VALUES
     ('s1_plate','s1','nameplate','css','Plate <b>','desc & more','{"v":1,"stops":["#AABBCC","#112233"],"angle":10,"pattern":"dots"}',NULL,NULL,0,'free','${id("owner")}',1,${T}),
     ('s1_granted','s1','name_style','css','VIP',NULL,'{"v":1,"font":"bold","stops":["#ffffff"],"angle":0}',NULL,NULL,1,'granted',NULL,2,${T}),
     ('s1_raster','s1','avatar_frame','raster','Raster',NULL,NULL,'/api/uploads/cosmetics/0123456789abcdef.png','/api/uploads/cosmetics/0123456789abcdef.gif',1,'free',NULL,3,${T}),
     ('s1_broken','s1','profile_effect','css','Broken',NULL,'{"v":2,"effect":"snow","color":"#ffffff"}',NULL,NULL,0,'free',NULL,4,${T}),
     ('s2_theme','s2','profile_theme','css','Theme',NULL,'{"v":1,"accent":"#ABCDEF","gradient":["#000000","#FFFFFF"],"angle":359}',NULL,NULL,0,'free',NULL,1,${T})`);
  q(`INSERT INTO user_cosmetics(user_id,item_id,server_id,granted_by,reason,granted_at) VALUES ('${id("bob")}','s1_granted','s1','${id("owner")}','thanks <3',${T})`);
  const C = "/api/users/me/cosmetics";
  out.cosNoAuth = sum(await call("GET", C));
  out.cosMineAlice = sum(await send("GET", C, null, "alice"));
  out.cosMineBob = sum(await send("GET", C, null, "bob"));
  const eq = async (body, u = "alice") => sum(await send("PUT", C + "/equipped", body, u));
  out.cosEquipEmpty = await eq("");
  out.cosEquipNull = await eq("null");
  out.cosEquipArray = await eq("[]");
  out.cosEquipUnknown = await eq({ scope: "global", slots: { nameplate: null }, x: 1 });
  out.cosEquipTrailing = await eq(JSON.stringify({ scope: "global", slots: { nameplate: null } }) + "x");
  out.cosEquipBig = await eq(JSON.stringify({ scope: "global", slots: { nameplate: null } }) + " ".repeat(4100));
  out.cosEquipNoSlots = await eq({ scope: "global", slots: {} });
  out.cosEquipBadType = await eq({ scope: "global", slots: { hat: null } });
  out.cosEquipBadScope = await eq({ scope: "a b", slots: { nameplate: null } });
  out.cosEquipBadId = await eq({ scope: "global", slots: { nameplate: "a b" } });
  out.cosEquipNotMember = await eq({ scope: "s2", slots: { nameplate: null } });
  out.cosEquipMissing = await eq({ scope: "global", slots: { nameplate: "nope" } });
  out.cosEquipMismatch = await eq({ scope: "global", slots: { avatar_frame: "b_plate_dusk" } });
  out.cosEquipScope = await eq({ scope: "global", slots: { nameplate: "s1_plate" } });
  out.cosEquipNotOwned = await eq({ scope: "s1", slots: { name_style: "s1_granted" } });
  await sleep(1000);
  // The limiter: 10 a minute per user (shared with the plain toggle).
  out.cosEquipGlobal = await eq({ scope: "global", slots: { avatar_frame: "b_frame_aurora", nameplate: "b_plate_dusk", name_style: "b_name_gold" } }, "bob");
  out.cosEquipServer = await eq({ scope: "s1", slots: { name_style: "s1_granted", avatar_frame: "s1_raster", nameplate: "s1_plate" } }, "bob");
  out.cosEquipSame = await eq({ scope: "s1", Slots: { name_style: "s1_granted" } }, "bob");
  out.cosEquipUnset = await eq({ scope: "global", slots: { name_style: null, profile_effect: null } }, "bob");
  out.cosEquippedRows = anon(q(`SELECT string_agg(concat_ws(' ', user_id, scope_server_id, type, item_id, format, animated, asset_snapshot, equipped_at = date_trunc('second', equipped_at)), E'\n' ORDER BY scope_server_id, type) FROM user_equipped`));
  const plain = async (s, body, u = "bob") => sum(await send("PUT", `${C}/plain-servers/${s}`, body, u));
  out.cosPlainNull = await plain("s1", { plain: null });
  out.cosPlainBadId = await plain("a%20b", { plain: true });
  out.cosPlainNotMember = await plain("s2", { plain: true });
  out.cosPlainOn = await plain("s1", { plain: true });
  out.cosPlainOnAgain = await plain("s1", { plain: true });
  out.cosMineBobAfter = sum(await send("GET", C, null, "bob"));
  out.cosServerS1Plain = sum(await send("GET", "/api/servers/s1/cosmetics", null, "alice"));
  out.cosPlainOff = await plain("s1", { plain: false });
  out.cosLimited = await eq({ scope: "global", slots: { nameplate: null } }, "bob");
  out.cosLimited2 = await plain("s1", { plain: false });
  out.cosServerS1 = sum(await send("GET", "/api/servers/s1/cosmetics", null, "alice"));
  out.cosServerS2NotMember = sum(await send("GET", "/api/servers/s2/cosmetics", null, "alice"));
  const look = async (ids) => sum(await send("GET", "/api/users/cosmetics" + ids, null, "alice"));
  out.cosLookupNone = await look("");
  out.cosLookupEmpty = await look("?ids=");
  out.cosLookupTrailingComma = await look(`?ids=${id("bob")},`);
  out.cosLookupBad = await look("?ids=a%20b");
  out.cosLookup = await look(`?ids=${id("bob")},${id("alice")},${id("bob")}`);
  out.cosLookupMany = await look("?ids=" + Array.from({ length: 101 }, (_, i) => `u${i}`).join(","));
  out.cosLookupCommas = await look("?ids=a" + ",a".repeat(400));
  out.cosLookupDup = await look("?ids=" + Array.from({ length: 150 }, () => "u1").join(","));

  // ------------------------------------------------------------ game join
  const gj = async (path, body, u = "alice", headers = {}) => sum(await send("POST", "/api/game-join/" + path, body, u, headers));
  out.gjNoAuth = sum(await call("POST", "/api/game-join/targets", "{}"));
  out.gjTargetsEmpty = await gj("targets", "");
  out.gjTargetsUnknown = await gj("targets", { expected_user_id: id("alice"), targets: [], x: 1 });
  out.gjTargetsWrongUser = await gj("targets", { expected_user_id: id("bob"), targets: [{ target_user_id: id("bob"), context: "friend" }] });
  out.gjTargetsNone = await gj("targets", { expected_user_id: id("alice"), targets: [] });
  out.gjTargetsBad = await gj("targets", { expected_user_id: id("alice"), targets: [{ target_user_id: id("bob"), context: "voice" }] });
  out.gjTargets = await gj("targets", { expected_user_id: id("alice"), targets: [{ target_user_id: id("bob"), context: "friend" }, { target_user_id: id("owner"), context: "voice", server_id: "s1", channel_id: "v1" }] });
  out.gjMintSelf = await gj("tickets", { expected_user_id: id("alice"), target_user_id: id("alice"), context: "friend" });
  out.gjMint = await gj("tickets", { expected_user_id: id("alice"), target_user_id: id("bob"), context: "friend" });
  out.gjConsumeShort = await gj("tickets/consume", { expected_user_id: id("alice"), ticket: "abc" });
  out.gjConsume = await gj("tickets/consume", { expected_user_id: id("alice"), ticket: "a".repeat(43) });
  out.gjBig = await gj("targets", JSON.stringify({ expected_user_id: id("alice"), targets: [] }) + " ".repeat(16400));
  q(`UPDATE users SET is_bot=1 WHERE id='${id("carol")}'`);
  out.gjBot = await gj("targets", { expected_user_id: id("carol"), targets: [] }, "carol");
  q(`UPDATE users SET is_bot=0 WHERE id='${id("carol")}'`);

  // ------------------------------------------------------------ voice-bound
  out.clipConsent = sum(await send("GET", "/api/servers/s1/voice/clips/consent", null, "alice"));
  out.clipStartEmpty = sum(await send("POST", "/api/servers/s1/voice/clips/start", "{}", "alice"));
  out.clipStartBad = sum(await send("POST", "/api/servers/s1/voice/clips/start", "x", "alice"));
  out.clipStart = sum(await send("POST", "/api/servers/s1/voice/clips/start", { channel_id: "v1" }, "alice"));
  out.clipStopEmpty = sum(await send("POST", "/api/servers/s1/voice/clips/r1/stop", "{}", "alice"));
  out.clipStopDuration = sum(await send("POST", "/api/servers/s1/voice/clips/r1/stop", { channel_id: "v1", duration_ms: -1 }, "alice"));
  out.clipStop = sum(await send("POST", "/api/servers/s1/voice/clips/r1/stop", { channel_id: "v1", duration_ms: 1000 }, "alice"));
  out.clipNotMember = sum(await send("GET", "/api/servers/s2/voice/clips/consent", null, "alice"));

  // ------------------------------------------------------------ voice usage delivery
  // The worker ticks every second and applies pending credits to their
  // month; an applied credit is left alone.
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret) VALUES ('lk1','wss://lk.example','k','s')`);
  q(`INSERT INTO livekit_monthly_usage(instance_id,year,month,used_seconds) VALUES ('lk1',2025,3,100)`);
  q(`INSERT INTO voice_usage_credits(credit_id,instance_id,year,month,seconds,created_at,applied_at) VALUES
     ('c1','lk1',2025,3,30,${T},NULL), ('c2','lk1',2025,3,12,${T},NULL), ('c3','lk1',2025,4,7,${T},NULL),
     ('c0','lk1',2025,3,999,${T},${T})`);
  await sleep(3500);
  out.voiceUsage = q(`SELECT string_agg(year || '-' || month || '=' || used_seconds, ',' ORDER BY year, month) FROM livekit_monthly_usage`);
  out.voiceCredits = q(`SELECT string_agg(credit_id || ':' || (applied_at IS NOT NULL), ',' ORDER BY credit_id) FROM voice_usage_credits`);

  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
