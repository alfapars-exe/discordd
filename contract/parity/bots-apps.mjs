// The application registry on a fresh database: manifests (the strict
// body with its nested actions, the validation, owner-only writes, the
// action rows replaced), installations (the permission gate, scopes,
// the bot's server membership row and its live server index on the bot
// gateway, revocation and reinstall), the actions a member may use, and
// invocations (channel permission, the frame the bot receives with and
// without message content, test invocations, completion by the bot with
// its scope, expiry and revocation rules, reading one back). Frames the
// bot gateway receives are compared per step.
// Usage: node contract/parity/bots-apps.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { randomBytes } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Random ids (16 and 32 hex) get labels in the order first seen.
const labels = new Map();
const relabel = (s) => s.replace(/\b[0-9a-f]{32}\b|\b[0-9a-f]{16}\b/g, (m) => {
  if (!labels.has(m)) labels.set(m, `ID${labels.size + 1}`);
  return labels.get(m);
});
const maskTimes = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? "<no data>" : JSON.parse(maskTimes(relabel(anon(JSON.stringify(v))))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];
const bearer = (t) => ({ Authorization: `Bearer ${t}` });

function frameOut(opcode, payload) {
  const data = Buffer.from(payload);
  const mask = randomBytes(4);
  const head = Buffer.from([0x80 | opcode, 0x80 | data.length]);
  const body = Buffer.alloc(data.length);
  for (let i = 0; i < data.length; i++) body[i] = data[i] ^ mask[i % 4];
  return Buffer.concat([head, mask, body]);
}
// The bot gateway with a bot token: text frames collected, pings answered.
const gateway = (token) => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path: "/api/bot/gateway", agent: false, headers: {
    Authorization: `Bearer ${token}`, Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13",
    "Sec-WebSocket-Key": randomBytes(16).toString("base64") } });
  req.on("error", reject);
  req.on("response", (res) => reject(new Error(`gateway refused: ${res.statusCode}`)));
  req.on("upgrade", (res, socket, head) => {
    const frames = [];
    let buf = head;
    const parse = () => {
      for (;;) {
        if (buf.length < 2) return;
        const op = buf[0] & 0x0f;
        let len = buf[1] & 0x7f, off = 2;
        if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
        else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
        if (buf.length < off + len) return;
        const p = buf.subarray(off, off + len);
        buf = buf.subarray(off + len);
        if (op === 1) frames.push(JSON.parse(p.toString("utf8")));
        else if (op === 9) socket.write(frameOut(10, p));
      }
    };
    socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
    socket.on("error", () => {});
    parse();
    resolve({ take: () => frames.splice(0), end: () => { try { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); } catch {} } });
  });
  req.end();
});
// The frames since the last step, without presence noise, normalised and sorted.
const step = async (c, wait = 600) => {
  await sleep(wait);
  return c.take().filter((f) => !["presence_update", "ready"].includes(f.op)).map((f) => {
    const g = { ...f };
    if (typeof g.seq === "number") g.seq = "N";
    if (typeof g.channel_sequence === "number") g.channel_sequence = "N";
    if (typeof g.event_id === "string") g.event_id = g.event_id.replace(/\d+$/, "N");
    return JSON.stringify(norm(g));
  }).sort();
};

