// Moderation on a fresh database: kick (the membership, event RSVPs and role
// assignments it removes), ban (temporary and permanent, a non-member and a
// missing user, re-bans, the metadata's double escaping), the ban list
// (expired bans hidden, a NULL reason failing it), unban, and timeouts
// (apply, extend, a non-member, a missing user's FK failure, lift), with
// every refusal and audit row. Run once per server and diff.
// Usage: node contract/parity/moderation.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mask = (s) => s.replace(/(?<![0-9])(?!2025-|0001-|2099-|2001-)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z/g, "NOW");
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(anon(JSON.stringify(r.json.data)))))];

const out = {};
try {
  const names = ["owner", "mod", "peer", "low", "low2", "low3", "low4", "xavi", "bob"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 4096, READ = 2048, KICK = 4, BAN = 8, TIMEOUT = 1 << 18, ALL = (1 << 24) - 1;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T}), ('s3','Empty','${id("owner")}',${T})`);
  for (const u of ["owner", "mod", "peer", "low", "low2", "low3", "low4", "bob"]) q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id(u)}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s2','${id("owner")}'),('s3','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0,${T}), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1,${T}),
     ('r_mod','s1','Mod','#00FF00',5,${VIEW | READ | KICK | BAN | TIMEOUT},0,0,1,${T}), ('r_peer','s1','Peer','#00FF00',5,${VIEW | READ},0,0,1,${T}),
     ('r_owner2','s2','Owner','#FF0000',9,${ALL},0,1,1,${T}), ('r_owner3','s3','Owner','#FF0000',9,${ALL},0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'),('${id("mod")}','r_mod','s1'),('${id("peer")}','r_peer','s1'),
     ('${id("low")}','r_every','s1'),('${id("low2")}','r_every','s1'),('${id("low3")}','r_every','s1'),('${id("low4")}','r_every','s1'),('${id("bob")}','r_every','s1'),
     ('${id("owner")}','r_owner2','s2'),('${id("owner")}','r_owner3','s3')`);
  q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at) VALUES ('e1','s1','${id("owner")}','Party',TIMESTAMPTZ '2099-01-01 00:00:00+00'), ('e2','s2','${id("owner")}','Other',TIMESTAMPTZ '2099-01-01 00:00:00+00')`);
  q(`INSERT INTO server_event_rsvps(event_id,user_id) VALUES ('e1','${id("low")}'),('e2','${id("low")}'),('e1','${id("bob")}')`);
  q(`INSERT INTO bans(server_id,user_id,username,reason,banned_by,created_at,expires_at) VALUES
     ('s1','${id("xavi")}','xavi','old','${id("owner")}',${T},TIMESTAMPTZ '2001-01-01 00:00:00+00'),
     ('s1','ghost','ghost','perm','${id("owner")}',${T},NULL),
     ('s2','ghost','ghost',NULL,'${id("owner")}',${T},NULL)`);

  const send = async (method, path, body, u) => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  const M = (t) => `/api/servers/s1/members/${t === "missing" ? "nope" : id(t)}`;
  // kick
  out.kick = await send("DELETE", M("low"), undefined, "mod");
  out.kickAgain = await send("DELETE", M("low"), undefined, "mod");
  out.kickSelf = await send("DELETE", M("mod"), undefined, "mod");
  out.kickOwner = await send("DELETE", M("owner"), undefined, "mod");
  out.kickPeer = await send("DELETE", M("peer"), undefined, "mod");
  out.kickNonMember = await send("DELETE", M("xavi"), undefined, "mod");
  out.kickMissing = await send("DELETE", M("missing"), undefined, "mod");
  out.kickBob = await send("DELETE", M("low2"), undefined, "bob");
  // ban
  out.ban = await send("POST", M("low2") + "/ban", { reason: `q"u\\o é`, duration_seconds: 3600 }, "mod");
  out.banAgain = await send("POST", M("low2") + "/ban", { reason: "", duration_seconds: null }, "mod");
  out.banPerm = await send("POST", M("low3") + "/ban", { reason: "spam" }, "mod");
  out.banNonMember = await send("POST", M("xavi") + "/ban", {}, "mod");
  out.banMissing = await send("POST", M("missing") + "/ban", {}, "mod");
  out.banSelf = await send("POST", M("mod") + "/ban", {}, "mod");
  out.banOwner = await send("POST", M("owner") + "/ban", {}, "mod");
  out.banPeer = await send("POST", M("peer") + "/ban", {}, "mod");
  for (const [k, b] of Object.entries({ zero: { duration_seconds: 0 }, neg: { duration_seconds: -5 }, year: { duration_seconds: 31536000, reason: "y" },
    tooLong: { duration_seconds: 31536001 }, reason512: { reason: "é".repeat(512) }, reason513: { reason: "é".repeat(513) } }))
    out[`ban_${k}`] = await send("POST", M("low4") + "/ban", b, "owner");
  out.banStrDuration = await send("POST", M("low4") + "/ban", `{"duration_seconds":"1"}`, "owner");
  out.banEmptyBody = await send("POST", M("low4") + "/ban", "", "owner");
  out.banBob = await send("POST", M("low4") + "/ban", {}, "bob");
  // re-admit low4 (banned by the cases above) for the timeouts
  q(`DELETE FROM bans WHERE user_id='${id("low4")}'`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("low4")}') ON CONFLICT DO NOTHING`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("low4")}','r_every','s1') ON CONFLICT DO NOTHING`);
  // bans
  out.bans = await send("GET", "/api/servers/s1/bans", undefined, "mod");
  out.bansNull = await send("GET", "/api/servers/s2/bans", undefined, "owner");
  out.bansEmpty = await send("GET", "/api/servers/s3/bans", undefined, "owner");
  out.bansBob = await send("GET", "/api/servers/s1/bans", undefined, "bob");
  // timeouts
  const TO = (t) => M(t) + "/timeout";
  out.timeout = await send("PUT", TO("low4"), { duration_seconds: 600, reason: `r"\\` }, "mod");
  out.timeoutExtend = await send("PUT", TO("low4"), { duration_seconds: 2419200 }, "mod");
  out.timeoutNonMember = await send("PUT", TO("xavi"), { duration_seconds: 60 }, "mod");
  out.timeoutMissing = await send("PUT", TO("missing"), { duration_seconds: 60 }, "mod");
  out.timeoutSelf = await send("PUT", TO("mod"), { duration_seconds: 60 }, "mod");
  out.timeoutOwner = await send("PUT", TO("owner"), { duration_seconds: 60 }, "mod");
  for (const [k, b] of Object.entries({ none: {}, zero: { duration_seconds: 0 }, over: { duration_seconds: 2419201 }, nul: { duration_seconds: null },
    reason: { duration_seconds: 5, reason: "é".repeat(513) } }))
    out[`timeout_${k}`] = await send("PUT", TO("peer"), b, "owner");
  out.timeoutBadBody = await send("PUT", TO("peer"), `{"duration_seconds":1.5}`, "owner");
  out.membersWithTimeout = await send("GET", "/api/servers/s1/members", undefined, "owner");
  out.untimeout = await send("DELETE", TO("low4"), undefined, "mod");
  out.untimeoutAgain = await send("DELETE", TO("low4"), undefined, "mod");
  out.untimeoutSelf = await send("DELETE", TO("mod"), undefined, "mod");
  out.untimeoutOwner = await send("DELETE", TO("owner"), undefined, "mod");
  out.untimeoutBob = await send("DELETE", TO("low4"), undefined, "bob");
  // unban
  out.unban = await send("DELETE", `/api/servers/s1/bans/${id("low2")}`, undefined, "mod");
  out.unbanAgain = await send("DELETE", `/api/servers/s1/bans/${id("low2")}`, undefined, "mod");
  out.unbanExpired = await send("DELETE", `/api/servers/s1/bans/${id("xavi")}`, undefined, "mod");
  out.unbanBob = await send("DELETE", `/api/servers/s1/bans/ghost`, undefined, "bob");

  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q("SELECT count(*) FROM audit_logs");
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
  out.audit = mask(anon(q(`SELECT server_id, coalesce(actor_user_id,'-'), coalesce(target_user_id,'-'), event_type, metadata, coalesce(target_snapshot,'-') FROM audit_logs ORDER BY event_type, metadata, (SELECT username FROM users WHERE id = target_user_id)`)));
  out.bansRows = anon(q(`SELECT b.server_id, b.user_id, b.username, coalesce(b.reason,'NULL'), b.banned_by, b.created_at > now() - interval '1 hour',
    coalesce(round(extract(epoch from b.expires_at - date_trunc('second', b.created_at)))::text,'NULL'), coalesce((extract(microseconds from b.expires_at)::bigint % 1000000)::text,'NULL') FROM bans b ORDER BY b.server_id, b.username`));
  out.timeoutRows = anon(q(`SELECT server_id, user_id, applied_by, reason, round(extract(epoch from expires_at - date_trunc('second', created_at))), extract(microseconds from expires_at)::bigint % 1000000 FROM member_timeouts ORDER BY user_id`));
  out.members = anon(q(`SELECT m.server_id, u.username FROM server_members m JOIN users u ON u.id=m.user_id ORDER BY 1,2`));
  out.userRoles = anon(q(`SELECT ur.role_id, u.username FROM user_roles ur JOIN users u ON u.id=ur.user_id ORDER BY 1,2`));
  out.rsvps = anon(q(`SELECT r.event_id, u.username FROM server_event_rsvps r JOIN users u ON u.id=r.user_id ORDER BY 1,2`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
