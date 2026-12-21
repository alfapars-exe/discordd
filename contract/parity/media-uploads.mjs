// The media upload routes on a fresh database: soundboard sounds (create
// through multipart, every refusal, update, delete with its file, the play
// precondition, the per-server cap, UPLOAD_MAX_SIZE) and entrance sounds
// (WAV upload and canonical re-encode, every refusal, the per-user cap and
// the shared upload limiter, rename, delete, selections and presets, server
// settings, channel switches and mutes with the role hierarchy). Files on
// disk are listed with their sizes. Run once per server and diff.
// Usage: node contract/parity/media-uploads.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

// Stored names carry random hex (soundboard "<16 hex>_name", entrance
// "<16 hex>.wav"): each gets a label in the order first seen, as ids do.
const hexes = new Map();
const hex = (s) => s.replace(/(soundboard\/|entrance\/)([0-9a-f]{16})/g, (m, dir, x) => {
  if (!hexes.has(x)) hexes.set(x, `H${hexes.size + 1}`);
  return dir + hexes.get(x);
});
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(hex(anon(JSON.stringify(v))))));
const wait = (s) => (typeof s === "string" ? s.replace(/please wait 3[01] second/, "please wait 30|31 second") : s);
const sum = (r) => [r.status, wait(anon(r.json?.error ?? null)), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.retry === "31" ? "30" : (r.retry ?? null), r.json === null ? anon(r.text) : norm(r.json?.data)];
// Entrance sounds list by (created_at, id): created_at has whole seconds,
// so sounds made in one second come in random-id order. Sort by name.
const byName = (r) => {
  r.json?.data?.sounds?.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return r;
};
const send = (method, path, body, u, headers = {}) =>
  call(method, path, body === null ? null : (typeof body === "string" || Buffer.isBuffer(body) ? body : JSON.stringify(body)), { ...(u ? as(u) : {}), ...headers });

// A multipart body: parts are [name, value] or [name, {filename, type, data}].
const B = "XBOUNDARYx";
const form = (parts, boundary = B) => {
  const chunks = [];
  for (const [name, v] of parts) {
    chunks.push(Buffer.from(`--${boundary}\r\n`));
    if (typeof v === "string") {
      chunks.push(Buffer.from(`Content-Disposition: form-data; name="${name}"\r\n\r\n${v}\r\n`));
    } else {
      chunks.push(Buffer.from(`Content-Disposition: form-data; name="${name}"; filename="${v.filename}"\r\n` +
        (v.type === undefined ? "" : `Content-Type: ${v.type}\r\n`) + "\r\n"));
      chunks.push(Buffer.from(v.data));
      chunks.push(Buffer.from("\r\n"));
    }
  }
  chunks.push(Buffer.from(`--${boundary}--\r\n`));
  return Buffer.concat(chunks);
};
const MP = { "Content-Type": `multipart/form-data; boundary=${B}` };
const post = async (path, body, u, headers = MP) => sum(await send("POST", path, body, u, headers));

// A 16-bit PCM WAV of `ms` milliseconds; the options break one field each.
const wav = ({ ch = 1, rate = 8000, ms = 500, format = 1, bits = 16, align, byteRate, extra = false, odd = 0 } = {}) => {
  const al = align ?? ch * 2;
  const frames = Math.floor(rate * ms / 1000);
  const data = Buffer.alloc(frames * ch * 2 + odd);
  for (let i = 0; i < data.length; i++) data[i] = (i * 37) & 0xff;
  const fmt = Buffer.alloc(24);
  fmt.write("fmt ", 0); fmt.writeUInt32LE(16, 4); fmt.writeUInt16LE(format, 8); fmt.writeUInt16LE(ch, 10);
  fmt.writeUInt32LE(rate, 12); fmt.writeUInt32LE(byteRate ?? rate * al, 16); fmt.writeUInt16LE(al, 20); fmt.writeUInt16LE(bits, 22);
  const list = extra ? Buffer.concat([Buffer.from("LIST"), Buffer.from([3, 0, 0, 0]), Buffer.from("abc"), Buffer.from([0])]) : Buffer.alloc(0);
  const dh = Buffer.alloc(8); dh.write("data", 0); dh.writeUInt32LE(data.length, 4);
  const body = Buffer.concat([Buffer.from("WAVE"), list, fmt, dh, data]);
  const riff = Buffer.alloc(8); riff.write("RIFF", 0); riff.writeUInt32LE(body.length, 4);
  return Buffer.concat([riff, body]);
};
const ID3 = Buffer.concat([Buffer.from("ID3\x03\x00\x00\x00\x00\x00\x00"), Buffer.alloc(200, 7)]);

