// Invites on a fresh database: create (defaults, limits, an expiry, a
// wrapped Duration, a channel trimmed and scoped to the server, threads and
// foreign or missing channels refused, negative values, malformed bodies),
// the list (newest first, creator names, a NULL creator failing it, `[]`
// when empty), the public preview (expired and used-up invites still shown,
// a missing server, an unreadable row as 404, its cache header) and delete
// (by code alone, as Go does, and a missing code). Run once per server and
// diff.
// Usage: node contract/parity/invites.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/"(?!2025-|2001-|2099-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data))))), r.cache];

const out = {};
try {
  const names = ["owner", "mgr", "bob", "carol", "gone"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const INV = 1024, VIEW = 4096, READ = 2048, ALL = (1 << 24) - 1;
  q(`UPDATE users SET display_name='Manager Person' WHERE id='${id("mgr")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at,icon_url) VALUES ('s1','Main','${id("owner")}',${T},'/api/uploads/icon.png'), ('s2','Other','${id("owner")}',${T},NULL), ('s3','Empty','${id("owner")}',${T},NULL)`);
  for (const u of ["owner", "mgr", "bob"]) q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id(u)}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s2','${id("owner")}'),('s3','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_mgr','s1','Inviter','#00FF00',5,${VIEW | READ | INV},0,0,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_owner3','s3','Owner','#FF0000',9,${ALL},0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("mgr")}','r_mgr','s1'),('${id("bob")}','r_every','s1'),
     ('${id("owner")}','r_owner2','s2'),('${id("owner")}','r_owner3','s3')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','general','text',0,${T}), ('v1','s1','voice','voice',1,${T}), ('x1','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at,parent_channel_id) VALUES ('t1','s1','thread','thread',2,${T},'c1')`);
  q(`INSERT INTO invites(code,server_id,created_by,max_uses,uses,expires_at,created_at) VALUES
     ('aaaaaaaaaaaaaaa1','s1','${id("owner")}',0,0,TIMESTAMPTZ '2001-01-01 00:00:00+00',TIMESTAMPTZ '2025-01-01 00:00:00+00'),
     ('aaaaaaaaaaaaaaa2','s1','${id("gone")}',2,2,NULL,TIMESTAMPTZ '2025-01-02 00:00:00+00'),
     ('aaaaaaaaaaaaaaa3','s2','${id("owner")}',0,0,TIMESTAMPTZ '2099-01-01 00:00:00+00',TIMESTAMPTZ '2025-01-03 00:00:00+00'),
     ('aaaaaaaaaaaaaaa4','ghost','${id("owner")}',0,0,NULL,TIMESTAMPTZ '2025-01-04 00:00:00+00'),
     ('aaaaaaaaaaaaaaa5','s2',NULL,0,0,NULL,TIMESTAMPTZ '2025-01-05 00:00:00+00'),
     ('aaaaaaaaaaaaaaa6','s3','${id("owner")}',NULL,0,NULL,TIMESTAMPTZ '2025-01-06 00:00:00+00')`);

  const C = "/api/servers/s1/invites";
  const post = async (body, u = "mgr", path = C) => sum(await call("POST", path, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const get = async (path, u) => sum(await call("GET", path, undefined, u ? as(u) : {}));
  out.createDefault = await post({});
  await sleep(20);
  out.createLimits = await post({ max_uses: 5, expires_in: 60 });
  await sleep(20);
  out.createChannel = await post({ channel_id: "  c1 \u00a0" });
  await sleep(20);
  out.createVoice = await post({ channel_id: "v1" });
  out.createThread = await post({ channel_id: "t1" });
  out.createForeign = await post({ channel_id: "x1" });
  out.createMissing = await post({ channel_id: "nope" });
  out.negUses = await post({ max_uses: -1 });
  out.negExpiry = await post({ expires_in: -1 });
  out.nulls = await post(`{"max_uses":null,"expires_in":null,"channel_id":null}`);
  await sleep(20);
  out.wrapped = await post({ expires_in: 999999999999 });
  out.strUses = await post(`{"max_uses":"1"}`);
  out.floatExpiry = await post(`{"expires_in":1.5}`);
  out.emptyBody = await post("");
  out.bob = await post({}, "bob");
  out.carol = await post({}, "carol");

  out.list = await get(C, "mgr");
  out.listNullCreator = await get("/api/servers/s2/invites", "owner");
  out.listNullUses = await get("/api/servers/s3/invites", "owner");
  out.listBob = await get(C, "bob");
  q(`DELETE FROM invites WHERE server_id='s3'`);
  out.listEmpty = await get("/api/servers/s3/invites", "owner");

  for (const c of ["aaaaaaaaaaaaaaa1", "aaaaaaaaaaaaaaa2", "aaaaaaaaaaaaaaa3", "aaaaaaaaaaaaaaa4", "aaaaaaaaaaaaaaa5", "nope"])
    out[`preview_${c.slice(-4)}`] = await get(`/api/invites/${c}/preview`);
  out.previewAuthed = await get("/api/invites/aaaaaaaaaaaaaaa1/preview", "carol");

  out.del = await sum(await call("DELETE", `${C}/aaaaaaaaaaaaaaa1`, undefined, as("mgr")));
  out.delAgain = await sum(await call("DELETE", `${C}/aaaaaaaaaaaaaaa1`, undefined, as("mgr")));
  out.delOtherServers = await sum(await call("DELETE", `${C}/aaaaaaaaaaaaaaa3`, undefined, as("mgr")));
  out.delBob = await sum(await call("DELETE", `${C}/aaaaaaaaaaaaaaa2`, undefined, as("bob")));

  out.rows = mask(anon(q(`SELECT code, server_id, coalesce(created_by,'NULL'), coalesce(max_uses::text,'NULL'), uses, coalesce(channel_id,'-'),
    coalesce(round(extract(epoch from expires_at - created_at) / 60)::text, 'NULL'), coalesce(extract(year from expires_at)::text, 'NULL'),
    created_at > now() - interval '1 hour' FROM invites ORDER BY server_id, created_at`)));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
