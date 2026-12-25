// Role writes on a fresh database: create (the shift that makes room at
// position 2, escalation, names, colors, permission ranges, bodies Go
// rejects), update (inside the ACL fence: the raw MANAGE_ROLES check, the
// Owner role's locks, hierarchy, escalation), delete and reorder, with the
// audit rows they leave. Run once per server and diff.
// Usage: node contract/parity/roles.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/"(?!2025-|0001-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const ALL = (1 << 24) - 1, VIEW = 4096, READ = 2048, MR = 2, ADMIN = 512;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s2','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s1','${id("dave")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}),
     ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_x','s2','Elsewhere','#00FF00',1,0,0,0,1,${T}),
     ('r_mod','s1','Mod','#00FF00',6,${VIEW | READ | MR | 1},0,0,1,${T}),
     ('r_admin','s1','Admin','#0000FF',7,${ADMIN},0,0,1,${T}),
     ('r_low','s1','Low','#123456',2,${READ},0,0,0,${T}),
     ('r_mid','s1','Mid','#654321',4,0,0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("owner")}','r_owner2','s2'),
     ('${id("alice")}','r_mod','s1'),('${id("alice")}','r_every','s1'),('${id("bob")}','r_every','s1'),('${id("dave")}','r_admin','s1')`);

  const send = async (method, path, body, u) => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  const R = "/api/servers/s1/roles";
  // create
  out.create = await send("POST", R, { name: "  Helper ", color: " aabbcc ", permissions: READ | MR }, "alice");
  out.createEscalate = await send("POST", R, { name: "x", color: "#aabbcc", permissions: ADMIN }, "alice");
  out.createOwnerAll = await send("POST", R, { name: `Q"uo\\te é`, color: "#ABCDEF", permissions: ALL, mentionable: false }, "owner");
  out.createAdminAny = await send("POST", R, { name: "byadmin", color: "#abcdef", permissions: 1 << 20, mentionable: null }, "dave");
  out.createTooBig = await send("POST", R, { name: "x", color: "#aabbcc", permissions: ALL + 1 }, "owner");
  out.createNeg = await send("POST", R, { name: "x", color: "#aabbcc", permissions: -1 }, "owner");
  for (const c of ["", "#", "abcde", "#aabbccd", "##aabbcc", "#gggggg", "#ａbcdef"]) out[`color_${c}`] = await send("POST", R, { name: "x", color: c }, "owner");
  out.createLong = await send("POST", R, { name: "é".repeat(51), color: "#aabbcc" }, "owner");
  out.createMax = await send("POST", R, { name: "é".repeat(50), color: "#aabbcc" }, "owner");
  out.createSteer = await send("POST", R, { name: "a\u202eb", color: "#aabbcc" }, "owner");
  out.createBlank = await send("POST", R, { name: "   ", color: "#aabbcc" }, "owner");
  for (const [k, b] of Object.entries({ empty: "", nul: "null", str: `{"name":"x","color":"#aabbcc","permissions":"1"}`, frac: `{"name":"x","color":"#aabbcc","permissions":1.5}`,
    big: `{"name":"x","color":"#aabbcc","permissions":99999999999999999999}`, ment: `{"name":"x","color":"#aabbcc","mentionable":1}`, syntax: "{" }))
    out[`create_${k}`] = await send("POST", R, b, "owner");
  out.createBob = await send("POST", R, { name: "x", color: "#aabbcc" }, "bob");
  out.createCarol = await send("POST", R, { name: "x", color: "#aabbcc" }, "carol");
  out.afterCreate = anon(q(`SELECT id, position FROM roles WHERE server_id='s1' ORDER BY position DESC, name`));

  // update
  const P = (r) => `${R}/${r}`;
  out.updLow = await send("PATCH", P("r_low"), { name: " Lower ", color: "abcdef", permissions: READ, mentionable: true }, "alice");
  out.updLong = await send("PATCH", P("r_low"), { name: "x".repeat(33) }, "alice");
  out.upd32 = await send("PATCH", P("r_low"), { name: "x".repeat(32), color: null, permissions: null }, "alice");
  out.updBadColor = await send("PATCH", P("r_low"), { color: "red" }, "alice");
  out.updBadPerm = await send("PATCH", P("r_low"), { permissions: ALL + 1 }, "alice");
  out.updEscalate = await send("PATCH", P("r_low"), { permissions: ADMIN }, "alice");
  out.updEqual = await send("PATCH", P("r_mod"), { name: "m" }, "alice");
  out.updHigher = await send("PATCH", P("r_admin"), { name: "m" }, "alice");
  out.updOwnerByAlice = await send("PATCH", P("r_owner"), { name: "m" }, "alice");
  out.updOwnerPerms = await send("PATCH", P("r_owner"), { permissions: 0 }, "owner");
  out.updOwnerName = await send("PATCH", P("r_owner"), { name: "Boss", color: "#111111", mentionable: false }, "owner");
  out.updDave = await send("PATCH", P("r_low"), { name: "d" }, "dave");
  out.updForeign = await send("PATCH", P("r_x"), { name: "d" }, "owner");
  out.updMissing = await send("PATCH", P("nope"), { name: "d" }, "owner");
  out.updDefault = await send("PATCH", P("r_every"), { permissions: VIEW }, "owner");
  out.updNothing = await send("PATCH", P("r_mid"), {}, "owner");
  out.updEmpty = await send("PATCH", P("r_mid"), "", "owner");
  out.updBob = await send("PATCH", P("r_mid"), { name: "b" }, "bob");

  // reorder
  const O = `${R}/reorder`;
  out.reEmpty = await send("PATCH", O, { items: [] }, "owner");
  out.reNull = await send("PATCH", O, "{}", "owner");
  out.reOwner = await send("PATCH", O, { items: [{ id: "r_owner", position: 1 }] }, "owner");
  out.reDefault = await send("PATCH", O, { items: [{ id: "r_every", position: 1 }] }, "owner");
  out.reMissing = await send("PATCH", O, { items: [{ id: "nope", position: 1 }] }, "owner");
  out.reNoId = await send("PATCH", O, `{"items":[null]}`, "owner");
  out.reForeign = await send("PATCH", O, { items: [{ id: "r_x", position: 1 }] }, "owner");
  out.reAliceHigh = await send("PATCH", O, { items: [{ id: "r_low", position: 99 }] }, "alice");
  out.reAliceEqual = await send("PATCH", O, { items: [{ id: "r_mod", position: 1 }] }, "alice");
  out.reAlice = await send("PATCH", O, { items: [{ id: "r_low", position: 5 }, { id: "r_mid", position: 3 }] }, "alice");
  out.reOwnerAny = await send("PATCH", O, { items: [{ id: "r_mid", position: 999 }, { id: "r_low", position: -4 }] }, "owner");
  out.reBad = await send("PATCH", O, `{"items":[{"id":"r_low","position":"1"}]}`, "owner");

  // delete
  out.delOwner = await send("DELETE", P("r_owner"), undefined, "owner");
  out.delDefault = await send("DELETE", P("r_every"), undefined, "owner");
  out.delAliceHigh = await send("DELETE", P("r_mid"), undefined, "alice");
  out.delAlice = await send("DELETE", P("r_low"), undefined, "alice");
  out.delAgain = await send("DELETE", P("r_low"), undefined, "owner");
  out.delForeign = await send("DELETE", P("r_x"), undefined, "owner");
  out.delBob = await send("DELETE", P("r_mid"), undefined, "bob");

  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q("SELECT count(*) FROM audit_logs");
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
  out.audit = anon(q(`SELECT server_id, coalesce(actor_user_id,'-'), coalesce(target_user_id,'-'), event_type, metadata, coalesce(actor_snapshot,'-'), coalesce(target_snapshot,'-'), length(id) FROM audit_logs ORDER BY event_type, metadata`));
  out.roles = anon(q(`SELECT server_id, name, color, position, permissions, is_default, is_owner, mentionable, created_at > now() - interval '1 hour' FROM roles ORDER BY server_id, name`));
  out.userRoles = anon(q(`SELECT u.username, ur.role_id FROM user_roles ur JOIN users u ON u.id = ur.user_id ORDER BY ur.role_id, u.username`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
