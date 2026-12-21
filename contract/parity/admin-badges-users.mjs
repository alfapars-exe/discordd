// Badges and the database-only admin user and server routes on a fresh
// database. Run once per server and diff.
// Usage: node contract/parity/admin-badges-users.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `ID${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/"([0-9a-f]{16})"/g, (_, m) => `"${label(m)}"`);
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
// Floats become strings first: the harness's id masking would eat their digits.
const floats = (s) => s.replace(/"storage_mb":([-0-9.e+]+)/g, (_, f) => `"storage_mb":"F${f.replace(/[.]/g, "_")}"`);
const norm = (v) => (v === undefined ? null : JSON.parse(mask(relabel(anon(floats(JSON.stringify(v)))))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];

const out = {};
try {
  await h.register(["root", "root2", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = (s) => `TIMESTAMPTZ '${s}'`;
  q(`UPDATE users SET is_platform_admin=1 WHERE id IN ('${id("root")}','${id("root2")}')`);
  q(`UPDATE users SET is_platform_banned=1 WHERE id='${id("dave")}'`);
  q(`UPDATE users SET created_at=${T("2025-01-0" + "1 00:00:00+00")} + (CASE username WHEN 'root' THEN 1 WHEN 'root2' THEN 2 WHEN 'alice' THEN 3 WHEN 'bob' THEN 4 WHEN 'carol' THEN 5 ELSE 6 END) * INTERVAL '1 second'`);
  const R = as("root");
  const json = (v) => (typeof v === "string" ? v : JSON.stringify(v));

  // ---- badges
  const b = async (m, p, body, u = R) => sum(await call(m, p, body === undefined ? undefined : json(body), u));
  out.badges = {
    listEmpty: await b("GET", "/api/badges", undefined, as("alice")),
    createMember: await b("POST", "/api/badges", { name: "x" }, as("alice")),
    createBad: await b("POST", "/api/badges", "{"),
    createTyped: await b("POST", "/api/badges", { name: 1 }),
    noName: await b("POST", "/api/badges", { icon_type: "builtin", color1: "#fff" }),
    longName: await b("POST", "/api/badges", { name: "ç".repeat(21), icon_type: "builtin", color1: "#fff" }),
    steer: await b("POST", "/api/badges", { name: "a\u202eb", icon_type: "builtin", color1: "#fff" }),
    iconType: await b("POST", "/api/badges", { name: "ok", icon_type: "x", color1: "#fff" }),
    color1: await b("POST", "/api/badges", { name: "ok", icon_type: "custom" }),
    ok1: await b("POST", "/api/badges", { name: "ç".repeat(20), icon: "star", icon_type: "builtin", color1: "#f00", color2: "#0f0", extra: 1 }),
    ok2: await b("POST", "/api/badges", { name: "<two>", icon: "/api/uploads/badges/x.png", icon_type: "custom", color1: "#00f", color2: null }),
    ok3: await b("POST", "/api/badges", { name: "three", icon_type: "builtin", color1: "#111" }),
    ok4: await b("POST", "/api/badges", { name: "four", icon_type: "builtin", color1: "#222" }),
  };
  const bid = (name) => q(`SELECT id FROM badges WHERE name='${name}'`);
  const [b2, b3, b4] = [bid("<two>"), bid("three"), bid("four")];
  const b1 = q(`SELECT id FROM badges WHERE icon='star'`);
  out.badges.list = await b("GET", "/api/badges", undefined, as("bob"));
  out.badges.updateMissing = await b("PATCH", "/api/badges/nope", { name: "x" });
  out.badges.updateBadBody = await b("PATCH", "/api/badges/nope", "[");
  out.badges.updateNoName = await b("PATCH", `/api/badges/${b2}`, { icon_type: "zzz" });
  out.badges.updateCheck = await b("PATCH", `/api/badges/${b2}`, { name: "renamed", icon_type: "zzz", color1: "" });
  out.badges.update = await b("PATCH", `/api/badges/${b2}`, { name: "renamed", icon: "i", icon_type: "custom", color1: "", color2: "#123" });
  out.badges.assignBad = await b("POST", `/api/badges/${b1}/assign`, "{");
  out.badges.assignNoUser = await b("POST", `/api/badges/${b1}/assign`, {});
  out.badges.assignMissing = await b("POST", `/api/badges/nope/assign`, { user_id: id("alice") });
  out.badges.assign1 = await b("POST", `/api/badges/${b1}/assign`, { user_id: id("alice") });
  out.badges.assign2 = await b("POST", `/api/badges/${b2}/assign`, { user_id: id("alice") });
  out.badges.assign3 = await b("POST", `/api/badges/${b3}/assign`, { user_id: id("alice") });
  out.badges.assign4 = await b("POST", `/api/badges/${b4}/assign`, { user_id: id("alice") });
  out.badges.assignBob = await b("POST", `/api/badges/${b4}/assign`, { user_id: id("bob") });
  out.badges.userBadges = await b("GET", `/api/users/${id("alice")}/badges`, undefined, as("carol"));
  out.badges.userNone = await b("GET", `/api/users/nobody/badges`, undefined, as("carol"));
  out.badges.unassignMissing = await b("DELETE", `/api/badges/${b4}/assign/${id("alice")}`);
  out.badges.unassign = await b("DELETE", `/api/badges/${b3}/assign/${id("alice")}`);
  out.badges.deleteMissing = await b("DELETE", "/api/badges/nope");
  out.badges.delete = await b("DELETE", `/api/badges/${b1}`);
  out.badges.after = await b("GET", `/api/users/${id("alice")}/badges`, undefined, as("carol"));
  out.badgeRows = q(`SELECT name, icon, icon_type, color1, color2, created_by IS NOT NULL FROM badges ORDER BY name`);
  out.userBadgeRows = q(`SELECT u.username, b.name, ub.assigned_by IS NOT NULL FROM user_badges ub JOIN badges b ON b.id=ub.badge_id JOIN users u ON u.id=ub.user_id ORDER BY b.name, u.username`);

  // ---- admin users and servers
  q(`INSERT INTO servers(id,name,owner_id,created_at,icon_url,last_voice_activity) VALUES
     ('s1','Main','${id("alice")}',${T("2025-02-01 00:00:00+00")},'/i.png',NULL),
     ('s2','Voice','${id("bob")}',${T("2025-02-02 00:00:00+00")},NULL,${T("2025-06-01 12:00:00.5+00")}),
     ('s3','Gone','${id("carol")}',${T("2025-02-03 00:00:00+00")},NULL,NULL)`);
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed) VALUES ('lk1','ws://127.0.0.1:1','k','s',1)`);
  q(`UPDATE servers SET livekit_instance_id='lk1' WHERE id='s2'`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'),('s1','${id("bob")}'),('s2','${id("bob")}')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T("2025-02-01 00:00:00+00")})`);
  for (const [i, u, at] of [["m1", "alice", "2025-03-01 00:00:00.123456+00"], ["m2", "alice", "2025-03-02 00:00:00+00"], ["m3", "bob", "2025-03-03 00:00:00+00"]])
    q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('${i}','t1','${id(u)}','x',${T(at)})`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,created_at) VALUES ('at1','m1','a','/a',1234567,${T("2025-03-01 00:00:00+00")}),('at2','m2','b','/b',1,${T("2025-03-01 00:00:00+00")})`);
  q(`INSERT INTO bans(server_id,user_id,username,banned_by,created_at) VALUES ('s1','${id("carol")}','carol','${id("alice")}',${T("2025-03-01 00:00:00+00")})`);
  q(`UPDATE users SET last_voice_activity=${T("2025-09-09 09:09:09+00")} WHERE id='${id("bob")}'`);
  out.listUsers = sum(await call("GET", "/api/admin/users", undefined, R));
  out.listServers = sum(await call("GET", "/api/admin/servers", undefined, R));
  out.listUsersMember = sum(await call("GET", "/api/admin/users", undefined, as("alice")));

  const u = async (m, p, body) => sum(await call(m, p, body === undefined ? undefined : json(body), R));
  out.users = {
    banSelf: await u("POST", `/api/admin/users/${id("root")}/ban`, {}),
    banBody: await u("POST", `/api/admin/users/${id("alice")}/ban`, "{"),
    banTyped: await u("POST", `/api/admin/users/${id("alice")}/ban`, { delete_messages: "yes" }),
    banMissing: await u("POST", "/api/admin/users/nobody/ban", {}),
    banAdmin: await u("POST", `/api/admin/users/${id("root2")}/ban`, { reason: "r" }),
    banBanned: await u("POST", `/api/admin/users/${id("dave")}/ban`, {}),
    ban: await u("POST", `/api/admin/users/${id("alice")}/ban`, { reason: "spam <x>", delete_messages: true }),
    banPlain: await u("POST", `/api/admin/users/${id("carol")}/ban`, {}),
    unbanSelf: await u("DELETE", `/api/admin/users/${id("root")}/ban`),
    unbanMissing: await u("DELETE", "/api/admin/users/nobody/ban"),
    unbanNot: await u("DELETE", `/api/admin/users/${id("bob")}/ban`),
    unban: await u("DELETE", `/api/admin/users/${id("carol")}/ban`),
    adminSelf: await u("PATCH", `/api/admin/users/${id("root")}/platform-admin`, { is_admin: false }),
    adminBody: await u("PATCH", `/api/admin/users/${id("bob")}/platform-admin`, "x"),
    adminMissing: await u("PATCH", "/api/admin/users/nobody/platform-admin", { is_admin: true }),
    adminOn: await u("PATCH", `/api/admin/users/${id("bob")}/platform-admin`, { is_admin: true }),
    adminOff: await u("PATCH", `/api/admin/users/${id("root2")}/platform-admin`, {}),
  };
  out.userRows = q(`SELECT username, is_platform_admin, is_platform_banned, platform_ban_reason, platform_banned_by IS NOT NULL AND platform_banned_by <> '', platform_banned_at IS NOT NULL, token_version FROM users ORDER BY username`);
  out.messageRows = q(`SELECT id FROM messages ORDER BY id`);

  // ---- LiveKit instances (database only)
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed,max_servers,hetzner_server_id,priority,created_at) VALUES
     ('lk2','wss://self','k','s',0,0,'',50,${T("2025-04-01 00:00:00.25+00")}),
     ('lk3','wss://full','k','s',1,1,'h1',100,${T("2025-04-02 00:00:00+00")}),
     ('lk4','wss://empty','k','s',1,0,'',100,${T("2025-04-03 00:00:00+00")})`);
  q(`UPDATE livekit_instances SET created_at=${T("2025-04-04 00:00:00+00")}, priority=100 WHERE id='lk1'`);
  q(`UPDATE servers SET livekit_instance_id='lk3' WHERE id='s3'`);
  const lk = async (m, p, body) => sum(await call(m, p, body === undefined ? undefined : json(body), R));
  out.livekit = {
    list: await lk("GET", "/api/admin/livekit-instances"),
    get: await lk("GET", "/api/admin/livekit-instances/lk3"),
    getMissing: await lk("GET", "/api/admin/livekit-instances/nope"),
    member: sum(await call("GET", "/api/admin/livekit-instances", undefined, as("carol"))),
    migrateBody: await lk("PATCH", "/api/admin/servers/s1/instance", "{"),
    migrateEmpty: await lk("PATCH", "/api/admin/servers/s1/instance", { livekit_instance_id: "  " }),
    migrateNoServer: await lk("PATCH", "/api/admin/servers/nope/instance", { livekit_instance_id: "lk1" }),
    migrateSame: await lk("PATCH", "/api/admin/servers/s2/instance", { livekit_instance_id: " lk1 " }),
    migrateNoTarget: await lk("PATCH", "/api/admin/servers/s1/instance", { livekit_instance_id: "nope" }),
    migrateFull: await lk("PATCH", "/api/admin/servers/s1/instance", { livekit_instance_id: "lk3" }),
    migrate: await lk("PATCH", "/api/admin/servers/s1/instance", { livekit_instance_id: "lk4" }),
    migrate2: await lk("PATCH", "/api/admin/servers/s2/instance", { livekit_instance_id: "lk2" }),
    deleteMissing: await lk("DELETE", "/api/admin/livekit-instances/nope"),
    deleteSelf: await lk("DELETE", "/api/admin/livekit-instances/lk2"),
    deleteNoTarget: await lk("DELETE", "/api/admin/livekit-instances/lk3"),
    deleteSameTarget: await lk("DELETE", "/api/admin/livekit-instances/lk3?migrate_to=lk3"),
    deleteBadTarget: await lk("DELETE", "/api/admin/livekit-instances/lk3?migrate_to=nope"),
    deleteMigrate: await lk("DELETE", "/api/admin/livekit-instances/lk3?migrate_to=lk4"),
    deleteEmpty: await lk("DELETE", "/api/admin/livekit-instances/lk1"),
    after: await lk("GET", "/api/admin/livekit-instances"),
  };
  out.livekitRows = q(`SELECT id, server_count FROM livekit_instances ORDER BY id`);
  out.serverInstances = q(`SELECT id, livekit_instance_id FROM servers ORDER BY id`);
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(JSON.parse(anon(JSON.stringify(out))));
