// Category writes on a fresh database: create (position after the highest,
// a wrapped int64, trimmed and refused names, bodies Go rejects), update
// (renames, a null name, other servers' and missing categories, rows Go
// cannot scan), reorder (empty, unknown and foreign items, repeated keys)
// and delete (channels lose the category), behind the membership and
// MANAGE_CHANNELS gates. Run once per server and diff.
// Usage: node contract/parity/categories.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

// Times the server wrote itself are masked; the seeded ones are from 2025.
const mask = (s) => s.replace(/"(?!2025-|0001-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T}), ('s3','Edge','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s2','${id("owner")}'),('s3','${id("owner")}'),('s1','${id("alice")}'),('s1','${id("bob")}'),('s3','${id("alice")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${4096 | 2048},1,0,0,${T}),
     ('r_owner','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}), ('r_owner3','s3','Owner','#FF0000',9,512,0,1,1,${T}),
     ('r_mod','s1','Mod','#00FF00',5,${4096 | 1},0,0,1,${T}), ('r_mod3','s3','Mod','#00FF00',5,1,0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("owner")}','r_owner2','s2'),('${id("owner")}','r_owner3','s3'),
     ('${id("alice")}','r_mod','s1'),('${id("alice")}','r_mod3','s3'),('${id("bob")}','r_every','s1')`);
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES
     ('c1','s1','General',0,${T}), ('c2','s1','Staff <b>',4,${T}), ('cx','s2','Elsewhere',0,${T}),
     ('cmax','s3','Max',9223372036854775807,${T})`);
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES ('cnoserver',NULL,'No server',0,${T}), ('cnotime','s3','No time',1,NULL)`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,position,created_at) VALUES ('ch1','s1','general','text','c2',0,${T}), ('ch2','s1','other','text','c1',0,${T})`);

  const send = (method, path, body, u) => call(method, path, body, as(u));
  const C = "/api/servers/s1/categories";
  // create
  out.create = sum(await send("POST", C, JSON.stringify({ name: "  New <one>  " }), "alice"));
  out.createFold = sum(await send("POST", C, `{"NAME":"Folded","name":null} trailing`, "owner"));
  // JSON.parse rounds int64s: the raw text keeps the wrapped position.
  const edge = await send("POST", "/api/servers/s3/categories", `{"name":"wraps"}`, "owner");
  out.createEdge = [sum(edge), mask(anon(edge.text))];
  out.createEmptyServer = sum(await send("POST", "/api/servers/s2/categories", `{"name":"first"}`, "owner"));
  for (const [k, body] of Object.entries({
    empty: "", spaces: "   ", nul: "null", arr: "[]", num: `{"name":5}`, syntax: `{"name":"x"`,
    blank: `{"name":"  \\t "}`, long: JSON.stringify({ name: "é".repeat(51) }), fifty: JSON.stringify({ name: "é".repeat(50) }),
    steer: JSON.stringify({ name: "a\u202eb" }), zw: JSON.stringify({ name: "a\u200bb" }), badutf: `{"name":"\\ud800 x"}`,
  })) out[`create_${k}`] = sum(await send("POST", C, body, "owner"));
  out.createBob = sum(await send("POST", C, `{"name":"x"}`, "bob"));
  out.createCarol = sum(await send("POST", C, `{"name":"x"}`, "carol"));
  out.listAfterCreate = sum(await send("GET", C, undefined, "bob"));

  // update
  out.update = sum(await send("PATCH", `${C}/c1`, `{"name":" Renamed "}`, "alice"));
  out.updateNull = sum(await send("PATCH", `${C}/c2`, `{"name":null}`, "owner"));
  out.updateEmptyObj = sum(await send("PATCH", `${C}/c2`, `{}`, "owner"));
  out.updateNullBody = sum(await send("PATCH", `${C}/c2`, `null`, "owner"));
  out.updateEmptyBody = sum(await send("PATCH", `${C}/c2`, ``, "owner"));
  out.updateBad = sum(await send("PATCH", `${C}/c2`, `{"name":""}`, "owner"));
  out.updateType = sum(await send("PATCH", `${C}/c2`, `{"name":true}`, "owner"));
  out.updateForeign = sum(await send("PATCH", `${C}/cx`, `{"name":"y"}`, "owner"));
  out.updateMissing = sum(await send("PATCH", `${C}/nope`, `{"name":"y"}`, "owner"));
  out.updateMissingBadName = sum(await send("PATCH", `${C}/nope`, `{"name":""}`, "owner"));
  out.updateNoServer = sum(await send("PATCH", `${C}/cnoserver`, `{"name":"y"}`, "owner"));
  out.updateNoTime = sum(await send("PATCH", `/api/servers/s3/categories/cnotime`, `{"name":"y"}`, "owner"));
  out.updateBob = sum(await send("PATCH", `${C}/c1`, `{"name":"y"}`, "bob"));

  // reorder
  const R = `${C}/reorder`;
  out.reorder = sum(await send("PATCH", R, `{"items":[{"id":"c2","position":0},{"id":"c1","position":7,"category_id":"zz"}]}`, "alice"));
  out.reorderDup = sum(await send("PATCH", R, `{"items":[{"id":"c1","position":3},{"id":"c1","position":2}]}`, "owner"));
  out.reorderRepeated = sum(await send("PATCH", R, `{"items":[{"id":"c1","position":5},{"id":"c2","position":6}],"items":[{"position":9}]}`, "owner"));
  for (const [k, body] of Object.entries({
    empty: "", nul: "null", none: "{}", emptyItems: `{"items":[]}`, nullItems: `{"items":null}`, obj: `{"items":{}}`,
    frac: `{"items":[{"id":"c1","position":1.5}]}`, big: `{"items":[{"id":"c1","position":9223372036854775808}]}`,
    foreign: `{"items":[{"id":"c1","position":1},{"id":"cx","position":2}]}`, missing: `{"items":[{"id":"nope","position":1}]}`,
    blankId: `{"items":[null]}`, noServer: `{"items":[{"id":"cnoserver","position":1}]}`,
  })) out[`reorder_${k}`] = sum(await send("PATCH", R, body, "owner"));
  out.reorderEdge = sum(await send("PATCH", "/api/servers/s3/categories/reorder", `{"items":[{"id":"cmax","position":-9223372036854775808}]}`, "owner"));
  out.reorderBob = sum(await send("PATCH", R, `{"items":[{"id":"c1","position":1}]}`, "bob"));

  // delete
  out.del = sum(await send("DELETE", `${C}/c2`, undefined, "alice"));
  out.delAgain = sum(await send("DELETE", `${C}/c2`, undefined, "owner"));
  out.delForeign = sum(await send("DELETE", `${C}/cx`, undefined, "owner"));
  out.delNoServer = sum(await send("DELETE", `${C}/cnoserver`, undefined, "owner"));
  out.delBob = sum(await send("DELETE", `${C}/c1`, undefined, "bob"));
  out.delWithBody = sum(await send("DELETE", `${C}/c1`, `{"garbage`, "owner"));

  out.rows = anon(q(`SELECT id, coalesce(server_id,'-'), name, position, created_at IS NULL FROM categories ORDER BY server_id, position, name`));
  out.channels = q(`SELECT id, coalesce(category_id,'NULL') FROM channels ORDER BY id`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