const out = {};
const socks = [];
try {
  await h.register(["owner", "alice", "bob", "carol", "dave", "erin", "frank"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, APPS = 1 << 22;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob", "carol", "erin", "frank"].map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('every2','s2','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('apps','s1','Apps','#00FF00',5,${VIEW | READ | SEND | APPS},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','apps','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1'),('${id("erin")}','every','s1'),('${id("frank")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s1','hidden','text',1,${T}), ('tx','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','t1','${id("bob")}','hello <app> & "quotes"',${T}),
     ('m2','t2','${id("alice")}','secret',${T}), ('mx','tx','${id("owner")}','other server',${T}), ('m3','t1','${id("bob")}','',${T})`);

  const mkBot = async (u, username) => (await call("POST", "/api/bots", JSON.stringify({ username, display_name: username === "helper" ? "Helper <1>" : "" }), as(u))).json?.data;
  const helper = await mkBot("alice", "helper");
  const bare = await mkBot("alice", "bare");
  const bobbot = await mkBot("bob", "bobbot");
  const H = helper.bot.id, B = bobbot.bot.id, BARE = bare.bot.id;
  const gw = await gateway(helper.token);
  socks.push(gw);
  const gwB = await gateway(bobbot.token);
  socks.push(gwB);
  await sleep(500);
  gw.take(); gwB.take();

  const body = (b) => (typeof b === "string" ? b : JSON.stringify(b));
  const put = (bot, b, hdr = as("alice")) => call("PUT", `/api/bots/${bot}/manifest`, body(b), hdr);
  out.putAsBot = sum(await put(H, {}, bearer(helper.token)));
  for (const [name, b] of Object.entries({
    empty: "", arr: "[]", unknown: { x: 1 }, nestedUnknown: { actions: [{ name: "a", label: "A", x: 1 }] },
    trailing: '{"description":"x"} {}', trailingSpace: '{"description":"x"}  \n', big: { description: "d".repeat(33000) },
    typedBool: { test_mode: "yes" }, actionsObj: { actions: {} }, actionNum: { actions: [1] }, posFrac: { actions: [{ name: "a", label: "A", position: 1.5 }] },
    posBig: { actions: [{ name: "a", label: "A", position: 1e30 }] }, nameNum: { actions: [{ name: 5, label: "A" }] },
    descLong: { description: "é".repeat(251) }, descTrim: { description: `  ${"d".repeat(500)}  ` },
    tooMany: { actions: Array.from({ length: 11 }, (_, i) => ({ name: `a${i}`, label: "L" })) },
    badName: { actions: [{ name: "Bad", label: "L" }] }, longName: { actions: [{ name: "a".repeat(33), label: "L" }] },
    emptyLabel: { actions: [{ name: "a", label: "   " }] }, longLabel: { actions: [{ name: "a", label: "ç".repeat(33) }] },
    dup: { actions: [{ name: "a", label: "L" }, { name: " a ", label: "M" }] },
  })) out[`put_${name}`] = sum(await put(H, b));
  out.putNotOwner = sum(await put(H, { description: "x" }, as("bob")));
  out.putMissing = sum(await put("nobot", { description: "x" }));
  out.put = sum(await put(H, { description: " Helper app <b> ", test_mode: true, actions: [
    { name: " echo ", label: " Echo <it> " }, { id: "zz", application_id: "other", name: "count", label: "Count", context: "user", position: 9 }] }));
  out.actionRows1 = relabel(q(`SELECT a.id, a.name, a.label, a.context, a.position FROM application_actions a ORDER BY a.position`));
  out.putAgain = sum(await put(H, '{"Description":"v2","TEST_MODE":true,"actions":[{"name":"echo","label":"Echo"}],"actions":[{"name":"ping"},{"name":"pong","label":"Pong"}]}'));
  out.putNull = sum(await put(BARE, "null"));
  out.putBob = sum(await put(B, { description: "bob's", test_mode: false, actions: [{ name: "flag", label: "Flag" }] }, as("bob")));
  out.manifestRows = relabel(anon(q(`SELECT bot_user_id, description, test_mode FROM application_manifests ORDER BY description`)));
  out.actionRows = relabel(anon(q(`SELECT bot_user_id, name, label, context, position, length(id) FROM application_actions ORDER BY bot_user_id, position`))).split("\n").sort();
  out.listAlice = sum(await call("GET", "/api/application-manifests", undefined, as("alice")));
  out.listCarol = sum(await call("GET", "/api/application-manifests", undefined, as("carol")));
  out.listAsBot = sum(await call("GET", "/api/application-manifests", undefined, bearer(helper.token)));
  const actions = Object.fromEntries(q(`SELECT name, id FROM application_actions`).split("\n").map((l) => l.split("|")));

  // Installations.
  const inst = (s, bot, b, u = "alice") => call("PUT", `/api/servers/${s}/applications/${bot}`, body(b), as(u));
  out.installNoPerm = sum(await inst("s1", H, { scopes: ["read_message"] }, "bob"));
  out.installNotMember = sum(await inst("s1", H, { scopes: ["read_message"] }, "dave"));
  for (const [name, b] of Object.entries({
    empty: "", nul: "null", none: { scopes: [] }, nulScopes: { scopes: null }, bad: { scopes: ["admin"] }, dup: { scopes: ["read_message", " read_message"] },
    unknown: { scopes: ["read_message"], x: 1 }, typed: { scopes: "read_message" }, big: { scopes: ["read_message"], pad: "x".repeat(5000) },
    elemNull: { scopes: [null] },
  })) out[`install_${name}`] = sum(await inst("s1", H, b));
  out.installNoManifest = sum(await inst("s1", "nobot", { scopes: ["read_message"] }));
  out.installBareUser = sum(await inst("s1", id("carol"), { scopes: ["read_message"] }));
  out.install = sum(await inst("s1", H, { scopes: [" read_message "] }));
  out.installFrames = await step(gw);
  out.installBob = sum(await inst("s1", B, { SCOPES: ["send_response"] }, "owner"));
  out.installBare = sum(await inst("s1", BARE, { scopes: ["send_response", "read_message"] }));
  out.memberRows = relabel(anon(q(`SELECT user_id FROM server_members WHERE server_id='s1' ORDER BY user_id`))).split("\n").sort();
  out.installRows = relabel(anon(q(`SELECT bot_user_id, server_id, scopes, installed_by, revoked_at IS NULL FROM application_installations ORDER BY installed_at`)));

  // The bot now gets the server's bot-readable events.
  out.sendAfterInstall = sum(await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "after install" }), as("bob")));
  out.sendFrames = await step(gw, 1500);
  out.sendFramesBob = await step(gwB, 10);
  // A server-wide event the hub sends to every connection in the server
  // index: the installed bot gets it, the uninstalled one does not.
  out.kickErin = (await call("DELETE", `/api/servers/s1/members/${id("erin")}`, "", as("owner"))).status;
  out.kickErinFrames = await step(gw, 1000);
  out.kickErinFramesBob = await step(gwB, 10);

  out.listInst = sum(await call("GET", "/api/servers/s1/applications", undefined, as("alice")));
  out.listInstNoPerm = sum(await call("GET", "/api/servers/s1/applications", undefined, as("bob")));
  out.listInstEmpty = sum(await call("GET", "/api/servers/s2/applications", undefined, as("owner")));
  out.available = sum(await call("GET", "/api/servers/s1/application-actions", undefined, as("bob")));
  out.availableEmpty = sum(await call("GET", "/api/servers/s2/application-actions", undefined, as("owner")));
  out.availableNotMember = sum(await call("GET", "/api/servers/s1/application-actions", undefined, as("dave")));
  out.availableAsBot = sum(await call("GET", "/api/servers/s1/application-actions", undefined, bearer(helper.token)));

  // Invocations.
  const inv = (ch, msg, action, u = "bob", hdr = as(u), s = "s1") => call("POST", `/api/servers/${s}/channels/${ch}/messages/${msg}/application-actions/${action}`, "", hdr);
  out.invokeAsBot = sum(await inv("t1", "m1", actions.ping, "", bearer(helper.token)));
  out.invokeHidden = sum(await inv("t2", "m2", actions.ping, "carol"));
  out.invokeOtherServerChannel = sum(await inv("tx", "mx", actions.ping));
  out.invokeMissingChannel = sum(await inv("nochan", "m1", actions.ping));
  out.invokeWrongMessage = sum(await inv("t1", "m2", actions.ping));
  out.invokeMissingAction = sum(await inv("t1", "m1", "noaction"));
  out.invokeNotMember = sum(await inv("t1", "m1", actions.ping, "dave"));
  const i1 = await inv("t1", "m1", actions.ping);
  out.invoke = sum(i1);
  out.invokeFrames = await step(gw);
  out.invokeFramesBob = await step(gwB, 10);
  const i2 = await inv("t1", "m3", actions.flag, "alice");
  out.invokeBob = sum(i2);
  out.invokeBobFrames = await step(gwB);
  out.invokeBobFramesHelper = await step(gw, 10);
  const i3 = await inv("t1", "m1", actions.pong);
  const i4 = await inv("t1", "m1", actions.flag);
  await step(gw, 300); await step(gwB, 10);
  out.invocationRows = relabel(anon(q(`SELECT id, action_id, bot_user_id, actor_user_id, server_id, channel_id, message_id, is_test, allow_response, status, expires_at - created_at BETWEEN interval '119 seconds' AND interval '121 seconds' FROM application_invocations ORDER BY created_at`)));

  const getInv = (iid, u = "bob", hdr = as(u)) => call("GET", `/api/application-invocations/${iid}`, undefined, hdr);
  out.getInv = sum(await getInv(i1.json?.data?.id));
  out.getInvOther = sum(await getInv(i1.json?.data?.id, "alice"));
  out.getInvMissing = sum(await getInv("nope"));
  out.getInvAsBot = sum(await getInv(i1.json?.data?.id, "", bearer(helper.token)));

  const done = (iid, b, tok = helper.token) => call("POST", `/api/application-invocations/${iid}/complete`, body(b), bearer(tok));
  out.completeHuman = sum(await call("POST", `/api/application-invocations/${i1.json?.data?.id}/complete`, JSON.stringify({ status: "succeeded" }), as("bob")));
  for (const [name, b] of Object.entries({
    empty: "", unknown: { status: "succeeded", x: 1 }, badStatus: { status: "done" }, pending: { status: "pending" },
    longText: { status: "succeeded", result_text: "r".repeat(2001) }, badCode: { status: "failed", error_code: "Bad-Code" },
    typed: { status: "succeeded", result_text: 5 }, big: { status: "succeeded", result_text: "r".repeat(9000) },
  })) out[`complete_${name}`] = sum(await done(i1.json?.data?.id, b));
  // helper holds read_message only: no response text allowed.
  out.completeNoResponseScope = sum(await done(i1.json?.data?.id, { status: "succeeded", result_text: "hi" }));
  out.completeWrongBot = sum(await done(i1.json?.data?.id, { status: "failed" }, bobbot.token));
  out.complete = sum(await done(i1.json?.data?.id, { status: "failed", result_text: null, error_code: "rate_limited" }));
  out.completeAgain = sum(await done(i1.json?.data?.id, { status: "failed" }));
  out.getDone = sum(await getInv(i1.json?.data?.id));
  out.completeBob = sum(await done(i2.json?.data?.id, { status: "succeeded", result_text: "<done> & ok" }, bobbot.token));
  out.getBob = sum(await getInv(i2.json?.data?.id, "alice"));
  q(`UPDATE application_invocations SET expires_at = now() - interval '1 second' WHERE id='${i3.json?.data?.id}'`);
  out.getExpired = sum(await getInv(i3.json?.data?.id));
  out.completeExpired = sum(await done(i3.json?.data?.id, { status: "succeeded" }));

  // Test invocations.
  const test = (bot, action, hdr = as("alice")) => call("POST", `/api/bots/${bot}/actions/${action}/test`, "", hdr);
  out.testAsBot = sum(await test(H, actions.ping, bearer(helper.token)));
  out.testNotOwner = sum(await test(H, actions.ping, as("bob")));
  out.testWrongBot = sum(await test(BARE, actions.ping));
  out.testOffMode = sum(await test(B, actions.flag, as("bob")));
  const t1 = await test(H, actions.pong);
  out.test = sum(t1);
  out.testFrames = await step(gw);

  // Revocation.
  const revoke = (s, bot, u = "alice") => call("DELETE", `/api/servers/${s}/applications/${bot}`, "", as(u));
  out.revokeNoPerm = sum(await revoke("s1", H, "bob"));
  out.revokeMissing = sum(await revoke("s1", "nobot"));
  out.revoke = sum(await revoke("s1", H));
  out.revokeAgain = sum(await revoke("s1", H));
  out.revokeFrames = await step(gw);
  out.completeRevoked = sum(await done(i4.json?.data?.id, { status: "succeeded" }, bobbot.token));
  out.revokeBob = sum(await revoke("s1", B));
  out.completeAfterRevoke = sum(await done(i4.json?.data?.id, { status: "succeeded", result_text: "late" }, bobbot.token));
  out.completeTestAfterRevoke = sum(await done(t1.json?.data?.id, { status: "succeeded", result_text: "test ok" }));
  out.getTest = sum(await getInv(t1.json?.data?.id, "alice"));
  out.sendAfterRevoke = (await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "after revoke" }), as("bob"))).status;
  out.sendAfterRevokeFrames = await step(gw, 1500);
  out.kickFrank = (await call("DELETE", `/api/servers/s1/members/${id("frank")}`, "", as("owner"))).status;
  out.kickFrankFrames = await step(gw, 1000);
  out.listInstAfter = sum(await call("GET", "/api/servers/s1/applications", undefined, as("alice")));
  out.availableAfter = sum(await call("GET", "/api/servers/s1/application-actions", undefined, as("bob")));
  out.invokeRevoked = sum(await inv("t1", "m1", actions.ping));
  out.membersAfter = relabel(anon(q(`SELECT user_id FROM server_members WHERE server_id='s1' ORDER BY user_id`))).split("\n").sort();
  out.reinstall = sum(await inst("s1", H, { scopes: ["send_response"] }, "owner"));
  out.reinstallRows = relabel(anon(q(`SELECT bot_user_id, scopes, installed_by, revoked_at IS NULL FROM application_installations ORDER BY bot_user_id`))).split("\n").sort();
  out.sendAfterReinstall = (await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "after reinstall" }), as("bob"))).status;
  out.sendAfterReinstallFrames = await step(gw, 1500);
  out.invocationRowsEnd = relabel(anon(q(`SELECT status, result_text, error_code, completed_at IS NULL, is_test FROM application_invocations ORDER BY created_at`)));
  // Path ids that unescape to invalid UTF-8 reach the queries as Go's raw bytes.
  out.badPut = sum(await put("%FF", { description: "x" }));
  out.badInstall = sum(await inst("s1", "ab%C3", { scopes: ["read_message"] }));
  out.badRevoke = sum(await revoke("s1", "%FF"));
  out.badInvoke = sum(await inv("t1", "m1", "%FF"));
  out.badInvokeMsg = sum(await inv("t1", "%E2%82%20", actions.ping));
  out.badTest = sum(await test(H, "%FF"));
  out.badGet = sum(await getInv("%FF"));
  out.badComplete = sum(await done("%FF", { status: "failed" }));
  // Go's completion statement cannot be prepared on PostgreSQL.
  out.completeUnprepared = /could not determine data type of parameter/.test(h.log());
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
for (const s of socks) s.end();
h.done(out);
