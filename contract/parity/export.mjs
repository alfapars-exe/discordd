// Personal data export (DataExport.Create, Get, Download,
// DownloadAttachments) without attachments: the document's sections over
// seeded rows of each column type (text, integers, times, NULLs), music
// queue items, replacing an export, expiry, bots; the startup purge. With
// attachments: the archive worker's outcomes (missing upload, success with
// the ZIP read back through its central directory, the per-archive quota),
// and the startup recovery of an expired lease and of stale archive files.
// Run once per server and diff.
// Usage: node contract/parity/export.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
let zipBytes = -1;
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

  // With attachments, the upload file missing: archive_unavailable.
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a1','m1','one.png','/api/uploads/one.png',12,'image/png',${T})`);
  const sleep = (ms) => new Promise((res) => setTimeout(res, ms));
  const withA = await create("alice");
  await sleep(2000);
  out.withAttachments = {
    create: job(withA),
    get: job(await call("GET", `/api/users/me/data-exports/${withA.json?.data?.id}`, undefined, as("alice"))),
    payload: anon(q(`SELECT attachment_payload FROM data_exports WHERE user_id='${id("alice")}'`)),
  };
  const ledger = () => ({
    budget: q(`SELECT reserved_bytes = COALESCE((SELECT SUM(reserved_bytes) FROM data_export_archive_reservations),0) FROM data_export_archive_budget`),
    reservations: q(`SELECT state, reserved_bytes > 0, length(lease_owner), lease_until IS NULL FROM data_export_archive_reservations ORDER BY state, reserved_bytes`),
  });
  out.unavailableLedger = ledger();

  // The files present: a ready archive.
  const uploads = join(h.runDir, "data", "uploads");
  const exportsDir = join(h.runDir, "data", "exports");
  mkdirSync(uploads, { recursive: true });
  writeFileSync(join(uploads, "one.png"), Buffer.from("0123456789ab"));
  writeFileSync(join(uploads, "two.bin"), Buffer.alloc(70000, 7));
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a2','m2','<two>.bin','/api/uploads/two.bin',70000,NULL,${T})`);
  const ok = await create("alice");
  await sleep(3000);
  const okId = ok.json?.data?.id;
  out.archiveReady = job(await call("GET", `/api/users/me/data-exports/${okId}`, undefined, as("alice")));
  // io.Copy to a HEAD request: only the access log (below) shows the bytes.
  await fetch(`http://127.0.0.1:${port}/api/users/me/data-exports/${okId}/attachments`, { method: "HEAD", headers: as("alice") });
  const zr = await fetch(`http://127.0.0.1:${port}/api/users/me/data-exports/${okId}/attachments`, { headers: as("alice") });
  const zip = Buffer.from(await zr.arrayBuffer());
  zipBytes = zip.length;
  out.archiveHead = [zr.status, zr.headers.get("content-type"), mask(zr.headers.get("content-disposition") ?? "").replace(okId.slice(0, 12), "ID12"), zr.headers.get("cache-control"), zr.headers.get("content-length") === String(zip.length)];
  const readZip = (b) => {
    const eocd = b.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
    if (eocd < 0) return { error: "no end record", length: b.length };
    const count = b.readUInt16LE(eocd + 10), cdSize = b.readUInt32LE(eocd + 12), cdOff = b.readUInt32LE(eocd + 16);
    const entries = [];
    let p = cdOff;
    for (let i = 0; i < count; i++) {
      const nameLen = b.readUInt16LE(p + 28), extraLen = b.readUInt16LE(p + 30), commentLen = b.readUInt16LE(p + 32);
      const name = b.toString("utf8", p + 46, p + 46 + nameLen);
      const extra = b.subarray(p + 46 + nameLen, p + 46 + nameLen + extraLen);
      const off = b.readUInt32LE(p + 42), size = b.readUInt32LE(p + 24);
      const lNameLen = b.readUInt16LE(off + 26), lExtraLen = b.readUInt16LE(off + 28);
      const data = b.subarray(off + 30 + lNameLen + lExtraLen, off + 30 + lNameLen + lExtraLen + size);
      const dd = off + 30 + lNameLen + lExtraLen + size;
      entries.push({
        name, made: b.readUInt16LE(p + 4), need: b.readUInt16LE(p + 6), flags: b.readUInt16LE(p + 8), method: b.readUInt16LE(p + 10),
        crcOk: b.readUInt32LE(p + 16) >>> 0, csize: b.readUInt32LE(p + 20), size, extraId: extra.length >= 4 ? extra.readUInt16LE(0) : null, extraLen,
        extraFlags: extra.length >= 5 ? extra[4] : null, commentLen, attrs: b.readUInt32LE(p + 38),
        local: [b.readUInt32LE(off).toString(16), b.readUInt16LE(off + 4), b.readUInt16LE(off + 6), b.readUInt16LE(off + 8), b.readUInt32LE(off + 14), b.readUInt32LE(off + 18), b.readUInt32LE(off + 22), lExtraLen],
        descriptor: [b.readUInt32LE(dd).toString(16), b.readUInt32LE(dd + 4) === b.readUInt32LE(p + 16), b.readUInt32LE(dd + 8), b.readUInt32LE(dd + 12)],
        sha256: name === "manifest.json" ? "(has exported_at)" : createHash("sha256").update(data).digest("hex"), text: name === "manifest.json" ? data.toString("utf8").replace(/"exported_at": "[^"]*"/, '"exported_at": "X"') : undefined,
      });
      const last = entries[entries.length - 1];
      last.crcOk = typeof last.crcOk === "number";
      // The manifest's length follows exported_at's fraction digits.
      if (name === "manifest.json") { last.csize = last.size = "M"; last.descriptor[2] = last.descriptor[3] = "M"; }
      p += 46 + nameLen + extraLen + commentLen;
    }
    return { count, cdEnd: cdOff + cdSize === eocd, trailing: b.length - eocd - 22, entries };
  };
  out.archive = readZip(zip);
  out.archiveLedger = ledger();
  out.archiveSizeIsReservation = q(`SELECT reserved_bytes FROM data_export_archive_reservations WHERE state='ready'`) === String(zip.length);
  out.archiveFiles = readdirSync(exportsDir).map((n) => n.replace(/[0-9a-f]{48}/g, "H48")).sort();
  out.otherAttachments = sum(await call("GET", `/api/users/me/data-exports/${okId}/attachments`, undefined, as("bob")));

  // A replacing export keeps the older archive for its TTL (abandoned).
  writeFileSync(join(uploads, "one.png"), Buffer.from("0123456789AB"));
  const again = await create("alice");
  await sleep(3000);
  out.replaced = job(await call("GET", `/api/users/me/data-exports/${again.json?.data?.id}`, undefined, as("alice")));
  out.replacedLedger = ledger();
  out.replacedFiles = readdirSync(exportsDir).map((n) => n.replace(/[0-9a-f]{48}/g, "H48")).sort();
  out.oldAttachments = sum(await call("GET", `/api/users/me/data-exports/${okId}/attachments`, undefined, as("alice")));

  // Size mismatch against the snapshot: archive_unavailable.
  writeFileSync(join(uploads, "two.bin"), Buffer.alloc(10, 7));
  const mism = await create("alice");
  await sleep(2500);
  out.mismatch = job(await call("GET", `/api/users/me/data-exports/${mism.json?.data?.id}`, undefined, as("alice")));
  writeFileSync(join(uploads, "two.bin"), Buffer.alloc(70000, 7));

  // Startup recovery: an expired building lease, stale files, an expired
  // abandoned reservation whose files are gone.
  const hex48 = (c) => c.repeat(48);
  q(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,attachment_payload) VALUES ('${hex48("b")}','${id("bob")}','ready','{}',now() + interval '1 hour','building','[]')`);
  q(`INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until) VALUES ('${hex48("b")}','${id("bob")}',500,'building',now() + interval '1 hour','${hex48("c")}',now() - interval '1 minute'),
     ('${hex48("d")}','${id("carol")}',300,'abandoned',now() - interval '1 minute','${hex48("e")}',NULL)`);
  q(`UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes+800`);
  writeFileSync(join(exportsDir, `${hex48("1")}-${hex48("2")}.zip`), "stale");
  writeFileSync(join(exportsDir, `.tmp-${hex48("1")}-${hex48("2")}-123.zip`), "stale");
  writeFileSync(join(exportsDir, `.tmp-${hex48("b")}-${hex48("c")}-9.zip`), "building");
  writeFileSync(join(exportsDir, "unrelated.txt"), "keep");
  await h.restart();
  await sleep(1500);
  out.recovered = anon(q(`SELECT attachment_status, attachment_error FROM data_exports WHERE id='${hex48("b")}'`));
  out.recoveredLedger = ledger();
  out.recoveredFiles = readdirSync(exportsDir).map((n) => n.replace(/[0-9a-f]{48}/g, (m) => (/^(.)\1+$/.test(m) ? m.slice(0, 2) : "H48"))).sort();

  // The per-archive cap.
  await h.restart({ DATA_EXPORT_MAX_ARCHIVE_BYTES: "1000" });
  const quota = await create("alice");
  await sleep(2500);
  out.quota = job(await call("GET", `/api/users/me/data-exports/${quota.json?.data?.id}`, undefined, as("alice")));
  out.quotaLedger = ledger();
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
await new Promise((r) => setTimeout(r, 300));
// The archive's and the document's sizes vary by a byte or two with the times
// in them, whose trailing zeros Go leaves out: the archive's is compared with
// what the client got, the document's to the nearest hundred.
out.accessLog = h.accessLog(/data-exports\/[^/]+\//).map((l) => l.replace(/[0-9a-f]{48}/, "<ID>").replace(new RegExp(` ${zipBytes}$`), " <zip>")
  .replace(/(\/download 200 )(\d+)$/, (_, a, n) => `${a}about ${Math.round(n / 100) * 100}`)).sort();
h.done(out);