const files = (dir) => {
  const d = join(h.runDir, "data", "uploads", dir);
  if (!existsSync(d)) return "no dir";
  // Names were labelled when the API returned them; sort after labelling.
  return readdirSync(d).map((f) => `${hex(anon(`${dir}/${f}`))}=${statSync(join(d, f)).size}`).sort();
};

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, MUTE = 1 << 14, USE_SB = 1 << 16, MANAGE_SB = 1 << 17;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s1','${id("dave")}'),('s2','${id("owner")}'),('s2','${id("carol")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}),
     ('mod','s1','Mod','#00FF00',5,${MUTE | USE_SB | MANAGE_SB},0,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('every2','s2','@everyone','#99AAB5',0,0,1,0,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("bob")}','mod','s1'),('${id("dave")}','every','s1'),('${id("dave")}','mod','s1'),('${id("carol")}','every2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}),
     ('v1','s1','voice','voice',1,${T}), ('v2','s1','voice2','voice',2,${T}), ('vx','s2','other','voice',0,${T})`);

  // ------------------------------------------------------------ soundboard
  const S = "/api/servers/s1/soundboard/sounds";
  const sb = (parts, u = "owner", path = S, headers = MP) => post(path, form(parts), u, headers);
  const mp3 = (o = {}) => ["file", { filename: "boom.mp3", type: "audio/mpeg", data: ID3, ...o }];
  out.sbListEmpty = sum(await send("GET", S, null, "alice"));
  out.sbCreateForbidden = await sb([["name", "x"], ["duration_ms", "100"], mp3()], "alice");
  out.sbCreateJson = await post(S, "{}", "owner", {});
  out.sbCreateNoBoundary = await post(S, form([["name", "x"]]), "owner", { "Content-Type": "multipart/form-data" });
  out.sbCreateMixed = await post(S, form([["name", "x"]]), "owner", { "Content-Type": `multipart/mixed; boundary=${B}` });
  out.sbCreateTruncated = await post(S, form([["name", "x"], ["duration_ms", "100"], mp3()]).subarray(0, 150), "owner");
  out.sbCreateNoFinal = await post(S, Buffer.from(`--${B}\r\nContent-Disposition: form-data; name="name"\r\n\r\nx\r\n`), "owner");
  out.sbCreateBadQuery = await post(S + "?a=%zz", form([["name", "x"], ["duration_ms", "100"], mp3()]), "owner");
  out.sbCreateSemicolonQuery = await post(S + "?a=1;b=2", form([["name", "x"], ["duration_ms", "100"], mp3()]), "owner");
  out.sbCreateNoDuration = await sb([["name", "x"], mp3()]);
  for (const d of ["abc", "0", "-5", " 5", "1e3", "99999999999999999999"]) out[`sbCreateDuration_${d}`] = await sb([["name", "x"], ["duration_ms", d], mp3()]);
  out.sbCreateDurationTooLong = await sb([["name", "x"], ["duration_ms", "7001"], mp3()]);
  out.sbCreateNoFile = await sb([["name", "x"], ["duration_ms", "100"]]);
  out.sbCreateFileAsValue = await sb([["name", "x"], ["duration_ms", "100"], ["file", "notafile"]]);
  out.sbCreateNoName = await sb([["duration_ms", "100"], mp3()]);
  out.sbCreateBlankName = await sb([["name", "  \t "], ["duration_ms", "100"], mp3()]);
  out.sbCreateSteering = await sb([["name", "a\u202eb"], ["duration_ms", "100"], mp3()]);
  out.sbCreatePng = await sb([["name", "x"], ["duration_ms", "100"], mp3({ type: "image/png" })]);
  out.sbCreateNoType = await sb([["name", "x"], ["duration_ms", "100"], mp3({ type: undefined })]);
  out.sbCreateText = await sb([["name", "x"], ["duration_ms", "100"], mp3({ data: "hello there, plain text" })]);
  out.sbCreatePngBytes = await sb([["name", "x"], ["duration_ms", "100"], mp3({ data: Buffer.concat([Buffer.from("\x89PNG\r\n\x1a\n", "latin1"), Buffer.alloc(40)]) })]);
  out.sbCreate = await sb([["name", "  Boom  "], ["emoji", "💥"], ["duration_ms", "+1500"], mp3({ type: "audio/mpeg; charset=binary", filename: "dir/sub/Big Boom.mp3" })]);
  out.sbCreateWav = await sb([["name", "Airhorn"], ["duration_ms", "7000"], ["file", { filename: "horn.wav", type: "audio/wav", data: wav() }]]);
  out.sbCreateOctet = await sb([["name", "beep"], ["duration_ms", "1"], ["file", { filename: "raw.MP3", type: "audio/aac", data: Buffer.alloc(64, 0) }]]);
  out.sbCreateOctetBadExt = await sb([["name", "beep"], ["duration_ms", "1"], ["file", { filename: "raw.bin", type: "audio/aac", data: Buffer.alloc(64, 0) }]]);
  out.sbCreateQueryWins = await post(S + "?duration_ms=250&name=FromQuery", form([["name", "x"], ["duration_ms", "0"], mp3({ filename: "../../q.mp3" })]), "owner");
  out.sbCreateOddName = await sb([["name", "odd"], ["duration_ms", "10"], mp3({ filename: "a\\b\\..\\c<>.mp3" })]);
  out.sbCreateDotName = await sb([["name", "dot"], ["duration_ms", "10"], mp3({ filename: ".." })]);
  out.sbCreateLf = await post(S, Buffer.from(`preamble\n--${B}\nContent-Disposition: form-data; name="name"\n\nlf\n--${B}\nContent-Disposition: form-data; name="duration_ms"\n\n5\n--${B}\nContent-Disposition: form-data; name="file"; filename="lf.mp3"\nContent-Type: audio/mpeg\n\nID3lfdata\n--${B}--`), "owner");
  out.sbCreateQuoted = await post(S, Buffer.from(`--${B}\r\nContent-Disposition: form-data; name="name"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nq=3Dp =\r\nsoft\r\n--${B}\r\nContent-Disposition: form-data; name=duration_ms\r\n\r\n5\r\n--${B}\r\nContent-Disposition: form-data; name="file"; filename*=UTF-8''%C3%A9t%C3%A9.mp3; filename="ascii.mp3"\r\nContent-Type: audio/mpeg\r\n\r\nID3q\r\n--${B}--\r\n`), "owner");
  out.sbCreateDupParam = await post(S, Buffer.from(`--${B}\r\nContent-Disposition: form-data; name="name"; name="other"\r\n\r\nv\r\n--${B}\r\nContent-Disposition: form-data; name="duration_ms"\r\n\r\n5\r\n--${B}\r\nContent-Disposition: form-data; name="file"; filename="d.mp3"\r\nContent-Type: audio/mpeg\r\n\r\nID3d\r\n--${B}--\r\n`), "owner");
  out.sbCreateMod = await sb([["name", "mod sound"], ["duration_ms", "10"], mp3()], "bob");
  out.sbList = sum(await send("GET", S, null, "alice"));
  out.sbFiles = files("soundboard");
  const sid = (name) => q(`SELECT id FROM soundboard_sounds WHERE name='${name}'`);
  const boom = sid("Boom");
  const P = (x) => `${S}/${x}`;
  const patch = async (x, body, u = "owner", path = P(x)) => sum(await send("PATCH", path, body, u));
  out.sbUpdateBad = await patch(boom, "nope");
  out.sbUpdateEmpty = await patch(boom, "");
  out.sbUpdateTypeErr = await patch(boom, { name: 5 });
  out.sbUpdateBlank = await patch(boom, { name: "   " });
  out.sbUpdateSteering = await patch(boom, { name: "x\u200fy" });
  out.sbUpdateNoop = await patch(boom, {});
  out.sbUpdateNullEmoji = await patch(boom, { emoji: null });
  out.sbUpdateEmoji = await patch(boom, { emoji: "" });
  out.sbUpdate = await patch(boom, { name: " Kaboom ", emoji: "🔥" });
  out.sbUpdateTrailing = await patch(boom, JSON.stringify({ name: "Trail" }) + "garbage");
  out.sbUpdateMissing = await patch("nosuch", { name: "x" });
  out.sbUpdateOtherServer = await patch(boom, { name: "x" }, "owner", `/api/servers/s2/soundboard/sounds/${boom}`);
  out.sbPlay = sum(await send("POST", `${P(boom)}/play`, null, "owner"));
  out.sbPlayMissing = sum(await send("POST", `${P("nosuch")}/play`, null, "bob"));
  out.sbPlayForbidden = sum(await send("POST", `${P(boom)}/play`, null, "alice"));
  out.sbDeleteMissing = sum(await send("DELETE", P("nosuch"), null, "owner"));
  out.sbDeleteOtherServer = sum(await send("DELETE", `/api/servers/s2/soundboard/sounds/${boom}`, null, "owner"));
  out.sbDelete = sum(await send("DELETE", P(boom), null, "owner"));
  out.sbDeleteAgain = sum(await send("DELETE", P(boom), null, "owner"));
  out.sbFilesAfterDelete = files("soundboard");
  const n = Number(q(`SELECT count(*) FROM soundboard_sounds WHERE server_id='s1'`));
  q(`INSERT INTO soundboard_sounds(id,server_id,name,emoji,file_url,file_size,duration_ms,uploaded_by,created_at)
     SELECT 'fill' || g, 's1', 'fill ' || lpad(g::text, 2, '0'), NULL, '/api/uploads/soundboard/none', 1, 1, '${id("owner")}', ${T} FROM generate_series(1, ${50 - n}) g`);
  out.sbCreateFull = await sb([["name", "one more"], ["duration_ms", "10"], mp3()]);
  out.sbCreateFullBadFile = await sb([["name", "one more"], ["duration_ms", "10"], mp3({ data: "text" })]);
  out.sbListFull = (await send("GET", S, null, "alice")).json?.data?.length ?? null;
  out.sbListOther = sum(await send("GET", "/api/servers/s2/soundboard/sounds", null, "carol"));

  // ------------------------------------------------------------ entrance
  const E = "/api/users/me/entrance-sounds";
  const up = (parts, u = "alice", path = E, headers = MP) => post(path, form(parts), u, headers);
  const wf = (o = {}, file = {}) => ["file", { filename: "hello.wav", type: "audio/wav", data: wav(o), ...file }];
  out.enMineEmpty = sum(await send("GET", E, null, "alice"));
  // Refusals come from carol: alice's six uploads stay under the limiter.
  out.enUpJson = await post(E, "{}", "carol", {});
  out.enUpNoFile = await up([["name", "x"]], "carol");
  out.enUpNoName = await up([wf()], "carol");
  out.enUpQueryName = await up([wf()], "carol", E + "?name=FromQuery");
  out.enUpLongName = await up([["name", "x".repeat(33)], wf()], "carol");
  out.enUpSteering = await up([["name", "a\u2066b"], wf()], "carol");
  out.enUpTooLarge = await up([["name", "x".repeat(40)], wf({ ms: 0 }, { data: Buffer.alloc((1 << 20) + 1, 1) })], "carol");
  out.enUpPng = await up([["name", "x"], wf({}, { type: "image/png" })], "carol");
  out.enUpMp3 = await up([["name", "x"], wf({}, { data: ID3, filename: "a.mp3" })], "carol");
  out.enUpFloat = await up([["name", "x"], wf({ format: 3 })], "carol");
  out.enUp8bit = await up([["name", "x"], wf({ bits: 8 })], "carol");
  out.enUpRate = await up([["name", "x"], wf({ rate: 4000 })], "carol");
  out.enUpThree = await up([["name", "x"], wf({ ch: 3 })], "carol");
  out.enUpAlign = await up([["name", "x"], wf({ byteRate: 1234 })], "carol");
  out.enUpOdd = await up([["name", "x"], wf({ odd: 1 })], "carol");
  out.enUpShort = await up([["name", "x"], wf({ ms: 99 })], "carol");
  out.enUpLong = await up([["name", "x"], wf({ ms: 5100 })], "carol");
  out.enUp = await up([["name", "  Hello  "], wf({ ch: 2, rate: 11025, ms: 750, extra: true })]);
  out.enUp2 = await up([["name", "Two"], wf({ ms: 100 })]);
  out.enUp3 = await up([["name", "Three"], wf({ rate: 48000, ms: 5000 }, { type: "video/mp4", filename: "x.wav" })]);
  out.enUp4 = await up([["name", "Four"], wf({ ms: 200 })]);
  out.enUp5 = await up([["name", "Five"], wf({ ms: 300 })]);
  out.enUpCap = await up([["name", "Six"], wf({ ms: 300 })]);
  out.enFiles = files("entrance");
  out.enMine = sum(byName(await send("GET", E, null, "alice")));
  const snd = (name) => q(`SELECT id FROM user_entrance_sounds WHERE name='${name}'`);
  const hello = snd("Hello"), two = snd("Two");
  const canonical = readFileSync(join(h.runDir, "data", "uploads", "entrance", `${hello}.wav`));
  out.enCanonicalHeader = canonical.subarray(0, 44).toString("hex");

  const ren = async (x, body, u = "alice") => sum(await send("PATCH", `${E}/${x}`, body, u));
  out.enRenameBad = await ren(two, "x");
  out.enRenameBig = await ren(two, JSON.stringify({ name: "y" }) + " ".repeat(4100));
  out.enRenameBlank = await ren(two, { name: " " });
  out.enRenameMissing = await ren("nosuch", { name: "ok" });
  out.enRenameOther = await ren(two, { name: "ok" }, "bob");
  out.enRename = await ren(two, { name: " Deux " });

  const sel = async (body, u = "alice") => sum(await send("PUT", "/api/users/me/entrance-selection", body, u));
  const preset = { v: 1, theme: "bell", waveform: "sine", pitch: -3, duration_ms: 400 };
  out.selBad = await sel("[");
  out.selScopeEmpty = await sel({ scope: " ", kind: "none" });
  out.selScopeLong = await sel({ scope: "s".repeat(65), kind: "none" });
  out.selKind = await sel({ scope: "global", kind: "loud" });
  out.selClipNoSound = await sel({ scope: "global", kind: "clip" });
  out.selClipEmpty = await sel({ scope: "global", kind: "clip", sound_id: "" });
  out.selClipMissing = await sel({ scope: "global", kind: "clip", sound_id: "nosuch" });
  out.selPresetMissing = await sel({ scope: "global", kind: "preset" });
  out.selPresetNull = await sel({ scope: "global", kind: "preset", preset: null });
  out.selPresetBad = await sel({ scope: "global", kind: "preset", preset: { ...preset, pitch: 20 } });
  out.selPresetUnknown = await sel({ scope: "global", kind: "preset", preset: { ...preset, x: 1 } });
  out.selPresetString = await sel({ scope: "global", kind: "preset", preset: JSON.stringify(preset) });
  out.selNotMember = await sel({ scope: "s2", kind: "none" });
  out.selPreset = await sel({ scope: " global ", kind: "preset", preset: { duration_ms: 400, pitch: -3, WAVEFORM: "sine", theme: "bell", v: 1 } });
  out.selClip = await sel({ scope: "s1", kind: "clip", sound_id: hello });
  out.selDupPreset = await sel(`{"scope":"global","kind":"preset","preset":{"v":2},"preset":${JSON.stringify(preset)}}`);
  q(`INSERT INTO user_entrance_selection(user_id,scope_server_id,kind,sound_id,preset,updated_at) VALUES ('${id("bob")}','','preset',NULL,'{"v":"one"}',${T}), ('${id("bob")}','s1','preset',NULL,'{"v":1,"theme":"rise","extra":true}',${T})`);
  out.selBobStored = sum(await send("GET", E, null, "bob"));

  const del = async (x, u = "alice") => sum(await send("DELETE", `${E}/${x}`, null, u));
  out.enDeleteMissing = await del("nosuch");
  out.enDeleteOther = await del(hello, "bob");
  out.enDelete = await del(hello);
  out.enMineAfterDelete = sum(byName(await send("GET", E, null, "alice")));
  out.enFilesAfterDelete = files("entrance");
  q(`INSERT INTO user_entrance_sounds(id,user_id,name,file_url,duration_ms,size,created_at) VALUES ('ffffffffffffffff','${id("alice")}','foreign','/api/uploads/soundboard/keep.wav',100,10,${T})`);
  out.enDeleteForeignUrl = await del("ffffffffffffffff");

  // The upload limiter is the one message uploads use: 20 a minute.
  const lim = [];
  for (let i = 0; i < 21; i++) lim.push((await post(E, "x", "dave", {}))[0]);
  out.enLimiterStatuses = lim.join(",");
  out.enLimited = await up([["name", "x"], wf()], "dave");

  // ------------------------------------------------------------ settings
  const ST = "/api/servers/s1/entrance-settings";
  out.stGetForbidden = sum(await send("GET", ST, null, "alice"));
  out.stGet = sum(await send("GET", ST, null, "bob"));
  const pst = async (body) => sum(await send("PATCH", ST, body, "owner"));
  out.stPatchEmpty = await pst({});
  out.stPatchNulls = await pst({ enabled: null, max_duration_ms: null });
  out.stPatchLow = await pst({ max_duration_ms: 499 });
  out.stPatchHigh = await pst({ max_duration_ms: 5001 });
  out.stPatchFloat = await pst({ max_duration_ms: 1000.5 });
  out.stPatchBad = await pst("{");
  out.stPatchMax = await pst({ max_duration_ms: 1500 });
  out.stPatchEnabled = await pst({ enabled: false });
  out.stPatchFresh = sum(await send("PATCH", "/api/servers/s2/entrance-settings", { enabled: false }, "owner"));
  const ch = async (c, body, u = "owner") => sum(await send("PUT", `/api/servers/s1/channels/${c}/entrance`, body, u));
  out.chMissingEnabled = await ch("v1", {});
  out.chNullEnabled = await ch("v1", { enabled: null });
  out.chText = await ch("t1", { enabled: false });
  out.chOther = await ch("vx", { enabled: false });
  out.chMissing = await ch("nosuch", { enabled: false });
  out.chOff = await ch("v2", { enabled: false });
  out.chOff2 = await ch("v1", { enabled: false });
  out.chOffAgain = await ch("v1", { enabled: false });
  out.stAfterChannels = sum(await send("GET", ST, null, "owner"));
  out.chOn = await ch("v1", { enabled: true });
  out.chOnAgain = await ch("v1", { enabled: true });
  out.stAfterOn = sum(await send("GET", ST, null, "owner"));

  // ------------------------------------------------------------ mutes
  const M = "/api/servers/s1/entrance-mutes";
  const mute = async (target, u = "owner", method = "PUT") => sum(await send(method, `${M}/${target}`, null, u));
  out.muList = sum(await send("GET", M, null, "bob"));
  out.muForbidden = sum(await send("GET", M, null, "alice"));
  out.muSelf = await mute(id("owner"));
  out.muNotMember = await mute(id("carol"));
  out.muUnmuteNotMember = await mute(id("carol"), "owner", "DELETE");
  out.muAlice = await mute(id("alice"));
  out.muAliceAgain = await mute(id("alice"));
  out.muOwnerByMod = await mute(id("owner"), "bob");
  out.muPeerByMod = await mute(id("dave"), "bob");
  q(`UPDATE roles SET position=6 WHERE id='mod'`);
  out.muAliceByMod = await mute(id("alice"), "bob", "DELETE");
  out.muList2 = sum(await send("GET", M, null, "bob"));
  out.muAliceMuteByMod = await mute(id("alice"), "bob");
  out.muList3 = sum(await send("GET", M, null, "owner"));

  // Rows sort after the ids are labelled: the real ids are random.
  out.rows = anon(q(`SELECT string_agg(x, E'\n' ORDER BY x) FROM (
    SELECT 'sel ' || user_id || ' ' || scope_server_id || ' ' || kind || ' ' || coalesce(sound_id,'-') || ' ' || coalesce(preset,'-') AS x FROM user_entrance_selection
    UNION ALL SELECT 'set ' || server_id || ' ' || enabled || ' ' || max_duration_ms FROM server_entrance_settings
    UNION ALL SELECT 'off ' || channel_id || ' ' || server_id FROM channel_entrance_disabled
    UNION ALL SELECT 'mute ' || server_id || ' ' || user_id FROM server_entrance_mutes
    UNION ALL SELECT 'snd ' || user_id || ' ' || name || ' ' || duration_ms || ' ' || size FROM user_entrance_sounds) t`)).split("\n").sort();
  out.tables = h.tables();

  // ------------------------------------------------------------ UPLOAD_MAX_SIZE
  q(`DELETE FROM soundboard_sounds WHERE id LIKE 'fill%'`);
  // Large files at the default UPLOAD_MAX_SIZE (25 MiB): multipart bodies
  // skip the global body limit, and the form takes up to 25 + 1 MiB.
  const big = (mib) => Buffer.concat([ID3, Buffer.alloc(mib * (1 << 20) - ID3.length, 3)]);
  out.sbBig3 = await sb([["name", "big3"], ["duration_ms", "10"], mp3({ data: big(3) })]);
  out.sbBig20 = await sb([["name", "big20"], ["duration_ms", "10"], mp3({ data: big(20) })]);
  out.sbBig25 = await sb([["name", "big25"], ["duration_ms", "10"], mp3({ data: Buffer.concat([big(25), Buffer.alloc(1)]) })]);
  try {
    out.sbBigBody = await sb([["name", "bigbody"], ["duration_ms", "10"], mp3({ data: Buffer.alloc(26214400 + (1 << 20) + 10, 3) })]);
  } catch (e) {
    out.sbBigBody = "connection closed";
  }
  out.sbBigFiles = files("soundboard").filter((f) => /big/.test(f) || /=\d{7,}$/.test(f));
  await h.restart({ UPLOAD_MAX_SIZE: "300" });
  out.sbSmallOk = await sb([["name", "small"], ["duration_ms", "10"], mp3({ data: ID3.subarray(0, 300) })]);
  out.sbSmallTooLarge = await sb([["name", "big"], ["duration_ms", "10"], mp3({ data: Buffer.concat([ID3, Buffer.alloc(100)]) })]);
  out.sbSmallBody = await sb([["name", "huge"], ["duration_ms", "10"], mp3({ data: Buffer.alloc((1 << 20) + 400, 1) })]);
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
