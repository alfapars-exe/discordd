// Member reads and nicknames on a fresh database: the roster and one member
// (roles, nicknames, active and expired timeouts, invisible last-seen), the
// profile-audience filter (friends, blocks, friends_only, small_servers, no
// preferences row, an unreadable audience), bot viewers, and nickname
// changes (self, with and without MANAGE_NICKNAMES, clears, refusals) with
// their audit rows. Run once per server and diff.
// Usage: node contract/parity/members.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/"(?!2025-|0001-|2099-)\d{4}-\d\d-\d\dT[0-9:.]+Z"/g, '"NOW"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  const names = ["owner", "alice", "bob", "carol", "eve", "frank", "botty", "gina"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 4096, READ = 2048, NICK = 1 << 19, ALL = (1 << 24) - 1;
  for (const u of names) q(`UPDATE users SET bio='bio of ${u}', pronouns='they', banner_url='/api/uploads/b-${u}.png', accent_color='#112233', avatar_animated_url='/api/uploads/a-${u}.gif', created_at=${T} WHERE id='${id(u)}'`);
  q(`UPDATE users SET last_seen_at=${T}, pref_status='offline' WHERE id='${id("eve")}'`);
  q(`UPDATE users SET last_seen_at=${T} WHERE id='${id("bob")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T}), ('s3','Empty','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id,nickname) VALUES ('s1','${id("owner")}',NULL),('s1','${id("alice")}','Ali'),('s1','${id("bob")}',''),
     ('s1','${id("eve")}',NULL),('s1','${id("botty")}',NULL),('s1','${id("gina")}',NULL),('s2','${id("owner")}',NULL),('s2','${id("frank")}','Fr'),('s3','${id("owner")}',NULL)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_nick','s1','Nick','#00FF00',5,${VIEW | READ | NICK},0,0,1,${T}), ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_every2','s2','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner3','s3','Owner','#FF0000',9,${ALL},0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("alice")}','r_nick','s1'),('${id("alice")}','r_every','s1'),
     ('${id("bob")}','r_every','s1'),('${id("eve")}','r_every','s1'),('${id("botty")}','r_every','s1'),('${id("gina")}','r_every','s1'),
     ('${id("owner")}','r_owner2','s2'),('${id("frank")}','r_every2','s2'),('${id("owner")}','r_owner3','s3')`);
  // Audiences: alice friends_only, bob small_servers, eve all_servers (explicit),
  // gina has no preferences row, frank's is unreadable.
  const pref = (u, v) => q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id(u)}','{"privacy":{"profileAudience":"${v}"}}')`);
  pref("alice", "friends_only"); pref("bob", "small_servers"); pref("eve", "all_servers"); pref("frank", "everyone");
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('f1','${id("owner")}','${id("alice")}','accepted'), ('f2','${id("eve")}','${id("gina")}','blocked')`);
  q(`INSERT INTO member_timeouts(server_id,user_id,expires_at,applied_by,reason) VALUES ('s1','${id("bob")}',TIMESTAMPTZ '2099-01-02 03:04:05+00','${id("owner")}','r'),
     ('s1','${id("eve")}',TIMESTAMPTZ '2001-01-01 00:00:00+00','${id("owner")}','old')`);

  const send = async (method, path, body, u) => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  for (const u of ["owner", "alice", "bob", "eve", "gina"]) out[`list_${u}`] = await send("GET", "/api/servers/s1/members", undefined, u);
  out.listS2 = await send("GET", "/api/servers/s2/members", undefined, "owner");
  out.listS3 = await send("GET", "/api/servers/s3/members", undefined, "owner");
  out.listCarol = await send("GET", "/api/servers/s1/members", undefined, "carol");
  for (const t of ["owner", "alice", "bob", "eve", "gina", "carol"]) out[`get_${t}`] = await send("GET", `/api/servers/s1/members/${id(t)}`, undefined, "eve");
  out.getAliceByOwner = await send("GET", `/api/servers/s1/members/${id("alice")}`, undefined, "owner");
  out.getMissing = await send("GET", "/api/servers/s1/members/nope", undefined, "owner");
  out.getFrank = await send("GET", `/api/servers/s2/members/${id("frank")}`, undefined, "owner");

  // nicknames
  const N = (t) => `/api/servers/s1/members/${id(t)}/nickname`;
  out.nickSelf = await send("PATCH", N("eve"), { nickname: "  Evie  " }, "eve");
  out.nickByMod = await send("PATCH", N("bob"), { nickname: ` a"b\\c ` }, "alice");
  out.nickNoPerm = await send("PATCH", N("bob"), { nickname: "x" }, "eve");
  out.nickClear = await send("PATCH", N("alice"), { nickname: "   " }, "owner");
  out.nickNull = await send("PATCH", N("bob"), { nickname: null }, "alice");
  out.nickMissingField = await send("PATCH", N("bob"), {}, "alice");
  out.nickLong = await send("PATCH", N("bob"), { nickname: "é".repeat(33) }, "alice");
  out.nickMax = await send("PATCH", N("bob"), { nickname: "é".repeat(32) }, "alice");
  out.nickSteer = await send("PATCH", N("bob"), { nickname: "a\u202eb" }, "alice");
  out.nickBadBody = await send("PATCH", N("bob"), `{"nickname":5}`, "alice");
  out.nickEmptyBody = await send("PATCH", N("bob"), "", "alice");
  out.nickNonMember = await send("PATCH", N("carol"), { nickname: "c" }, "owner");
  out.nickMissing = await send("PATCH", "/api/servers/s1/members/nope/nickname", { nickname: "c" }, "owner");
  out.nickCarol = await send("PATCH", N("bob"), { nickname: "c" }, "carol");

  // A bot viewer: the read paths answer 401 after the lookup.
  q(`UPDATE users SET is_bot=1 WHERE id='${id("botty")}'`);
  out.listBot = await send("GET", "/api/servers/s1/members", undefined, "botty");
  out.getBot = await send("GET", `/api/servers/s1/members/${id("eve")}`, undefined, "botty");
  out.getMissingBot = await send("GET", "/api/servers/s1/members/nope", undefined, "botty");
  out.nickBot = await send("PATCH", N("botty"), { nickname: "b" }, "botty");

  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q("SELECT count(*) FROM audit_logs");
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
  out.audit = anon(q(`SELECT server_id, coalesce(actor_user_id,'-'), coalesce(target_user_id,'-'), event_type, metadata, coalesce(target_snapshot,'-') FROM audit_logs ORDER BY event_type, metadata`));
  out.nicknames = anon(q(`SELECT m.server_id, u.username, coalesce(m.nickname,'NULL') FROM server_members m JOIN users u ON u.id=m.user_id ORDER BY m.server_id, u.username`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
