// Go's startup steps (startup_repair*.go): broken and stale rows are seeded
// (FK checks are off for the seeding session, as on the old Turso
// database that produced them), then the server is restarted three times
// with different environment. Each run's rows and the files under
// data/uploads are recorded. Run once per server and diff.
// Usage: node contract/parity/startup.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users } = h;
const uploads = join(h.runDir, "data", "uploads");
const put = (rel) => { mkdirSync(dirname(join(uploads, rel)), { recursive: true }); writeFileSync(join(uploads, rel), "x"); };
const files = () => {
  const out = [];
  const walk = (d) => { for (const e of readdirSync(d, { withFileTypes: true })) { const p = join(d, e.name); if (e.isDirectory()) walk(p); else out.push(relative(uploads, p).replaceAll("\\", "/")); } };
  walk(uploads);
  return out.sort();
};
// Seeds with foreign keys and triggers off, as rows from before the
// cascade fixes would be.
const seed = (sql) => q(`SET session_replication_role = replica;\n${sql}`);
// A dead port: never the developer's LiveKit on 7880.
const LK = { LIVEKIT_URL: "ws://127.0.0.1:1", LIVEKIT_API_KEY: "key-one", LIVEKIT_API_SECRET: "secret-one" };

// The startup records of the server's latest run, whole and in order (times
// and ids masked): a statement that fails leaves the rows as they were,
// which the row comparison alone cannot tell from "nothing to do", and its
// error text is the driver's.
let logMark = 0;
const mark = () => { logMark = h.log().length; };
const problems = () => h.log().slice(logMark).split(/\r?\n/).map((l) => {
  const m = l.match(/^time=\S+ (level=\w+ msg=(?:"(?:[^"\\]|\\.)*"|\S+) component=startup\b.*)$/);
  return m ? h.anon(m[1].replace(/run-\d+-\d+-[0-9a-f]+/g, "<RUN>"))
    .replace(/created_at=\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}(Z|[+-]\d\d:\d\d)$/, "created_at=<T>") : null;
}).filter(Boolean);

