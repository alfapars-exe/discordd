// The server core on a fresh database: reordering the personal server list
// (validation, foreign and unknown ids, malformed bodies), the LiveKit
// settings read (none, platform-managed, private, non-admin), leaving
// (owner refused, member, again) and deleting (non-owner refused, then the
// owner with rows in the cascade's tables and both kinds of LiveKit
// instance), with the audit rows after. Run once per server and diff.
// Usage: node contract/parity/server-core.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : r.json.data)];

const out = {};
try {
  await h.register(["owner", "alice", "bob"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed,server_count) VALUES
     ('lkp','wss://platform.example','k','s',1,3), ('lkx','wss://private.example','k','s',0,1), ('lky','wss://shared.example','k','s',0,2)`);
  q(`INSERT INTO servers(id,name,owner_id,livekit_instance_id,created_at) VALUES
     ('s1','One','${id("owner")}','lkp',${T}), ('s2','Two','${id("owner")}','lkx',${T}),
     ('s3','Three','${id("owner")}',NULL,${T}), ('s4','Four','${id("owner")}','lky',${T}), ('s5','Five','${id("owner")}','lky',${T})`);
  for (const s of ["s1", "s2", "s3", "s4", "s5"]) {
    q(`INSERT INTO server_members(server_id,user_id,position) VALUES ('${s}','${id("owner")}',${s.slice(1)}), ('${s}','${id("alice")}',${5 - s.slice(1)})`);
    q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
       ('e${s}','${s}','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o${s}','${s}','Owner','#E74C3C',100,1073741823,0,1,0,${T})`);
    q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','o${s}','${s}'),('${id("owner")}','e${s}','${s}'),('${id("alice")}','e${s}','${s}')`);
  }
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("bob")}')`);
  // An upcoming event in each server with an RSVP from every member: kicks,
  // bans, leaves and deletes must take the RSVPs with them, as in Go.
  for (const s of ["s1", "s3"]) {
    q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at) VALUES ('ev_${s}','${s}','${id("owner")}','E',TIMESTAMPTZ '2027-06-01 00:00:00+00')`);
    q(`INSERT INTO server_event_rsvps(event_id,user_id) SELECT 'ev_${s}', user_id FROM server_members WHERE server_id='${s}'`);
  }
  q(`INSERT INTO categories(id,server_id,name,position,created_at) VALUES ('k1','s2','Cat',0,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,category_id,position,created_at) VALUES ('c1','s2','general','text','k1',0,${T}), ('c9','s1','general','text',NULL,0,${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','c1','${id("owner")}','hi',${T}), ('m9','c9','${id("owner")}','keep',${T})`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url) VALUES ('a1','m1','f.png','/api/uploads/f.png'), ('a9','m9','g.png','/api/uploads/g.png')`);
  q(`INSERT INTO reactions(id,message_id,user_id,emoji) VALUES ('x1','m1','${id("alice")}','+1')`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('c1','es2',0,32)`);
  q(`INSERT INTO invites(code,created_by,server_id) VALUES ('inv2','${id("owner")}','s2'), ('inv1','${id("owner")}','s1')`);
  q(`INSERT INTO bans(server_id,user_id,username) VALUES ('s2','${id("bob")}','bob')`);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,file_url,animated_url) VALUES ('em1','s2','e','E','/api/uploads/e.png','/api/uploads/e.gif')`);

  const send = async (method, path, body, u = "alice") => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));

  out.listBefore = await send("GET", "/api/servers");
  out.reorder = await send("PATCH", "/api/servers/reorder", { items: [{ id: "s1", position: 4 }, { id: "s2", position: 0 }, { id: "zz", position: 1 }] });
  out.reorderForeign = await send("PATCH", "/api/servers/reorder", { items: [{ id: "s1", position: 0 }] }, "bob");
  out.reorderEmpty = await send("PATCH", "/api/servers/reorder", { items: [] });
  out.reorderNull = await send("PATCH", "/api/servers/reorder", { items: null });
  out.reorderNoId = await send("PATCH", "/api/servers/reorder", { items: [{ position: 1 }] });
  out.reorderNeg = await send("PATCH", "/api/servers/reorder", { items: [{ id: "s1", position: -1 }] });
  out.reorderDup = await send("PATCH", "/api/servers/reorder", { items: [{ id: "s1", position: 1 }, { id: "s1", position: 2 }] });
  out.reorderBody = await send("PATCH", "/api/servers/reorder", "{");
  out.reorderType = await send("PATCH", "/api/servers/reorder", `{"items":[{"id":"s1","position":"1"}]}`);
  out.reorderEmptyBody = await send("PATCH", "/api/servers/reorder", "");

  out.livekitPlatform = await send("GET", "/api/servers/s1/livekit", undefined, "owner");
  out.livekitPrivate = await send("GET", "/api/servers/s2/livekit", undefined, "owner");
  out.livekitNone = await send("GET", "/api/servers/s3/livekit", undefined, "owner");
  out.livekitMember = await send("GET", "/api/servers/s1/livekit");

  out.leaveOwner = await send("POST", "/api/servers/s1/leave", undefined, "owner");
  out.leaveBob = await send("POST", "/api/servers/s1/leave", undefined, "bob");
  out.leaveBobAgain = await send("POST", "/api/servers/s1/leave", undefined, "bob");
  out.leaveAlice = await send("POST", "/api/servers/s3/leave");

  out.deleteMember = await send("DELETE", "/api/servers/s2");
  out.deletePrivate = await send("DELETE", "/api/servers/s2", undefined, "owner");
  out.deleteAgain = await send("DELETE", "/api/servers/s2", undefined, "owner");
  out.deletePlatform = await send("DELETE", "/api/servers/s1", undefined, "owner");
  out.deleteShared = await send("DELETE", "/api/servers/s4", undefined, "owner");
  out.listAfter = await send("GET", "/api/servers");
  out.instances = q(`SELECT id, server_count FROM livekit_instances ORDER BY id`);
  out.left = anon(q(`SELECT server_id, user_id FROM server_members ORDER BY 1,2`)).split("\n").sort().join("\n");
  out.remaining = q(`SELECT 'msg', id FROM messages UNION ALL SELECT 'att', id FROM attachments UNION ALL SELECT 'inv', code FROM invites
    UNION ALL SELECT 'role', id FROM roles UNION ALL SELECT 'ch', id FROM channels UNION ALL SELECT 'srv', id FROM servers ORDER BY 1,2`);
  await new Promise((r) => setTimeout(r, 1500));
  out.audit = anon(q(`SELECT server_id, event_type, actor_user_id = target_user_id, (SELECT username FROM users WHERE id = target_user_id), metadata FROM audit_logs ORDER BY 1,2,4`));
  out.rsvps = q(`SELECT r.event_id, u.username FROM server_event_rsvps r JOIN users u ON u.id = r.user_id ORDER BY 1, 2`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
