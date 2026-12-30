// Server create on a fresh database: validation (trimmed name, rune limit,
// steering characters, host type, self-hosted credentials), malformed
// bodies, a managed server without and with a platform instance (least
// loaded with capacity, count raised), the one-managed-server limit and the
// platform admin's exemption, a self-hosted instance (trimmed, encrypted,
// its defaults), the owner's new-server activity audience from preferences
// (all, small, none, unknown, type errors), and every row a create writes.
// Run once per server and diff.
// Usage: node contract/parity/server-create.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const clean = (d) => {
  if (d && typeof d === "object" && !Array.isArray(d) && "created_at" in d) d = { ...d, created_at: /^20\d\d-/.test(d.created_at) ? "now" : d.created_at };
  return JSON.parse(anon(JSON.stringify(d)));
};
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : clean(r.json.data))];

const out = {};
try {
  const names = ["alice", "admin", "pall", "psmall", "pnone", "pbad", "ptype", "pover"];
  await h.register(names);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_platform_admin = 1 WHERE id = '${id("admin")}'`);
  const prefs = {
    pall: { privacy: { gameActivityNewServerAudience: "all" } },
    psmall: { privacy: { gameActivityNewServerAudience: "small", shareGameActivity: true } },
    pnone: { privacy: { gameActivityNewServerAudience: "none" } },
    pbad: { privacy: { gameActivityNewServerAudience: "friends" } },
    ptype: { privacy: { gameActivityNewServerAudience: "all", shareGameActivity: "yes" } },
    pover: { privacy: { GAMEACTIVITYNEWSERVERAUDIENCE: "all", gameActivityServerOverrides: { "": true } } },
  };
  for (const [u, p] of Object.entries(prefs)) q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id(u)}','${JSON.stringify(p)}')`);

  const send = async (body, u = "alice") => sum(await call("POST", "/api/servers", typeof body === "string" ? body : JSON.stringify(body), as(u)));
  out.badBody = await send("{");
  out.emptyBody = await send("");
  out.nameType = await send(`{"name":1,"host_type":"mqvi_hosted"}`);
  out.nameEmpty = await send({ name: "   ", host_type: "mqvi_hosted" });
  out.name101 = await send({ name: "a".repeat(101), host_type: "mqvi_hosted" });
  out.nameSteer = await send({ name: "a\u2066b", host_type: "mqvi_hosted" });
  out.hostNone = await send({ name: "x" });
  out.hostBad = await send({ name: "x", host_type: "MQVI_HOSTED" });
  out.selfNoUrl = await send({ name: "x", host_type: "self_hosted", livekit_key: "k", livekit_secret: "s" });
  out.selfBlankKey = await send({ name: "x", host_type: "self_hosted", livekit_url: "wss://a", livekit_key: "  ", livekit_secret: "s" });
  out.selfNoSecret = await send({ name: "x", host_type: "self_hosted", livekit_url: "wss://a", livekit_key: "k" });

  out.managedNoInstance = await send({ name: "  First  ", host_type: "mqvi_hosted" });
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed,server_count,max_servers) VALUES
     ('lkfull','wss://full.example','k','s',1,0,1), ('lkbusy','wss://busy.example','k','s',1,5,0), ('lkidle','wss://idle.example','k','s',1,2,0)`);
  q(`INSERT INTO servers(id,name,owner_id,livekit_instance_id) VALUES ('sx','Filler','${id("admin")}','lkfull')`);
  out.managed = await send({ name: "Second", host_type: "mqvi_hosted" });
  out.managedLimit = await send({ name: "Third", host_type: "mqvi_hosted" });
  out.selfHosted = await send({ name: "Mine", host_type: "self_hosted", livekit_url: " wss://mine.example ", livekit_key: " key ", livekit_secret: "secret", extra: 1 });
  out.admin1 = await send({ name: "A1", host_type: "mqvi_hosted" }, "admin");
  out.admin2 = await send({ name: "A2", host_type: "mqvi_hosted" }, "admin");
  // The limit reads the users row, not the identity the auth gate cached
  // for 30 s: a flag changed behind the server counts at once, both ways.
  q(`UPDATE users SET is_platform_admin = 0 WHERE id = '${id("admin")}'`);
  out.adminDemoted = await send({ name: "A3", host_type: "mqvi_hosted" }, "admin");
  q(`UPDATE users SET is_platform_admin = 1 WHERE id = '${id("alice")}'`);
  out.alicePromoted = await send({ name: "Fourth", host_type: "mqvi_hosted" }, "alice");
  q(`UPDATE users SET is_platform_admin = 0 WHERE id = '${id("alice")}'`);
  for (const u of Object.keys(prefs)) out[`prefs_${u}`] = await send({ name: `P ${u}`, host_type: "self_hosted", livekit_url: "wss://p", livekit_key: "k", livekit_secret: "s" }, u);
  out.lists = {};
  for (const u of ["alice", ...Object.keys(prefs)]) out.lists[u] = clean((await call("GET", "/api/servers", undefined, as(u))).json.data);

  out.servers = anon(q(`SELECT s.name, u.username, coalesce(li.url,'NULL'), s.invite_required, s.e2ee_enabled, s.afk_timeout_minutes, s.is_community, coalesce(s.icon_url,'NULL')
    FROM servers s JOIN users u ON u.id = s.owner_id LEFT JOIN livekit_instances li ON li.id = s.livekit_instance_id ORDER BY s.name`));
  out.instances = q(`SELECT url, is_platform_managed, server_count, max_servers, hetzner_server_id, priority, monthly_quota_minutes, quota_reset_day, auto_switch_enabled, switch_threshold_minutes, length(api_key), length(api_secret), api_key = 'k'
    FROM livekit_instances ORDER BY url`);
  out.members = q(`SELECT s.name, u.username, m.position, coalesce(m.game_activity_audience::text,'NULL'), coalesce(m.nickname,'NULL') FROM server_members m JOIN servers s ON s.id = m.server_id JOIN users u ON u.id = m.user_id ORDER BY 1,2`);
  out.roles = q(`SELECT s.name, r.name, r.color, r.position, r.permissions, r.is_default, r.is_owner, r.mentionable, r.created_at IS NOT NULL, length(r.id),
      (SELECT string_agg(u.username, ',') FROM user_roles ur JOIN users u ON u.id = ur.user_id WHERE ur.role_id = r.id AND ur.server_id = s.id)
    FROM roles r JOIN servers s ON s.id = r.server_id ORDER BY 1,2`);
  out.categories = q(`SELECT s.name, c.name, c.position, c.created_at IS NOT NULL, length(c.id) FROM categories c JOIN servers s ON s.id = c.server_id ORDER BY 1,2`);
  out.channels = q(`SELECT s.name, c.name, c.type, coalesce(k.name,'NULL'), c.position, coalesce(c.topic,'NULL'), c.user_limit, c.bitrate, coalesce(c.parent_channel_id,'NULL'),
      coalesce(c.starter_message_id,'NULL'), coalesce(c.archived_at::text,'NULL'), c.created_at IS NOT NULL, length(c.id)
    FROM channels c JOIN servers s ON s.id = c.server_id LEFT JOIN categories k ON k.id = c.category_id ORDER BY 1,2,3`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
