// The admin domain on a fresh database: the platform-admin gate, bot-token
// authentication, the delivery health, public stats, the server audit list,
// the client log with the app log routes (list, health, clear), and user
// reports with the admin report routes. Run once per server and diff.
// Usage: node contract/parity/admin.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `ID${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/\b[0-9a-f]{16}\b/g, (m) => label(m));
// Live times keep their zone and whether the fraction is Go's form.
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(relabel(anon(JSON.stringify(v))))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.retry ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];
const sha = (s) => createHash("sha256").update(s).digest("hex");

const out = {};
try {
  await h.register(["root", "alice", "bob", "carol", "botowner", "bot1", "bot2", "bot3", "bot4"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  // Go caches users for 30 s: every flag is set before the user's first
  // authenticated request.
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`UPDATE users SET is_bot=1, owner_user_id='${id("botowner")}' WHERE id IN ('${id("bot1")}','${id("bot2")}')`);
  q(`UPDATE users SET is_bot=1, is_platform_banned=1 WHERE id='${id("bot3")}'`);
  q(`INSERT INTO bot_tokens(id,bot_user_id,token_hash,name) VALUES
     ('bt1','${id("bot1")}','${sha("hb_good")}','main'),
     ('bt2','${id("bot2")}','${sha("hb_revoked")}',NULL),
     ('bt3','${id("bot3")}','${sha("hb_banned")}',NULL)`);
  q(`UPDATE bot_tokens SET revoked_at=${T} WHERE id='bt2'`);
  // A token whose user stopped being a bot after it was issued.
  q(`UPDATE users SET is_bot=1 WHERE id='${id("bot4")}'`);
  q(`INSERT INTO bot_tokens(id,bot_user_id,token_hash,name) VALUES ('bt5','${id("bot4")}','${sha("hb_human")}',NULL)`);
  q(`UPDATE users SET is_bot=0 WHERE id='${id("bot4")}'`);

  // ---- gates
  const bot = (t) => ({ Authorization: `Bearer ${t}` });
  out.gate = {
    noAuth: sum(await call("GET", "/api/admin/logs/health")),
    member: sum(await call("GET", "/api/admin/logs/health", undefined, as("alice"))),
    botGood: sum(await call("GET", "/api/users/me", undefined, bot("hb_good"))),
    botAdmin: sum(await call("GET", "/api/admin/logs/health", undefined, bot("hb_good"))),
    botRevoked: sum(await call("GET", "/api/users/me", undefined, bot("hb_revoked"))),
    botBanned: sum(await call("GET", "/api/users/me", undefined, bot("hb_banned"))),
    botHuman: sum(await call("GET", "/api/users/me", undefined, bot("hb_human"))),
    botUnknown: sum(await call("GET", "/api/users/me", undefined, bot("hb_nope"))),
    botPrefixOnly: sum(await call("GET", "/api/users/me", undefined, bot("hb_"))),
  };
  out.botTokenRows = q(`SELECT id, name IS NULL, last_used_at IS NOT NULL, revoked_at IS NOT NULL FROM bot_tokens ORDER BY id`);
  out.deliveryHealth = sum(await call("GET", "/api/admin/channel-delivery/health", undefined, as("root")));
  out.deliveryHealthMember = sum(await call("GET", "/api/admin/channel-delivery/health", undefined, as("alice")));
  out.campaignMember = sum(await call("GET", "/api/admin/email-campaigns/x", undefined, as("alice")));

  // ---- stats
  out.stats = sum(await call("GET", "/api/stats"));

  // ---- audit list
  const KICK = 1 << 2, ADMIN = 1 << 9, VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("alice")}',${T}), ('s2','Other','${id("alice")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'),('s1','${id("bob")}'),('s1','${id("carol")}'),('s2','${id("alice")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('own','s1','Owner','#FF0000',9,${ADMIN},0,1,1,${T}),
     ('kick','s1','Kicker','#00FF00',5,${KICK},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','own','s1'),('${id("bob")}','kick','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T})`);
  q(`INSERT INTO audit_logs(id,server_id,actor_user_id,target_user_id,event_type,metadata,actor_snapshot,target_snapshot,created_at) VALUES
     ('a1','s1','${id("alice")}',NULL,'member_kick','{"x":"<y>"}','{"id":"i","username":"u","display_name":"D & d"}',NULL,TIMESTAMPTZ '2025-01-01 00:00:01+00'),
     ('a2','s1',NULL,'${id("bob")}','member_ban','{}','null','{"ID":"q","USERNAME":"w","avatar_url":"/a.png"}',TIMESTAMPTZ '2025-01-01 00:00:02.5+00'),
     ('a3','s1',NULL,NULL,'role_create','{}','not json','[1]',TIMESTAMPTZ '2025-01-01 00:00:02.5+00'),
     ('a4','s1',NULL,NULL,'role_update','{}','{"id":1}','',TIMESTAMPTZ '2025-01-01 00:00:03.123+00'),
     ('a5','s2',NULL,NULL,'role_delete','{}',NULL,NULL,TIMESTAMPTZ '2025-01-01 00:00:04+00')`);
  const audit = async (qs, u = "alice", s = "s1") => sum(await call("GET", `/api/servers/${s}/audit${qs}`, undefined, as(u)));
  out.audit = {
    owner: await audit(""),
    kicker: await audit("", "bob"),
    plain: await audit("", "carol"),
    nonMember: await audit("", "root"),
    limit2: await audit("?limit=2"),
    limitBad: await audit("?limit=x"),
    limit501: await audit("?limit=501"),
    beforeId: await audit("?before_id=a2"),
    beforeIdUnknown: await audit("?before_id=zz"),
    before: await audit("?before=2025-01-01T00:00:02.5Z"),
    beforeBad: await audit("?before=yesterday"),
    beforeBoth: await audit("?before=2025-01-01T00:00:02Z&before_id=a4"),
    other: await audit("", "alice", "s2"),
  };

  // ---- client log and app logs
  const clog = async (body, u = "bob") => sum(await call("POST", "/api/client-log", typeof body === "string" ? body : JSON.stringify(body), as(u)));
  out.clientLog = {
    bad: await clog("{"),
    empty: await clog(""),
    typed: await clog({ level: "info", message: "x", metadata: { a: 1 } }),
    level: await clog({ level: "debug", message: "x" }),
    blank: await clog({ level: "info", message: "   " }),
    big: await clog(JSON.stringify({ level: "info", message: "x".repeat(17000) })),
    voice: await clog({ level: "WARN", message: "voice_join_failed token=abc", metadata: { password: "p", stack: "s".repeat(5000), "x-api-key": "k", request_id: "fake", component: "comp" } }),
    shareA: await clog({ level: "info", message: "screen_share_start" }, "carol"),
    shareB: await clog({ level: "info", message: "screen_share_start" }, "carol"),
    error: await clog({ level: "error", message: "  é".repeat(150) }),
    plain: await clog({ level: "info", message: "hello", metadata: null }, "alice"),
  };
  // Ten tokens a user; errors have a reserve of five.
  const burst = [];
  for (let i = 0; i < 12; i++) burst.push((await call("POST", "/api/client-log", JSON.stringify({ level: "info", message: `b${i}` }), as("carol"))).status);
  for (let i = 0; i < 6; i++) burst.push((await call("POST", "/api/client-log", JSON.stringify({ level: "error", message: `e${i}` }), as("carol"))).status);
  out.clientLogBurst = burst;
  await sleep(2500);
  const logs = async (qs) => {
    const r = await call("GET", `/api/admin/logs${qs}`, undefined, as("root"));
    if (r.json?.data?.logs) for (const l of r.json.data.logs) { l.request_id = l.request_id ? "RID" : ""; try { const m = JSON.parse(l.metadata); if (m.request_id) m.request_id = "RID"; l.metadata = JSON.stringify(m); } catch {} }
    return sum(r);
  };
  // Only client rows: Go also stores its own warn/error lines (PARITY.md).
  out.logs = {
    voice: await logs("?category=voice"),
    share: await logs("?category=screen_share"),
    client: await logs("?category=client&limit=3"),
    clientPage2: await logs("?category=client&limit=3&offset=3"),
    search: await logs("?search=hello"),
    searchUser: await logs("?search=caro&category=screen_share"),
    level: await logs("?level=warn&category=voice"),
    badFrom: await logs("?from=nope"),
    badTo: await logs("?to=2025-13-01T00:00:00Z"),
    future: await logs("?category=client&from=2099-01-01T00:00:00Z"),
    old: await logs("?category=voice&from=2000-01-01T00:00:00Z"),
    to: await logs("?category=voice&to=2000-01-01T00:00:00Z"),
    hugeOffset: await logs("?category=client&offset=99999999999999999999"),
    component: await logs("?component=comp"),
    eventCode: await logs("?event_code=APP_ERROR&category=client"),
  };
  const health = (await call("GET", "/api/admin/logs/health", undefined, as("root"))).json.data;
  out.health = { ...health, last_success_at: health.last_success_at ? "set" : "" };
  out.appRows = q(`SELECT level, category, user_id IS NOT NULL, message, metadata, request_id <> '', event_code, component, error_kind, occurrence_count, last_seen_at >= created_at
     FROM app_logs WHERE category IN ('client','voice','screen_share') ORDER BY message, level`);
  q(`INSERT INTO app_logs(id,level,category,message,metadata,created_at) VALUES ('old1','info','client','ancient','{}',TIMESTAMPTZ '2000-01-01 00:00:00+00')`);
  out.clear = sum(await call("DELETE", "/api/admin/logs", undefined, as("root")));
  out.afterClear = q(`SELECT count(*) FROM app_logs WHERE category IN ('client','voice','screen_share')`);

  // ---- reports
  const report = async (target, body, u = "bob") => sum(await call("POST", `/api/users/${target}/report`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const D = "this is long enough";
  const sent = await call("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "rude" }), as("carol"));
  const mid = sent.json.data.id;
  out.reports = {
    bad: await report(id("carol"), "{"),
    typed: await report(id("carol"), { reason: 1 }),
    reason: await report(id("carol"), { reason: "Spam", description: D }),
    short: await report(id("carol"), { reason: "spam", description: "   short    " }),
    long: await report(id("carol"), { reason: "spam", description: "é".repeat(1001) }),
    kind: await report(id("carol"), { reason: "spam", description: D, source_kind: "x" }),
    srcMissing: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_message_id: "m" }),
    srcServer: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_channel_id: "t1", source_message_id: "m" }),
    privateServer: await report(id("carol"), { reason: "spam", description: D, source_kind: "dm", source_server_id: "s", source_channel_id: "c", source_message_id: "m" }),
    consent: await report(id("carol"), { reason: "spam", description: D, evidence_content: "x" }),
    evidenceLong: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid, evidence_consent: true, evidence_content: "a".repeat(1000) }),
    redacted: await report(id("carol"), { reason: "token=secret", description: D }),
    self: await report(id("bob"), { reason: "spam", description: D }),
    missing: await report("nobody", { reason: "spam", description: D }),
    msgUnknown: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: "nomsg" }),
    msgWrongAuthor: await report(id("alice"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid }),
    msgNoAccess: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid }, "root"),
    msg: await report(id("carol"), { reason: "harassment", description: `  ${D} <b>  `, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid, evidence_consent: true, evidence_content: "  rude  " }),
    msgAgain: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid }),
    msgNoConsent: await report(id("carol"), { reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: mid }, "alice"),
    plain: await report(id("carol"), { reason: "other", description: D, extra: 1 }),
    plainAgain: await report(id("carol"), { reason: "spam", description: D }),
    byAlice: await report(id("bob"), { reason: "impersonation", description: D }, "alice"),
  };
  q(`INSERT INTO report_attachments(id,report_id,filename,file_url,file_size,mime_type,created_at)
     SELECT 'ra1', id, 'e.png', '/api/uploads/e.png', 12, 'image/png', ${T} FROM reports WHERE reason='harassment'`);
  q(`INSERT INTO report_attachments(id,report_id,filename,file_url,created_at)
     SELECT 'ra2', id, 'f.bin', '/api/uploads/f.bin', ${T} FROM reports WHERE reason='harassment'`);
  const reports = async (qs) => sum(await call("GET", `/api/admin/reports${qs}`, undefined, as("root")));
  const firstId = q(`SELECT id FROM reports WHERE reason='other'`);
  const setStatus = async (rid, body) => sum(await call("PATCH", `/api/admin/reports/${rid}/status`, typeof body === "string" ? body : JSON.stringify(body), as("root")));
  out.adminReports = {
    all: await reports(""),
    limit1: await reports("?limit=1&offset=1"),
    limitBig: await reports("?limit=400"),
    limitBad: await reports("?limit=-3&offset=-1"),
    member: sum(await call("GET", "/api/admin/reports", undefined, as("alice"))),
    statusBad: await setStatus(firstId, { status: "done" }),
    statusBody: await setStatus(firstId, "["),
    statusMissing: await setStatus("nope", { status: "resolved" }),
    statusOk: await setStatus(firstId, { status: "resolved" }),
    pending: await reports("?status=pending"),
    resolved: await reports("?status=resolved"),
  };
  out.reportRows = q(`SELECT reporter_id, reported_user_id, reason, description, status, resolved_by IS NOT NULL, resolved_at IS NOT NULL,
     source_kind, source_server_id, source_channel_id, source_message_id IS NOT NULL, evidence_content, evidence_shared FROM reports ORDER BY reason`).split("\n");
  q(`DELETE FROM reports`);
  out.emptyReports = await reports("");
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(JSON.parse(anon(JSON.stringify(out))));
