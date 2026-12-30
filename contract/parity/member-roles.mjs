// Member role assignment on a fresh database: the declarative list diffed
// against the member's roles (adds, removes, duplicates, the default role
// kept), every refusal (foreign and unknown roles, positions, permissions
// the actor lacks, ADMIN actors, the owner, equals, non-members, a missing
// user, empty and malformed bodies), a refused list writing nothing, and
// the audit rows. Row-lock contention is not exercised.
// Usage: node contract/parity/member-roles.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/"(?!2025-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  const names = ["owner", "mgr", "adm", "peer", "tina", "tom", "carol", "bob"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 4096, READ = 2048, KICK = 4, MR = 2, ADMIN = 512, ALL = (1 << 24) - 1;
  for (const u of names) q(`UPDATE users SET created_at=${T}, bio='b' WHERE id='${id(u)}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  for (const u of ["owner", "mgr", "adm", "peer", "tina", "tom", "bob"]) q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id(u)}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_adm','s1','Admin','#0000FF',7,${ADMIN},0,0,1,${T}), ('r_high','s1','High','#00FF00',6,${VIEW},0,0,1,${T}),
     ('r_mgr','s1','Manager','#00FF00',5,${VIEW | READ | MR},0,0,1,${T}), ('r_kick','s1','Kicker','#00FF00',3,${KICK},0,0,1,${T}),
     ('r_low','s1','Low "q\\','#00FF00',2,${VIEW},0,0,1,${T}), ('r_low2','s1','Lower','#00FF00',1,0,0,0,1,${T}),
     ('r_other','s2','Elsewhere','#00FF00',1,0,0,0,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("mgr")}','r_mgr','s1'),('${id("adm")}','r_adm','s1'),
     ('${id("peer")}','r_mgr','s1'),('${id("tina")}','r_every','s1'),('${id("bob")}','r_every','s1'),('${id("owner")}','r_owner2','s2')`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("tina")}','{"privacy":{"profileAudience":"friends_only"}}')`);

  const R = (t) => `/api/servers/s1/members/${t === "missing" ? "nope" : id(t)}/roles`;
  const send = async (path, body, u) => sum(await call("PATCH", path, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const roles = (u) => q(`SELECT string_agg(role_id, ',' ORDER BY role_id) FROM user_roles WHERE user_id='${id(u)}' AND server_id='s1'`);
  out.assign = await send(R("tina"), { role_ids: ["r_low"] }, "mgr");
  out.assignSame = await send(R("tina"), { role_ids: ["r_low", "r_every"] }, "mgr");
  out.assignDup = await send(R("tina"), { role_ids: ["r_low2", "r_low2", "r_low"] }, "mgr");
  out.afterAdds = roles("tina");
  out.removeAll = await send(R("tina"), { role_ids: ["r_every"] }, "mgr");
  out.afterRemove = roles("tina");
  out.noDefault = await send(R("tom"), { role_ids: ["r_low"] }, "mgr");
  out.permsLacked = await send(R("tina"), { role_ids: ["r_kick"] }, "mgr");
  out.adminKick = await send(R("tina"), { role_ids: ["r_kick", "r_mgr"] }, "adm");
  out.higher = await send(R("tom"), { role_ids: ["r_high"] }, "mgr");
  out.equal = await send(R("tom"), { role_ids: ["r_mgr"] }, "mgr");
  out.ownerRole = await send(R("tom"), { role_ids: ["r_owner"] }, "owner");
  out.unknown = await send(R("tom"), { role_ids: ["nope"] }, "mgr");
  out.foreign = await send(R("tom"), { role_ids: ["r_other"] }, "mgr");
  out.emptyId = await send(R("tom"), `{"role_ids":[null]}`, "mgr");
  out.partial = await send(R("tom"), { role_ids: ["r_low2", "r_high"] }, "mgr");
  out.afterPartial = roles("tom");
  out.peer = await send(R("peer"), { role_ids: ["r_low"] }, "mgr");
  out.self = await send(R("mgr"), { role_ids: ["r_low"] }, "mgr");
  out.ownerTarget = await send(R("owner"), { role_ids: ["r_low"] }, "adm");
  out.nonMember = await send(R("carol"), { role_ids: ["r_low"] }, "mgr");
  out.missing = await send(R("missing"), { role_ids: ["r_low"] }, "mgr");
  out.byOwner = await send(R("peer"), { role_ids: ["r_high", "r_adm"] }, "owner");
  out.empty = await send(R("tom"), { role_ids: [] }, "mgr");
  out.nullList = await send(R("tom"), { role_ids: null }, "mgr");
  out.noField = await send(R("tom"), {}, "mgr");
  out.badElement = await send(R("tom"), `{"role_ids":[1]}`, "mgr");
  out.emptyBody = await send(R("tom"), "", "mgr");
  out.reuse = await send(R("tom"), `{"role_ids":["r_low","r_low2"],"role_ids":[null,null]}`, "mgr");
  out.bob = await send(R("tom"), { role_ids: ["r_low"] }, "bob");
  out.carol = await send(R("tom"), { role_ids: ["r_low"] }, "carol");
  out.otherServerTarget = await send("/api/servers/s2/members/" + id("owner") + "/roles", { role_ids: ["r_other"] }, "owner");

  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q("SELECT count(*) FROM audit_logs");
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
  out.audit = anon(q(`SELECT server_id, coalesce(actor_user_id,'-'), coalesce(target_user_id,'-'), event_type, metadata, coalesce(target_snapshot,'-') FROM audit_logs
    ORDER BY event_type, metadata, (SELECT username FROM users WHERE id = target_user_id)`));
  out.userRoles = anon(q(`SELECT ur.server_id, u.username, ur.role_id FROM user_roles ur JOIN users u ON u.id=ur.user_id ORDER BY 1,2,3`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
