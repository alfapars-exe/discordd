// Server update on a fresh database: each field, `null` and missing fields,
// name limits (untrimmed, by rune count, steering characters), the AFK
// values, type errors, the LiveKit credentials (all three required and
// non-blank, stored untrimmed and encrypted; refused for a managed instance
// and for none, after the other fields were already written) and the
// admin gate. Run once per server and diff.
// Usage: node contract/parity/server-update.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data))))];

const out = {};
try {
  await h.register(["owner", "alice"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed,server_count) VALUES
     ('lkp','wss://platform.example','k','s',1,1), ('lkx','wss://private.example','k','s',0,1)`);
  q(`INSERT INTO servers(id,name,owner_id,livekit_instance_id,icon_url,created_at) VALUES
     ('s1','One','${id("owner")}','lkx','/api/uploads/i.png',${T}), ('s2','Two','${id("owner")}','lkp',NULL,${T}), ('s3','Three','${id("owner")}',NULL,NULL,${T})`);
  for (const s of ["s1", "s2", "s3"]) {
    q(`INSERT INTO server_members(server_id,user_id) VALUES ('${s}','${id("owner")}'), ('${s}','${id("alice")}')`);
    q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
       ('e${s}','${s}','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o${s}','${s}','Owner','#E74C3C',100,1073741823,0,1,0,${T})`);
    q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','o${s}','${s}'),('${id("alice")}','e${s}','${s}')`);
  }

  const send = async (path, body, u = "owner") => sum(await call("PATCH", path, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const s1 = "/api/servers/s1";
  out.nothing = await send(s1, {});
  out.all = await send(s1, { name: "  Renamed  ", invite_required: true, is_community: true, e2ee_enabled: true, afk_timeout_minutes: 30 });
  out.nulls = await send(s1, { name: null, invite_required: null, is_community: null, e2ee_enabled: null, afk_timeout_minutes: null });
  out.back = await send(s1, { invite_required: false, is_community: false, e2ee_enabled: false, afk_timeout_minutes: 15 });
  out.nameEmpty = await send(s1, { name: "" });
  out.nameSpaces = await send(s1, { name: "   " });
  out.name100 = await send(s1, { name: "ğ".repeat(100) });
  out.name101 = await send(s1, { name: "a".repeat(101) });
  out.nameSteer = await send(s1, { name: "a\u202eb" });
  out.nameZw = await send(s1, { name: "a\u200bb" });
  out.afk20 = await send(s1, { afk_timeout_minutes: 20 });
  out.afk0 = await send(s1, { afk_timeout_minutes: 0 });
  out.afkStr = await send(s1, `{"afk_timeout_minutes":"30"}`);
  out.afkFloat = await send(s1, `{"afk_timeout_minutes":30.0}`);
  out.boolStr = await send(s1, `{"e2ee_enabled":"true"}`);
  out.nameNum = await send(s1, `{"name":5}`);
  out.badBody = await send(s1, "{");
  out.emptyBody = await send(s1, "");
  out.array = await send(s1, "[]");
  out.lkPartial = await send(s1, { livekit_url: "wss://x" });
  out.lkBlankKey = await send(s1, { livekit_url: "wss://x", livekit_key: " ", livekit_secret: "s" });
  out.lkNullSecret = await send(s1, { livekit_url: "wss://x", livekit_key: "k", livekit_secret: null });
  out.lkPrivate = await send(s1, { livekit_url: " wss://new.example ", livekit_key: " key ", livekit_secret: "secret" });
  out.lkManaged = await send("/api/servers/s2", { name: "Two!", livekit_url: "wss://x", livekit_key: "k", livekit_secret: "s" });
  out.lkNone = await send("/api/servers/s3", { name: "Three!", livekit_url: "wss://x", livekit_key: "k", livekit_secret: "s" });
  out.member = await send(s1, { name: "nope" }, "alice");
  out.servers = q(`SELECT id, name, coalesce(icon_url,'NULL'), invite_required, is_community, e2ee_enabled, afk_timeout_minutes, coalesce(livekit_instance_id,'NULL') FROM servers ORDER BY id`);
  out.instances = q(`SELECT id, url, api_key = 'k', length(api_key), length(api_secret) FROM livekit_instances ORDER BY id`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
