// Personal data export (DataExport.Create, Get, Download,
// DownloadAttachments) without attachments: the document's sections over
// seeded rows of each column type (text, integers, times, NULLs), music
// queue items, replacing an export, expiry, bots; the startup purge. A
// user with attachments is a separate key ("withAttachments"): the archive
// worker is not ported, so its status there is expected to differ.
// Run once per server and diff.
// Usage: node contract/parity/export.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const T = `'2026-02-03 04:05:06.789012+00'`;
const mask = (s) => anon(String(s)).replace(/[0-9a-f]{48}/g, "EXPORTID")
  .replace(/"exported_at": "[^"]*"/, `"exported_at": "X"`);
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.cache, r.type, r.json === null ? mask(r.text) : (r.json?.data === undefined ? null : JSON.parse(mask(JSON.stringify(r.json.data))))];
const job = (r) => {
  const d = r.json?.data;
  if (d?.created_at) d.created_at = Math.abs(Date.now() - Date.parse(d.created_at)) < 120000 ? "now" : d.created_at;
  if (d?.expires_at) d.expires_at = Math.abs(Date.now() + 86400000 - Date.parse(d.expires_at)) < 120000 ? "now+24h" : d.expires_at;
  return sum(r);
};

const out = {};
try {
  await h.register(["alice", "bob", "carol", "botty"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET created_at=${T}, last_seen_at=${T}, display_name='Al <i>', bio='b&b', accent_color='#fff'`);
  q(`UPDATE users SET is_bot=1 WHERE username='botty'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','One','${id("bob")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id,joined_at) VALUES ('s1','${id("alice")}',${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','general','text',0,${T}), ('v1','s1','voice','voice',1,${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m1','c1','${id("alice")}','hi <b>',${T}), ('m2','c1','${id("alice")}',NULL,${T})`);
  q(`UPDATE messages SET edited_at=${T}, encryption_version=1, ciphertext='abc', e2ee_metadata='{"k":1}' WHERE id='m2'`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at,accepted_at) VALUES ('f1','${id("alice")}','${id("bob")}','accepted',${T},${T},${T}), ('f2','${id("carol")}','${id("alice")}','pending',${T},${T},NULL)`);
  q(`INSERT INTO notifications(id,user_id,kind,actor_id,payload,created_at) VALUES ('n1','${id("alice")}','mention','${id("bob")}','{"x":"<y>"}',${T})`);
  q(`INSERT INTO saved_messages(id,user_id,message_id,note,created_at) VALUES ('sv1','${id("alice")}','m1','keep',${T})`);
  q(`INSERT INTO user_notes(owner_user_id,target_user_id,note,updated_at) VALUES ('${id("alice")}','${id("bob")}','friend',${T})`);
  q(`INSERT INTO user_preferences(user_id,data,updated_at) VALUES ('${id("alice")}','{"theme":"dark"}',${T})`);
  q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at,created_at,updated_at) VALUES ('e1','s1','${id("alice")}','Party',${T},${T},${T})`);
  q(`INSERT INTO server_event_rsvps(event_id,user_id,interested_at,updated_at) VALUES ('e1','${id("alice")}',${T},${T})`);
  q(`INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision) VALUES ('v1','s1','[{"requested_by_user_id":"${id("alice")}","requested_by_name":"Al","title":"<a&b>","duration_seconds":61,"extra":true},{"requested_by_user_id":"${id("bob")}"},null]','one',7)`);

  const create = (u) => call("POST", "/api/users/me/data-exports", undefined, as(u));
  const first = await create("alice");
  out.create = job(first);
  const xid = first.json?.data?.id ?? "missing";
  out.idShape = /^[0-9a-f]{48}$/.test(xid);
  out.get = job(await call("GET", `/api/users/me/data-exports/${xid}`, undefined, as("alice")));
  const dl = await call("GET", `/api/users/me/data-exports/${xid}/download`, undefined, as("alice"));
  out.downloadHead = [dl.status, dl.type, dl.cache];
  const r = await fetch(`http://127.0.0.1:${port}/api/users/me/data-exports/${xid}/download`, { headers: as("alice") });
  out.disposition = mask(r.headers.get("content-disposition")).replace(xid.slice(0, 12), "ID12");
  out.nosniff = r.headers.get("x-content-type-options");
  out.document = mask(await r.text());
  out.attachmentsNone = sum(await call("GET", `/api/users/me/data-exports/${xid}/attachments`, undefined, as("alice")));
  out.otherUser = sum(await call("GET", `/api/users/me/data-exports/${xid}`, undefined, as("bob")));
  out.otherDownload = sum(await call("GET", `/api/users/me/data-exports/${xid}/download`, undefined, as("bob")));
  out.missing = sum(await call("GET", `/api/users/me/data-exports/nope`, undefined, as("alice")));
  out.bot = sum(await create("botty"));
  out.noAuth = sum(await call("POST", "/api/users/me/data-exports"));
  const second = await create("alice");
  out.replace = job(second);
  out.oldGone = sum(await call("GET", `/api/users/me/data-exports/${xid}`, undefined, as("alice")));
  out.rows = q(`SELECT count(*), bool_and(status='ready'), bool_and(attachment_status='none'), max(attachment_payload) FROM data_exports`);
  const xid2 = second.json?.data?.id ?? "missing";
  q(`UPDATE data_exports SET expires_at=now() - interval '1 second' WHERE id='${xid2}'`);
  out.expiredGet = sum(await call("GET", `/api/users/me/data-exports/${xid2}`, undefined, as("alice")));
  out.expiredDownload = sum(await call("GET", `/api/users/me/data-exports/${xid2}/download`, undefined, as("alice")));
  const empty = await create("carol");
  out.carol = job(empty);
  const cr = await fetch(`http://127.0.0.1:${port}/api/users/me/data-exports/${empty.json?.data?.id}/download`, { headers: as("carol") });
  out.carolDocument = mask(await cr.text());
  await h.restart();
  out.afterRestart = q(`SELECT count(*) FROM data_exports`);

  // With attachments: the archive worker is not ported (expected difference).
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a1','m1','one.png','/api/uploads/one.png',12,'image/png',${T})`);
  const withA = await create("alice");
  await new Promise((res) => setTimeout(res, 2000));
  out.withAttachments = {
    create: job(withA),
    get: job(await call("GET", `/api/users/me/data-exports/${withA.json?.data?.id}`, undefined, as("alice"))),
    payload: anon(q(`SELECT attachment_payload FROM data_exports WHERE user_id='${id("alice")}'`)),
  };
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
