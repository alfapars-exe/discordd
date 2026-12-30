// Joining by invite on a fresh database: unknown, empty, untrimmed,
// expired and used-up codes, unlimited and limited invites (uses counted
// only after a join lands), already a member, an active and a lapsed ban,
// a server without a default role, malformed bodies, the joiner's activity
// audience snapshot (all, small, none), and the rows and audit events a
// join writes. Run once per server and diff.
// Usage: node contract/parity/server-join.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data))))];

const out = {};
try {
  const names = ["owner", "alice", "bob", "carol", "dave", "erin", "frank"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"privacy":{"gameActivityNewServerAudience":"all"}}'),
     ('${id("carol")}','{"privacy":{"gameActivityNewServerAudience":"small"}}'), ('${id("dave")}','{"privacy":{"gameActivityNewServerAudience":"bogus"}}')`);
  q(`INSERT INTO servers(id,name,owner_id,icon_url,afk_timeout_minutes,created_at) VALUES ('s1','One','${id("owner")}','/api/uploads/i.png',30,${T}), ('s2','NoRole','${id("owner")}',NULL,60,${T})`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ('s1','${id("owner")}',0), ('s2','${id("owner")}',1), ('s1','${id("frank")}',0)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('e1','s1','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o1','s1','Owner','#E74C3C',100,16777215,0,1,0,${T}), ('o2','s2','Owner','#E74C3C',100,16777215,0,1,0,${T})`);
  q(`INSERT INTO invites(code,created_by,server_id,max_uses,uses,expires_at) VALUES
     ('open1','${id("owner")}','s1',0,7,NULL), ('two','${id("owner")}','s1',2,1,NULL), ('used','${id("owner")}','s1',1,1,NULL),
     ('old','${id("owner")}','s1',0,0,TIMESTAMPTZ '2001-01-01 00:00:00+00'), ('later','${id("owner")}','s1',0,0,TIMESTAMPTZ '2999-01-01 00:00:00+00'),
     ('norole','${id("owner")}','s2',0,0,NULL)`);
  q(`INSERT INTO bans(server_id,user_id,username,expires_at) VALUES ('s1','${id("erin")}','erin',NULL), ('s2','${id("dave")}','dave',TIMESTAMPTZ '2001-01-01 00:00:00+00')`);

  const send = async (body, u = "alice") => sum(await call("POST", "/api/servers/join", typeof body === "string" ? body : JSON.stringify(body), as(u)));
  out.badBody = await send("{");
  out.emptyBody = await send("");
  out.codeType = await send(`{"invite_code":5}`);
  out.noCode = await send({});
  out.unknown = await send({ invite_code: "nope" });
  out.spaced = await send({ invite_code: " open1 " });
  out.expired = await send({ invite_code: "old" });
  out.usedUp = await send({ invite_code: "used" });
  out.alice = await send({ invite_code: "two" });
  out.aliceAgain = await send({ invite_code: "open1" });
  out.member = await send({ invite_code: "open1" }, "frank");
  out.banned = await send({ invite_code: "open1" }, "erin");
  out.bob = await send({ invite_code: "open1" }, "bob");
  out.twoUsedUp = await send({ invite_code: "two" }, "carol");
  out.carol = await send({ invite_code: "later" }, "carol");
  out.daveLapsedBan = await send({ invite_code: "norole" }, "dave");
  out.daveNoDefault = await send({ invite_code: "open1" }, "dave");
  out.lists = {};
  for (const u of ["alice", "bob", "carol", "dave"]) out.lists[u] = JSON.parse(anon(JSON.stringify((await call("GET", "/api/servers", undefined, as(u))).json.data)));
  out.invites = q(`SELECT code, uses, max_uses FROM invites ORDER BY code`);
  out.members = q(`SELECT m.server_id, u.username, m.position, coalesce(m.game_activity_audience::text,'NULL') FROM server_members m JOIN users u ON u.id = m.user_id ORDER BY 1,2`);
  out.roles = q(`SELECT ur.server_id, u.username, ur.role_id FROM user_roles ur JOIN users u ON u.id = ur.user_id ORDER BY 1,2,3`);
  await new Promise((r) => setTimeout(r, 1500));
  out.audit = anon(q(`SELECT server_id, event_type, actor_user_id = target_user_id, (SELECT username FROM users WHERE id = target_user_id), metadata FROM audit_logs ORDER BY 2,4`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