const out = {};
try {
  await h.register(["owner", "admin1", "botadm", "idleu", "dndu"]);
  const id = (u) => users[u].id;
  // A live server with no LiveKit instance yet.
  const realId = "real1";
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('${realId}','Real','${id("owner")}')`);
  q(`UPDATE users SET is_bot = 1 WHERE username = 'botadm'`);
  q(`UPDATE users SET status = CASE username WHEN 'owner' THEN 'online' WHEN 'idleu' THEN 'idle' WHEN 'dndu' THEN 'dnd' ELSE 'offline' END`);

  // repairCorruptIDs: an empty-id LiveKit instance a server with an empty
  // id points at, and that server's rows.
  seed(`INSERT INTO livekit_instances(id,url,api_key,api_secret) VALUES ('','ws://x','k','s');
    INSERT INTO servers(id,name,owner_id,livekit_instance_id) VALUES ('','empty','${id("owner")}','');
    INSERT INTO channels(id,server_id,name,type,position) VALUES ('ec1','','e','text',0);
    INSERT INTO roles(id,server_id,name,color,position,permissions) VALUES ('erole','','r','#000000',1,0);`);
  // repairOrphanedServerData: rows of a server that is gone.
  seed(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('oc1','gone','x','text',0);
    INSERT INTO messages(id,channel_id,user_id,content) VALUES ('om1','oc1','${id("owner")}','hi');
    INSERT INTO reactions(message_id,user_id,emoji) VALUES ('om1','${id("owner")}','x');
    INSERT INTO pinned_messages(message_id,channel_id,pinned_by) VALUES ('om1','oc1','${id("owner")}');
    INSERT INTO roles(id,server_id,name,color,position,permissions) VALUES ('orole','gone','r','#000000',1,0);
    INSERT INTO channel_permissions(channel_id,role_id) VALUES ('oc1','orole');
    INSERT INTO categories(id,server_id,name,position) VALUES ('ocat','gone','c',0);
    INSERT INTO invites(code,server_id,created_by) VALUES ('orphancode','gone','${id("owner")}');
    INSERT INTO bans(server_id,user_id) VALUES ('gone','${id("owner")}');
    INSERT INTO saved_messages(id,user_id,message_id) VALUES ('sv1','${id("owner")}','nomsg');
    INSERT INTO notifications(id,user_id,kind,server_id) VALUES ('ngs','${id("owner")}','system','gone');
    INSERT INTO notifications(id,user_id,kind,channel_id) VALUES ('ngc','${id("owner")}','system','ghostch');
    INSERT INTO user_cosmetic_plain_servers(user_id,server_id) VALUES ('${id("owner")}','gone');`);
  // purgeExpiredNotifications: clear of the 90-day line on both sides.
  seed(`INSERT INTO notifications(id,user_id,kind,created_at) VALUES
    ('n91','${id("owner")}','system',now() - interval '91 days'),
    ('n89','${id("owner")}','system',now() - interval '89 days');`);
  // Soundboard: prefix check only, so the "../" one is removed too (it
  // stays inside the upload dir); a foreign prefix keeps its file.
  seed(`INSERT INTO soundboard_sounds(id,server_id,name,file_url,file_size,duration_ms,uploaded_by) VALUES
    ('sb1','gone','a','/api/uploads/soundboard/a.mp3',1,1,'${id("owner")}'),
    ('sb2','gone','b','/api/uploads/other/b.mp3',1,1,'${id("owner")}'),
    ('sb3','gone','c','/api/uploads/soundboard/../keep.txt',1,1,'${id("owner")}'),
    ('sb4','gone','d','/api/uploads/soundboard/../../../out.txt',1,1,'${id("owner")}');`);
  for (const f of ["soundboard/a.mp3", "other/b.mp3", "keep.txt"]) put(f);
  // Entrance clips of a deleted user, one with the generated shape.
  seed(`INSERT INTO user_entrance_sounds(id,user_id,name,file_url,duration_ms,size) VALUES
    ('es1','ghost','a','/api/uploads/entrance/0123456789abcdef.wav',1,1),
    ('es2','ghost','b','/api/uploads/entrance/x.wav',1,1),
    ('123456','ghost','c','/api/uploads/entrance/fedcba9876543210.wav',1,1);
    INSERT INTO user_entrance_selection(user_id,scope_server_id,kind,sound_id) VALUES ('${id("owner")}','','clip','es1');`);
  // The third is a directory with a file in it, which os.Remove refuses.
  for (const f of ["entrance/0123456789abcdef.wav", "entrance/x.wav", "entrance/fedcba9876543210.wav/f"]) put(f);
  // Cosmetics of a deleted server, with a slot and a grant on one.
  seed(`INSERT INTO cosmetic_items(id,server_id,type,format,name,file_url,animated_url,availability) VALUES
    ('ci1','gone','avatar_frame','raster','f','/api/uploads/cosmetics/00112233445566aa.png','/api/uploads/cosmetics/00112233445566aa.gif','granted'),
    ('ci2','gone','avatar_frame','raster','g','/api/uploads/cosmetics/bad.png',NULL,'granted');
    INSERT INTO user_equipped(user_id,type,item_id,format,asset_snapshot) VALUES ('${id("owner")}','avatar_frame','ci1','raster','{}');
    INSERT INTO user_cosmetics(user_id,item_id,server_id,reason) VALUES ('${id("owner")}','ci1','gone','r');`);
  for (const f of ["cosmetics/00112233445566aa.png", "cosmetics/00112233445566aa.gif", "cosmetics/bad.png"]) put(f);
  out.filesBefore = files();

  const lk = () => q(`SELECT url, is_platform_managed, server_count, max_servers, hetzner_server_id, priority, monthly_quota_minutes, quota_reset_day, auto_switch_enabled, switch_threshold_minutes FROM livekit_instances WHERE id <> '' ORDER BY url`);
  const creds = () => q(`SELECT api_key || ' ' || api_secret FROM livekit_instances WHERE is_platform_managed = 1`);
  const admins = () => q(`SELECT username || '=' || is_platform_admin FROM users ORDER BY username`);
  const linked = () => q(`SELECT (s.livekit_instance_id = l.id)::text FROM servers s, livekit_instances l WHERE s.id = '${realId}' AND l.is_platform_managed = 1`);

  // Run 1: LiveKit configured, a bot carries the admin name.
  mark();
  await h.restart({ ...LK, PLATFORM_ADMIN_USERNAME: "botadm" });
  out.run1 = { problems: problems(), tables: h.tables(), files: files(), lk: lk(), linked: linked(), admins: admins(),
    status: q(`SELECT username || '=' || status || '=' || (last_seen_at IS NOT NULL) FROM users ORDER BY username`),
    emptyIds: q(`SELECT 'lk=' || count(*) FROM livekit_instances WHERE id = '' UNION ALL SELECT 'srv=' || count(*) FROM servers WHERE id = ''`),
    notifications: q(`SELECT id FROM notifications ORDER BY id`),
    soundboard: q(`SELECT id FROM soundboard_sounds ORDER BY id`) };
  const c1 = creds();

  // Run 2: same LiveKit settings (credentials stay); a real user named.
  mark();
  await h.restart({ ...LK, PLATFORM_ADMIN_USERNAME: "admin1" });
  const c2 = creds();
  out.run2 = { problems: problems(), lk: lk(), admins: admins(), credsKept: c1 === c2 };

  // Run 3: key and URL rotated; an admin exists, so no one else is promoted.
  mark();
  await h.restart({ ...LK, LIVEKIT_URL: "ws://127.0.0.1:2", LIVEKIT_API_KEY: "key-two", PLATFORM_ADMIN_USERNAME: "owner" });
  const c3 = creds();
  out.run3 = { problems: problems(), lk: lk(), admins: admins(),
    keyChanged: c1.split(" ")[0] !== c3.split(" ")[0], secretKept: c1.split(" ")[1] === c3.split(" ")[1] };
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
