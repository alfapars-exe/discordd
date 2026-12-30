// Channel permission overrides on a fresh database: the list (`[]` when
// empty, another server's and a missing channel), set (upsert, allow=0 and
// deny=0 as a delete, overlapping and non-overridable bits, the role
// hierarchy for managers and ADMIN actors, the channel-scoped escalation
// check including a thread resolved through its parent, foreign and missing
// roles, malformed bodies) and delete (a missing row as 404), with the rows
// left behind. Run once per server and diff.
// Usage: node contract/parity/overrides.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : r.json.data)];

const out = {};
try {
  const names = ["owner", "mgr", "adm", "bob", "carol"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const MC = 1, MM = 16, SEND = 32, CONNECT = 64, ADMIN = 512, READ = 2048, VIEW = 4096, MOVE = 8192, ALL = (1 << 24) - 1;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  for (const u of ["owner", "mgr", "adm", "bob"]) q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id(u)}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_adm','s1','Admin','#0000FF',7,${ADMIN},0,0,1,${T}), ('r_high','s1','High','#00FF00',6,${VIEW},0,0,1,${T}),
     ('r_mgr','s1','Manager','#00FF00',5,${VIEW | READ | SEND | MM | CONNECT | MC},0,0,1,${T}), ('r_low','s1','Low','#00FF00',2,${VIEW},0,0,1,${T}),
     ('r_other','s2','Elsewhere','#00FF00',1,0,0,0,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("mgr")}','r_mgr','s1'),('${id("adm")}','r_adm','s1'),
     ('${id("bob")}','r_every','s1'),('${id("owner")}','r_owner2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','general','text',0,${T}), ('c2','s1','locked','text',1,${T}),
     ('c3','s1','empty','text',2,${T}), ('x1','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at,parent_channel_id) VALUES ('t1','s1','thread','thread',3,${T},'c2')`);
  // mgr cannot send in c2 (its own role's override), so c2 and its thread
  // are where the channel-scoped escalation check bites.
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('c2','r_mgr',0,${SEND}), ('c1','r_high',${SEND},0), ('c1','r_every',0,${SEND})`);

  const P = (c, r) => `/api/servers/s1/channels/${c}/permissions/${r}`;
  const put = async (c, r, body, u) => sum(await call("PUT", P(c, r), typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const del = async (c, r, u) => sum(await call("DELETE", P(c, r), undefined, as(u)));
  const list = async (path, u) => sum(await call("GET", path, undefined, as(u)));
  out.list = await list("/api/servers/s1/channels/c1/permissions", "mgr");
  out.listEmpty = await list("/api/servers/s1/channels/c3/permissions", "bob");
  out.listForeign = await list("/api/servers/s1/channels/x1/permissions", "mgr");
  out.listMissing = await list("/api/servers/s1/channels/nope/permissions", "mgr");
  out.listCarol = await list("/api/servers/s1/channels/c1/permissions", "carol");

  out.set = await put("c1", "r_low", { allow: SEND, deny: VIEW }, "mgr");
  out.setAgain = await put("c1", "r_low", { allow: READ, deny: 0 }, "mgr");
  out.setNew = await put("c3", "r_low", { deny: VIEW | READ }, "mgr");
  out.escalate = await put("c1", "r_low", { allow: MOVE }, "mgr");
  out.escalateDeny = await put("c1", "r_low", { deny: MOVE }, "mgr");
  out.scoped = await put("c2", "r_low", { allow: SEND }, "mgr");
  out.scopedThread = await put("t1", "r_low", { allow: SEND }, "mgr");
  out.threadOk = await put("t1", "r_low", { allow: READ }, "mgr");
  out.overlap = await put("c1", "r_low", { allow: SEND, deny: SEND }, "mgr");
  out.nonOverridable = await put("c1", "r_low", { allow: ADMIN }, "owner");
  out.nonOverridableDeny = await put("c1", "r_low", { deny: MC }, "owner");
  out.higher = await put("c1", "r_high", { allow: SEND }, "mgr");
  out.equal = await put("c1", "r_mgr", { allow: SEND }, "mgr");
  out.admHigh = await put("c1", "r_high", { allow: MOVE }, "adm");
  out.admEqual = await put("c1", "r_adm", { allow: MOVE }, "adm");
  out.ownerOwnRole = await put("c1", "r_owner", { allow: MOVE }, "owner");
  out.foreignRole = await put("c1", "r_other", { allow: SEND }, "owner");
  out.missingRole = await put("c1", "nope", { allow: SEND }, "owner");
  out.foreignChannel = await put("x1", "r_low", { allow: SEND }, "owner");
  out.missingChannel = await put("nope", "r_low", { allow: SEND }, "owner");
  out.resetMissing = await put("c3", "r_mgr", {}, "owner");
  out.resetNull = await put("c3", "r_low", `{"allow":null,"deny":null}`, "owner");
  out.strBits = await put("c1", "r_low", `{"allow":"32"}`, "owner");
  out.floatBits = await put("c1", "r_low", `{"allow":1.5}`, "owner");
  out.emptyBody = await put("c1", "r_low", "", "owner");
  out.negative = await put("c1", "r_low", { allow: -1 }, "owner");
  out.bob = await put("c1", "r_low", { allow: SEND }, "bob");

  out.del = await del("t1", "r_low", "mgr");
  out.delAgain = await del("t1", "r_low", "mgr");
  out.delHigher = await del("c1", "r_high", "mgr");
  out.delForeignRole = await del("c1", "r_other", "owner");
  out.delMissingChannel = await del("nope", "r_low", "owner");
  out.delBob = await del("c1", "r_low", "bob");
  out.after = await list("/api/servers/s1/channels/c1/permissions", "owner");
  out.rows = anon(q(`SELECT channel_id, role_id, allow, deny FROM channel_permissions ORDER BY 1,2`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
