// Servers, roles, categories and channels on a fresh database written
// behind the server's back: the membership and permission gates (members,
// strangers, missing permissions, admin bypass), the server list (order,
// game-activity audience), one server, the role and category lists (empty
// ones are null), and the grouped channel list with role overrides (denied,
// granted, allow beating deny), admins seeing empty categories,
// uncategorized and orphaned channels, threads left out, and rows Go cannot
// scan (NULL text, a BIGINT bool of 2). Run once per server and diff.
// Usage: node contract/parity/servers.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? r.text : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data)))), anon(r.text)];
// A route whose handler is not ported on one side: only the gate's refusal
// is comparable; anything past the gate is "passed".
const gateErrors = ["you are not a member of this server", "insufficient permissions", "failed to get user roles",
  "failed to check server membership", "user not found in context", "serverId is required"];
const gate = (r) => (gateErrors.includes(r.json?.error) || r.status === 401 ? sum(r).slice(0, 4) : "passed");

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dana", "erin"]);
  const id = (u) => users[u].id;
  const T = (s) => `TIMESTAMPTZ '2026-0${s} 10:11:12.345678+00'`;
  // s1: the main server. owner holds the owner role (admin), alice a
  // moderator role, bob only @everyone, dana a role that lacks view but is
  // granted it on one channel, erin a role whose override is both allowed
  // and denied. carol is no member.
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret) VALUES ('lk1','wss://lk.invalid','k','s')`);
  q(`INSERT INTO servers(id,name,icon_url,owner_id,invite_required,livekit_instance_id,created_at,e2ee_enabled,afk_timeout_minutes,is_community) VALUES
     ('s1','Main <&> "quoted"','https://x/i.png','${id("owner")}',1,'lk1',${T("1-02")},1,30,1),
     ('s2','Empty',NULL,'${id("owner")}',0,NULL,${T("2-03")},0,60,0),
     ('s3','Broken',NULL,'${id("owner")}',0,NULL,${T("3-04")},0,60,0)`);
  q(`INSERT INTO server_members(server_id,user_id,joined_at,position,game_activity_audience) VALUES
     ('s1','${id("owner")}',${T("1-02")},2,1), ('s2','${id("owner")}',${T("1-03")},0,0), ('s3','${id("owner")}',${T("1-04")},1,NULL),
     ('s1','${id("alice")}',${T("1-05")},0,NULL), ('s1','${id("bob")}',${T("1-06")},0,NULL), ('s2','${id("bob")}',${T("1-01")},0,1),
     ('s1','${id("dana")}',${T("1-07")},0,NULL), ('s1','${id("erin")}',${T("1-08")},0,NULL), ('s3','${id("alice")}',${T("1-09")},0,NULL)`);
  const VIEW = 4096, READ = 2048, SEND = 32, ADMIN = 512, MANAGE_CHANNELS = 1, MANAGE_ROLES = 2, BAN = 8;
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T("1-02")}),
     ('r_owner','s1','Owner','#FF0000',9,${ADMIN},0,1,1,${T("1-02")}),
     ('r_mod','s1','Mod <b>','#00FF00',5,${VIEW | READ | MANAGE_CHANNELS | BAN},0,0,1,${T("1-03")}),
     ('r_blind','s1','Blind','#0000FF',3,${READ},0,0,1,${T("1-04")}),
     ('r_mixed','s1','Mixed','#123456',2,${VIEW | READ},0,0,1,${T("1-05")}),
     ('r_bad','s3','Bad bool','#000000',1,${VIEW},2,0,1,${T("1-06")})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES
     ('${id("owner")}','r_owner','s1'), ('${id("owner")}','r_every','s1'),
     ('${id("alice")}','r_mod','s1'), ('${id("alice")}','r_every','s1'),
     ('${id("bob")}','r_every','s1'),
     ('${id("dana")}','r_blind','s1'),
     ('${id("erin")}','r_mixed','s1'), ('${id("erin")}','r_every','s1'),
     ('${id("alice")}','r_bad','s3')`);
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES
     ('c1','s1','General',0,${T("1-02")}), ('c2','s1','Staff',1,${T("1-03")}), ('c3','s1','Empty',2,${T("1-04")}),
     ('cx','s2','Other server',0,${T("1-05")})`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,topic,position,user_limit,bitrate,created_at) VALUES
     ('ch_lobby','s1','lobby','text',NULL,'Hi <there>',0,0,64000,${T("1-02")}),
     ('ch_gen','s1','general','text','c1',NULL,0,0,64000,${T("1-02")}),
     ('ch_voice','s1','Voice','voice','c1',NULL,1,10,96000,${T("1-03")}),
     ('ch_staff','s1','staff','text','c2',NULL,0,0,64000,${T("1-04")}),
     ('ch_audit','s1','audit','audit','c2',NULL,1,0,64000,${T("1-05")}),
     ('ch_orphan','s1','orphan','text','cx',NULL,2,0,64000,${T("1-06")}),
     ('ch_s3','s3','broken','voice',NULL,NULL,0,NULL,64000,${T("1-07")})`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,position,user_limit,bitrate,created_at,parent_channel_id,archived_at) VALUES
     ('ch_thread','s1','a thread','thread','c1',3,0,64000,${T("1-08")},'ch_gen',${T("1-09")})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES
     ('ch_staff','r_every',0,${VIEW}), ('ch_staff','r_mod',${VIEW},0),
     ('ch_gen','r_blind',${VIEW},0),
     ('ch_audit','r_every',0,${VIEW}),
     ('ch_voice','r_mixed',${VIEW},${VIEW}), ('ch_voice','r_every',0,${SEND})`);

  const get = (path, u) => call("GET", path, undefined, as(u));
  for (const u of ["owner", "alice", "bob", "carol"]) out[`list_${u}`] = sum(await get("/api/servers", u));
  out.getMember = sum(await get("/api/servers/s1", "bob"));
  out.getEmpty = sum(await get("/api/servers/s2", "bob"));
  out.getStranger = sum(await get("/api/servers/s1", "carol"));
  out.getUnknown = sum(await get("/api/servers/nope", "carol"));
  out.getEscaped = sum(await get("/api/servers/s%31", "bob"));
  out.getAnon = sum(await call("GET", "/api/servers/s1"));
  out.roles = sum(await get("/api/servers/s1/roles", "bob"));
  out.rolesEmpty = sum(await get("/api/servers/s2/roles", "owner"));
  out.rolesBroken = sum(await get("/api/servers/s3/roles", "owner"));
  out.categories = sum(await get("/api/servers/s1/categories", "bob"));
  out.categoriesEmpty = sum(await get("/api/servers/s3/categories", "owner"));
  for (const u of ["owner", "alice", "bob", "dana", "erin"]) out[`channels_${u}`] = sum(await get("/api/servers/s1/channels", u));
  out.channelsEmptyServer = sum(await get("/api/servers/s2/channels", "owner"));
  out.channelsBroken = sum(await get("/api/servers/s3/channels", "owner"));
  out.channelsStranger = sum(await get("/api/servers/s1/channels", "carol"));

  // The permission gate on routes whose handlers may differ: PATCH a server
  // needs PermAdmin, roles need PermManageRoles, bans need PermBanMembers.
  const send = (method, path, u) => call(method, path, method === "GET" ? undefined : "{}", as(u));
  out.gateAdminOwner = gate(await send("GET", "/api/servers/s1/livekit", "owner"));
  out.gateAdminMod = gate(await send("GET", "/api/servers/s1/livekit", "alice"));
  out.gateBansMod = gate(await send("GET", "/api/servers/s1/bans", "alice"));
  out.gateBansBob = gate(await send("GET", "/api/servers/s1/bans", "bob"));
  out.gateRolesBob = gate(await send("POST", "/api/servers/s1/roles", "bob"));
  out.gateRolesStranger = gate(await send("POST", "/api/servers/s1/roles", "carol"));
  out.gateNoRoles = gate(await send("GET", "/api/servers/s2/bans", "bob"));
  out.gateBrokenRole = gate(await send("GET", "/api/servers/s3/bans", "alice"));
  out.gateMemberOnly = gate(await send("GET", "/api/servers/s1/members", "bob"));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
