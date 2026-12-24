// Server and channel mutes on a fresh database: each duration, re-muting,
// unknown and missing durations (Go's 500), malformed bodies, a channel of
// another server (stored, as Go does) and a missing one (the foreign key's
// 500), unmuting with and without a row, and the lists (expired mutes
// hidden, `[]` when empty). Run once per server and diff.
// Usage: node contract/parity/mutes.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : r.json.data)];

const out = {};
try {
  const names = ["owner", "alice", "carol"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T}), ('s3','Third','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("alice")}'),('s2','${id("owner")}'),('s2','${id("alice")}'),('s3','${id("alice")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('r1','s1','@everyone','#99AAB5',0,6144,1,0,0,${T}), ('r2','s2','@everyone','#99AAB5',0,6144,1,0,0,${T}), ('r3','s3','@everyone','#99AAB5',0,6144,1,0,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','r1','s1'),('${id("alice")}','r2','s2'),('${id("alice")}','r3','s3')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','a','text',0,${T}), ('c2','s1','b','text',1,${T}), ('x1','s2','c','text',0,${T})`);
  q(`INSERT INTO server_mutes(user_id,server_id,muted_until) VALUES ('${id("alice")}','s3',TIMESTAMPTZ '2001-01-01 00:00:00+00')`);
  q(`INSERT INTO channel_mutes(user_id,channel_id,server_id,muted_until) VALUES ('${id("alice")}','c2','s1',TIMESTAMPTZ '2001-01-01 00:00:00+00')`);

  const send = async (method, path, body, u = "alice") => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  out.listsEmptyOwner = [await send("GET", "/api/servers/mutes", undefined, "owner"), await send("GET", "/api/channels/mutes", undefined, "owner")];
  out.listsExpired = [await send("GET", "/api/servers/mutes"), await send("GET", "/api/channels/mutes")];
  for (const d of ["1h", "8h", "7d", "forever"]) out[`server_${d}`] = await send("POST", "/api/servers/s1/mute", { duration: d });
  out.server2 = await send("POST", "/api/servers/s2/mute", { duration: "8h" });
  out.serverBad = await send("POST", "/api/servers/s2/mute", { duration: "2h" });
  out.serverNone = await send("POST", "/api/servers/s2/mute", {});
  out.serverCase = await send("POST", "/api/servers/s2/mute", { duration: "1H" });
  out.serverNum = await send("POST", "/api/servers/s2/mute", `{"duration":1}`);
  out.serverEmptyBody = await send("POST", "/api/servers/s2/mute", "");
  out.serverCarol = await send("POST", "/api/servers/s1/mute", { duration: "1h" }, "carol");
  out.channel = await send("POST", "/api/servers/s1/channels/c1/mute", { duration: "7d" });
  out.channelForever = await send("POST", "/api/servers/s1/channels/c2/mute", { duration: "forever" });
  out.channelForeign = await send("POST", "/api/servers/s1/channels/x1/mute", { duration: "1h" });
  out.channelMissing = await send("POST", "/api/servers/s1/channels/nope/mute", { duration: "1h" });
  out.channelBad = await send("POST", "/api/servers/s1/channels/c1/mute", { duration: "" });
  out.channelBody = await send("POST", "/api/servers/s1/channels/c1/mute", "[]");
  out.lists = [await send("GET", "/api/servers/mutes"), await send("GET", "/api/channels/mutes")];
  out.unmuteServer = await send("DELETE", "/api/servers/s1/mute");
  out.unmuteServerAgain = await send("DELETE", "/api/servers/s1/mute");
  out.unmuteChannel = await send("DELETE", "/api/servers/s1/channels/c1/mute");
  out.unmuteChannelForeign = await send("DELETE", "/api/servers/s1/channels/x1/mute");
  out.unmuteChannelNone = await send("DELETE", "/api/servers/s1/channels/nope/mute");
  out.listsAfter = [await send("GET", "/api/servers/mutes"), await send("GET", "/api/channels/mutes")];
  out.rows = anon(q(`SELECT 'server', server_id, '-', CASE WHEN muted_until < now() THEN 'past' ELSE coalesce(round(extract(epoch from muted_until - date_trunc('second', created_at)) / 60)::text, 'NULL') END,
      coalesce((extract(microseconds from muted_until)::bigint % 1000000)::text, 'NULL') FROM server_mutes
    UNION ALL SELECT 'channel', server_id, channel_id, CASE WHEN muted_until < now() THEN 'past' ELSE coalesce(round(extract(epoch from muted_until - date_trunc('second', created_at)) / 60)::text, 'NULL') END,
      coalesce((extract(microseconds from muted_until)::bigint % 1000000)::text, 'NULL') FROM channel_mutes ORDER BY 1,2,3`));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
