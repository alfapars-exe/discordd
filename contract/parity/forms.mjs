// Multipart feedback (ticket, reply, admin reply) and multipart reports,
// and reports whose source is a DM or a group message, on a fresh
// database: every validation, the form limits (file count, body cap, the
// form's memory budget, per-file size), the content types that pick the
// multipart or the JSON path, the stored files (bytes on disk, names, rows),
// the app-log rows of failed feedback uploads, what the owner and an admin
// read back, how the files are served and to whom, and their removal with
// the ticket. Run once per server and diff.
// Usage: node contract/parity/forms.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const area = join(tmpdir(), `hichat-parity-forms-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
mkdirSync(uploads, { recursive: true });
process.env.UPLOAD_DIR = uploads;
// 64 KiB a file: the form cap is 5 x 64 KiB + 1 MiB.
const MAX = 65536;
process.env.UPLOAD_MAX_SIZE = String(MAX);
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
const h = await open(exe, port);
const { q, anon, users, as } = h;
const base = `http://127.0.0.1:${port}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sha = (b) => createHash("sha256").update(b).digest("hex").slice(0, 12);

const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
// The upload dir in an error text, in either separator style.
const paths = (s) => s.split(uploads).join("UPLOADS").split(uploads.replace(/\\/g, "/")).join("UPLOADS")
  .split(JSON.stringify(uploads).slice(1, -1)).join("UPLOADS");
// A stored file's random prefix ("/api/uploads/{16 hex}_name", and the same
// name in a path): the shape is kept, the value is not.
const hex = (s) => s.replace(/([/\\])[0-9a-f]{16}_/g, "$1HEX_");
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anon(hex(paths(JSON.stringify(v)))))));
// On Windows, Go's coarse clock can report a fresh 30-second cooldown as 31
// seconds (PARITY.md); the cooldown is normalized.
const cool = (s) => (typeof s === "string" ? s.replace(/\b3[01]\b/g, "30") : s);
const send = async (method, path, body, headers = {}) => {
  // A server that answers before it has read a large body may reset the
  // connection under the client: that is reported, not thrown.
  try {
    const r = await fetch(base + path, { method, headers, body });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json, text, retry: r.headers.get("retry-after") };
  } catch (e) {
    return { status: 0, json: null, text: `fetch failed: ${e.cause?.code ?? e.message}`, retry: null };
  }
};
const sum = (r) => [r.status, cool(anon(r.json?.error ?? null)), r.json?.code ?? null, cool(r.retry ?? null),
  r.json === null ? anon(r.text) : norm(r.json?.data)];

// ---- multipart bodies, byte for byte
const B = "XparityBOUNDARYx";
const MP = { "Content-Type": `multipart/form-data; boundary=${B}` };
const buf = (v) => (Buffer.isBuffer(v) ? v : Buffer.from(v));
const field = (name, value) => Buffer.concat([buf(`--${B}\r\nContent-Disposition: form-data; name="${name}"\r\n\r\n`), buf(value), buf("\r\n")]);
const file = (filename, bytes, type = "text/plain", fieldName = "files") => Buffer.concat([
  buf(`--${B}\r\nContent-Disposition: form-data; name="${fieldName}"; filename="`), buf(filename), buf(`"\r\nContent-Type: ${type}\r\n\r\n`),
  buf(bytes), buf("\r\n")]);
const END = buf(`--${B}--\r\n`);
const form = (...parts) => Buffer.concat([...parts, END]);
const fields = (o) => Object.entries(o).map(([k, v]) => field(k, v));

// ---- image bytes: a signature and a body that outlasts the 512 sniffed
// bytes, so a write that lost them would show in the hash.
const filler = (n, seed) => Buffer.from(Array.from({ length: n }, (_, i) => (i * 31 + seed * 7 + (i >> 3)) & 0xff));
const PNG = (n = 2000, seed = 1) => Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), filler(n - 8, seed)]);
const JPG = (n = 900, seed = 2) => Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe0]), filler(n - 4, seed)]);
const GIF = (n = 700, seed = 3) => Buffer.concat([buf("GIF89a"), filler(n - 6, seed)]);
const WEBP = (n = 600, seed = 4) => Buffer.concat([buf("RIFF"), Buffer.from([1, 2, 3, 4]), buf("WEBPVP8 "), filler(n - 16, seed)]);
const BMP = Buffer.concat([buf("BM"), filler(100, 5)]);
const SVG = buf(`<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>`);
const HTML = buf("<html><body>x</body></html>");
const PDF = buf("%PDF-1.7 not really");

// ---- what is on disk, by the name after the random prefix
const disk = () => readdirSync(uploads).filter((n) => statSync(join(uploads, n)).isFile())
  .map((n) => [n.replace(/^[0-9a-f]{16}_/, "HEX_"), sha(readFileSync(join(uploads, n)))]).sort();
const stored = (url) => {
  const p = join(uploads, url.replace("/api/uploads/", ""));
  return existsSync(p) ? sha(readFileSync(p)) : "missing";
};
const SERVE_HEADERS = ["content-type", "content-disposition", "cache-control", "x-content-type-options", "content-security-policy", "content-length"];
const serve = async (url, u) => {
  const r = await fetch(base + url.split("/").map(encodeURIComponent).join("/"), { headers: u ? as(u) : {} });
  const body = Buffer.from(await r.arrayBuffer());
  const hs = {};
  for (const k of SERVE_HEADERS) hs[k] = r.headers.get(k);
  if (hs["content-security-policy"] && hs["content-security-policy"] !== "sandbox") hs["content-security-policy"] = "csp";
  return r.status === 200 ? [200, hs, sha(body)] : [r.status, anon(body.toString())];
};
// The feedback rows of the app log, once the writer has flushed.
const feedbackLogs = async () => {
  await sleep(2500);
  return norm(JSON.parse(q(`SELECT coalesce(json_agg(t ORDER BY t.message), '[]') FROM (
    SELECT level, category, (SELECT username FROM users WHERE id=user_id) AS who, server_id, message, metadata::jsonb ? 'request_id' AS has_request_id,
      request_id <> '' AS request_id_set, event_code, component, error_kind, occurrence_count
    FROM app_logs WHERE category='feedback') t`) || "[]"));
};

const out = {};
try {
  const names = ["root", "owner", "peer", "third", "rep", "tgt", "oth", ...Array.from({ length: 34 }, (_, i) => `usr${i + 1}`)];
  await h.register(names);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  const T = (s) => `TIMESTAMPTZ '${s}'`;
  const good = { type: "bug", subject: "abc", content: "0123456789" };
  // The feedback limiter allows two submissions a minute per user: every
  // ticket call takes the next user's turn, two calls each.
  let turn = 0;
  const next = () => `usr${Math.floor(turn++ / 2) + 1}`;
  const fb = async (body, headers = MP, path = "/api/feedback", u = next()) => sum(await send("POST", path, body, { ...as(u), ...headers }));
  const JSONH = { "Content-Type": "application/json" };

  // ================= feedback: tickets =================
  out.ticket = {
    plain: await fb(form(...fields({ ...good, subject: "plain <b>" }))),
    twoFiles: await fb(form(...fields({ ...good, subject: "two files" }),
      file("shot one.png", PNG()), file("C:\\Users\\me\\b<1>.JPG", JPG(), "image/png"))),
    // Five files, the limit: two more images and three that are refused
    // (logged, left out). The claimed type is never trusted.
    mixed: await fb(form(...fields({ ...good, subject: "mixed" }),
      file("anim.gif", GIF(), "application/octet-stream"), file("pic.webp", WEBP(), "image/webp"),
      file("notes.png", "just text", "image/png"), file("empty.png", "", "image/png"),
      file("vector.png", SVG, "image/png"))),
    refused: await fb(form(...fields({ ...good, subject: "refused" }),
      file("old.bmp", BMP, "image/bmp"), file("page.png", HTML, "image/png"), file("doc.png", PDF, "image/png"))),
    sixFiles: await fb(form(...fields({ ...good, subject: "six files" }), ...Array.from({ length: 6 }, (_, i) => file(`f${i}.png`, PNG(600, i))))),
    // Files under another field count for the limit and are not stored.
    otherField: await fb(form(...fields({ ...good, subject: "other field" }), file("ignored.png", PNG(), "image/png", "file"))),
    otherFieldSix: await fb(form(...fields({ ...good, subject: "other six" }),
      ...Array.from({ length: 5 }, (_, i) => file(`g${i}.png`, PNG(600, i))), file("extra.png", PNG(), "image/png", "extra"))),
    // Over the per-file size inside the form cap: logged and left out.
    tooLarge: await fb(form(...fields({ ...good, subject: "too large" }), file("big.png", PNG(MAX + 1)), file("fits.png", PNG(MAX, 9)))),
    // Over the form cap (5 x 64 KiB + 1 MiB).
    overCap: await fb(form(...fields({ ...good, subject: "over cap" }), file("huge.png", PNG(5 * MAX + (1 << 20) + 1)))),
  };
  out.ticketValidation = {
    type: await fb(form(...fields({ ...good, type: "Bug" }))),
    typeMissing: await fb(form(...fields({ subject: "abc", content: "0123456789" }))),
    typeSecret: await fb(form(...fields({ ...good, type: "token=abcdef" }))),
    typeSecretJson: await fb(JSON.stringify({ ...good, type: "token=abcdef" }), JSONH),
    typeBytes: await fb(form(field("type", Buffer.from([0x62, 0xff, 0x67])), ...fields({ subject: "abc", content: "0123456789" }))),
    subjectShort: await fb(form(...fields({ ...good, subject: "ab" }))),
    subjectLong: await fb(form(...fields({ ...good, subject: "é".repeat(101) }))),
    subjectEdge: await fb(form(...fields({ ...good, subject: "é".repeat(100) }))),
    contentShort: await fb(form(...fields({ ...good, content: "short" }), file("never.png", PNG()))),
    contentLong: await fb(form(...fields({ ...good, content: "x".repeat(5001) }))),
    // Bytes that are not UTF-8 reach the database, which refuses them.
    subjectBytes: await fb(form(field("subject", Buffer.from([0x61, 0x62, 0xff, 0x63])), ...fields({ type: "bug", content: "0123456789" }))),
    // The first of repeated fields wins; the URL query wins over the form.
    repeated: await fb(form(field("subject", "first wins"), field("subject", "second"), ...fields({ type: "bug", content: "0123456789" }))),
    query: await fb(form(...fields({ ...good, subject: "from the form" })), MP, "/api/feedback?type=question&subject=from%20the%20query"),
    badQuery: await fb(form(...fields({ ...good, subject: "bad query" })), MP, "/api/feedback?x=%zz"),
  };
  out.ticketContentTypes = {
    mixed: await fb(form(...fields(good)), { "Content-Type": `multipart/mixed; boundary=${B}` }),
    related: await fb(JSON.stringify(good), { "Content-Type": "multipart/related" }),
    noBoundary: await fb(form(...fields(good)), { "Content-Type": "multipart/form-data" }),
    wrongBoundary: await fb(form(...fields(good)), { "Content-Type": "multipart/form-data; boundary=other" }),
    upperCase: await fb(form(...fields(good)), { "Content-Type": `Multipart/form-data; boundary=${B}` }),
    quotedBoundary: await fb(form(...fields({ ...good, subject: "quoted boundary" })), { "Content-Type": `multipart/form-data; charset=utf-8; boundary="${B}"` }),
    jsonBody: await fb(JSON.stringify(good), MP),
    emptyBody: await fb("", MP),
    urlencoded: await fb("type=bug&subject=abc&content=0123456789", { "Content-Type": "application/x-www-form-urlencoded" }),
    jsonAsText: await fb(JSON.stringify({ ...good, subject: "json as text" }), { "Content-Type": "text/plain" }),
  };
  // The shapes mime/multipart accepts or refuses.
  const raw = (s) => buf(s.replace(/\n/g, "\r\n"));
  out.ticketShapes = {
    lfOnly: await fb(buf(`--${B}\nContent-Disposition: form-data; name="type"\n\nbug\n--${B}\nContent-Disposition: form-data; name="subject"\n\nlf only\n--${B}\nContent-Disposition: form-data; name="content"\n\n0123456789\n--${B}--\n`)),
    preamble: await fb(Buffer.concat([buf("ignored preamble\r\n"), form(...fields({ ...good, subject: "preamble" })), buf("ignored epilogue")])),
    quotedPrintable: await fb(form(buf(`--${B}\r\nContent-Disposition: form-data; name="subject"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nq=3Dp =C3=A9\r\n`), ...fields({ type: "bug", content: "0123456789" }))),
    noFinalBoundary: await fb(Buffer.concat(fields({ ...good, subject: "no final" }))),
    // The input ends inside a part's header block: the parts before it
    // are the form.
    endsInHeaders: await fb(Buffer.concat([...fields({ ...good, subject: "ends in headers" }), raw(`--${B}\nContent-Disposition: form-data; name="files"; filename="cut.png"`)])),
    endsAfterBoundary: await fb(Buffer.concat([...fields({ ...good, subject: "ends after boundary" }), raw(`--${B}\n`)])),
    // It ends inside a part's data: refused.
    endsInData: await fb(Buffer.concat([...fields({ ...good, subject: "ends in data" }), raw(`--${B}\nContent-Disposition: form-data; name="files"; filename="cut.png"\n\n`), PNG()])),
    badHeader: await fb(Buffer.concat([raw(`--${B}\nno colon here\n\nv\n`), END])),
    noName: await fb(form(raw(`--${B}\nContent-Disposition: form-data; filename="anon.png"\n\n`), PNG(), buf("\r\n"), ...fields({ ...good, subject: "no name" }))),
    emptyFilename: await fb(form(...fields({ ...good, subject: "empty filename" }), file("", PNG()))),
  };
  out.ticketNames = {
    names: await fb(form(...fields({ ...good, subject: "names" }),
      file("résumé ✓.png", PNG(600, 11)), file("..", PNG(600, 12)), file("a/b/../c.png", PNG(600, 13)),
      file("ev\u202eil\u200b.png", PNG(600, 14)), file(" spaced .png ", PNG(600, 15)))),
    // A control character in a header value is a malformed header.
    controlName: await fb(form(...fields({ ...good, subject: "control name" }), file("be\u0007ll.png", PNG(600, 10)))),
    // Names the file system may refuse: the failure is logged with the path.
    hostile: await fb(form(...fields({ ...good, subject: "hostile" }),
      file("que?stion*.png", PNG(600, 16)), file(`${"n".repeat(300)}.png`, PNG(600, 17)), file("dup.png", PNG(600, 18)),
      file("dup.png", PNG(600, 19)), file(Buffer.from([0x62, 0xff, 0x2e, 0x70, 0x6e, 0x67]), PNG(600, 20)))),
  };
  out.ticketLogs = await feedbackLogs();

  // ================= feedback: replies =================
  // "owner" files two tickets (its two submissions of the minute).
  const mine = await send("POST", "/api/feedback", JSON.stringify({ ...good, subject: "owner one" }), { ...as("owner"), ...JSONH });
  const t1 = mine.json.data.id;
  const second = await send("POST", "/api/feedback", form(...fields({ ...good, subject: "owner two" }), file("first.png", PNG(1200, 21))), { ...as("owner"), ...MP });
  const t2 = second.json.data.id;
  out.ownerTickets = [sum(mine), sum(second)];
  out.ownerLimited = sum(await send("POST", `/api/feedback/${t1}/reply`, form(field("content", "x"), file("late.png", PNG())), { ...as("owner"), ...MP }));
  // The limiter answers before the body is read: a form that would not parse.
  out.ownerLimitedCreate = sum(await send("POST", "/api/feedback", "not a form", { ...as("owner"), ...MP }));
  out.ownerLimitedBadReply = sum(await send("POST", `/api/feedback/${t1}/reply`, "not a form", { ...as("owner"), ...MP }));
  // The admin route has no limiter and shares the reply parser.
  const adm = async (body, headers = MP, t = t1, qs = "") => sum(await send("POST", `/api/admin/feedback/${t}/reply${qs}`, body, { ...as("root"), ...headers }));
  out.adminReply = {
    plain: await adm(form(field("content", "admin <says>"))),
    files: await adm(form(field("content", "with files"), file("r1.png", PNG(1500, 22)), file("r2.gif", GIF(800, 23)))),
    refused: await adm(form(field("content", "one refused"), file("keep.jpg", JPG(700, 24)), file("drop.txt", "plain text"), file("big.png", PNG(MAX + 1, 25)))),
    empty: await adm(form(field("content", ""), file("never.png", PNG()))),
    missingContent: await adm(form(file("never.png", PNG()))),
    long: await adm(form(field("content", "z".repeat(5001)))),
    edge: await adm(form(field("content", "z".repeat(5000)))),
    sixFiles: await adm(form(field("content", "six"), ...Array.from({ length: 6 }, (_, i) => file(`s${i}.png`, PNG(600, i))))),
    overCap: await adm(form(field("content", "cap"), file("huge.png", PNG(5 * MAX + (1 << 20) + 1)))),
    mixedType: await adm(form(field("content", "x")), { "Content-Type": `multipart/mixed; boundary=${B}` }),
    noBoundary: await adm(form(field("content", "x")), { "Content-Type": "multipart/form-data" }),
    jsonInForm: await adm(JSON.stringify({ content: "x" }), MP),
    query: await adm(form(field("content", "from the form")), MP, t1, "?content=from%20the%20query"),
    bytes: await adm(form(field("content", Buffer.from([0x68, 0xff, 0x69])))),
    missingTicket: await adm(form(field("content", "x"), file("never.png", PNG())), MP, "nope"),
    onSecond: await adm(form(field("content", "second ticket"), file("r3.webp", WEBP(900, 26))), MP, t2),
    json: await adm(JSON.stringify({ content: "json reply" }), JSONH),
    member: sum(await send("POST", `/api/admin/feedback/${t1}/reply`, form(field("content", "x")), { ...as("peer"), ...MP })),
    anonymous: sum(await send("POST", `/api/admin/feedback/${t1}/reply`, form(field("content", "x")), MP)),
  };
  // A user's own replies: "peer" and "third" each own a ticket by SQL, so
  // their two submissions are replies.
  q(`INSERT INTO feedback_tickets(id,user_id,type,subject,content,status,created_at,updated_at) VALUES
     ('tp','${id("peer")}','bug','peer ticket','0123456789','open',${T("2025-01-05 00:00:00+00")},${T("2025-01-05 00:00:00+00")}),
     ('tt','${id("third")}','other','third ticket','0123456789','open',${T("2025-01-06 00:00:00+00")},${T("2025-01-06 00:00:00+00")})`);
  const rep = async (u, t, body, headers = MP) => sum(await send("POST", `/api/feedback/${t}/reply`, body, { ...as(u), ...headers }));
  out.userReply = {
    own: await rep("peer", "tp", form(field("content", "my reply"), file("u1.png", PNG(1000, 27)), file("u2.txt", "nope"))),
    notOwn: await rep("peer", "tt", form(field("content", "not mine"), file("never.png", PNG()))),
    limited: await rep("peer", "tp", form(field("content", "third call"))),
    tooMany: await rep("third", "tt", form(field("content", "x"), ...Array.from({ length: 6 }, (_, i) => file(`s${i}.png`, PNG(600, i))))),
    ownPlain: await rep("third", "tt", form(field("content", "plain reply"))),
  };
  out.replyLogs = await feedbackLogs();

  // ================= feedback: read back, files, serving =================
  q(`UPDATE feedback_replies SET created_at=${T("2025-02-01 00:00:00+00")} + (SELECT count(*) FROM feedback_replies o WHERE o.ticket_id=feedback_replies.ticket_id AND o.created_at < feedback_replies.created_at) * INTERVAL '1 second'`);
  q(`UPDATE feedback_attachments a SET created_at=${T("2025-02-02 00:00:00+00")} + (SELECT count(*) FROM feedback_attachments o WHERE o.ticket_id=a.ticket_id AND (o.created_at,o.filename) < (a.created_at,a.filename)) * INTERVAL '1 second'`);
  const get = async (u, p) => sum(await send("GET", p, undefined, as(u)));
  out.read = {
    owner1: await get("owner", `/api/feedback/${t1}`),
    owner2: await get("owner", `/api/feedback/${t2}`),
    other: await get("peer", `/api/feedback/${t2}`),
    admin1: await get("root", `/api/admin/feedback/${t1}`),
    admin2: await get("root", `/api/admin/feedback/${t2}`),
    peer: await get("peer", "/api/feedback/tp"),
    mine: await get("owner", "/api/feedback"),
    adminList: await get("root", "/api/admin/feedback?limit=100"),
  };
  out.attachmentRows = q(`SELECT t.subject, a.reply_id IS NOT NULL, a.filename, a.file_size, a.mime_type, a.file_url ~ '^/api/uploads/[0-9a-f]{16}_', length(a.id)
    FROM feedback_attachments a JOIN feedback_tickets t ON t.id=a.ticket_id ORDER BY t.subject, a.filename, a.file_size, a.created_at`).split("\n");
  const urls = q(`SELECT a.file_url FROM feedback_attachments a JOIN feedback_tickets t ON t.id=a.ticket_id ORDER BY t.subject, a.filename, a.file_size, a.created_at`).split("\n");
  out.attachmentFiles = urls.map((u) => [u.replace(/[0-9a-f]{16}_/, "HEX_"), stored(u)]);
  out.diskAfterFeedback = disk();
  const firstUrl = second.json.data.attachments[0].file_url;
  out.serve = {
    owner: await serve(firstUrl, "owner"),
    admin: await serve(firstUrl, "root"),
    other: await serve(firstUrl, "peer"),
    anonymous: await serve(firstUrl),
    gif: await serve(q(`SELECT file_url FROM feedback_attachments WHERE filename='r2.gif'`), "owner"),
    jpg: await serve(q(`SELECT file_url FROM feedback_attachments WHERE filename='keep.jpg'`), "root"),
    webp: await serve(q(`SELECT file_url FROM feedback_attachments WHERE filename='r3.webp'`), "owner"),
    unicode: await serve(q(`SELECT file_url FROM feedback_attachments WHERE filename LIKE 'r_sum_%'`), "root"),
  };
  // Deleting a ticket removes its files, the replies' too.
  out.del = {
    other: sum(await send("DELETE", `/api/feedback/${t1}`, undefined, as("peer"))),
    ok1: sum(await send("DELETE", `/api/feedback/${t1}`, undefined, as("owner"))),
    ok2: sum(await send("DELETE", `/api/feedback/${t2}`, undefined, as("owner"))),
    served: await serve(firstUrl, "owner"),
  };
  out.diskAfterDelete = disk();
  out.feedbackRows = q(`SELECT u.username, t.type, t.subject, t.status, (SELECT count(*) FROM feedback_replies r WHERE r.ticket_id=t.id), (SELECT count(*) FROM feedback_attachments a WHERE a.ticket_id=t.id)
    FROM feedback_tickets t JOIN users u ON u.id=t.user_id ORDER BY t.subject, u.username`).split("\n");

  // ================= reports =================
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("oth")}',${T("2025-03-04 10:11:12+00")})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("rep")}'),('s1','${id("tgt")}'),('s1','${id("oth")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T("2025-03-04 10:11:12+00")})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("rep")}','every','s1'),('${id("tgt")}','every','s1'),('${id("oth")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T("2025-03-04 10:11:12+00")})`);
  const chanMsg = (await send("POST", "/api/servers/s1/channels/t1/messages", JSON.stringify({ content: "rude" }), { ...as("tgt"), ...JSONH })).json?.data?.id;
  // DMs: rep-tgt (three messages), tgt-oth (rep is not in it).
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('d1','${id("rep")}','${id("tgt")}',${T("2025-03-04 10:11:12+00")}), ('d2','${id("tgt")}','${id("oth")}',${T("2025-03-04 10:11:12+00")})`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content,created_at) VALUES
     ('dm1','d1','${id("tgt")}','first',${T("2025-03-04 10:11:13+00")}), ('dm2','d1','${id("rep")}','mine',${T("2025-03-04 10:11:14+00")}),
     ('dm3','d1','${id("tgt")}','third',${T("2025-03-04 10:11:15+00")}), ('dm4','d2','${id("tgt")}','elsewhere',${T("2025-03-04 10:11:16+00")})`);
  q(`INSERT INTO dm_reactions(id,dm_message_id,user_id,emoji) VALUES ('dr1','dm3','${id("rep")}','ok')`);
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url) VALUES ('da1','dm3','x.png','/api/uploads/x.png')`);
  // Groups: g1 has rep, tgt and oth; g2 has tgt and oth; "third" left g1.
  q(`INSERT INTO group_dm_channels(id,owner_id,name,call_room_key) VALUES ('g1','${id("oth")}','G1','room-g1'), ('g2','${id("oth")}','G2','room-g2')`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('g1','${id("rep")}'),('g1','${id("tgt")}'),('g1','${id("oth")}'),('g2','${id("tgt")}'),('g2','${id("oth")}')`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,ciphertext,sender_device_id,key_epoch) VALUES
     ('gm1','g1','${id("tgt")}','c1','d',1), ('gm2','g1','${id("oth")}','c2','d',1), ('gm3','g1','${id("tgt")}','c3','d',1),
     ('gm4','g2','${id("tgt")}','c4','d',1), ('gm5','g1','${id("third")}','c5','d',1)`);

  const D = "this is long enough";
  const rp = async (target, body, headers = MP, u = "rep", qs = "") => sum(await send("POST", `/api/users/${target}/report${qs}`, body, { ...as(u), ...headers }));
  const tgt = id("tgt");
  const rf = (o, ...files) => form(...fields(o), ...files);
  out.reportValidation = {
    reason: await rp(tgt, rf({ reason: "Spam", description: D })),
    reasonMissing: await rp(tgt, rf({ description: D })),
    reasonSecret: await rp(tgt, rf({ reason: "token=abcdef", description: D })),
    reasonBytes: await rp(tgt, form(field("reason", Buffer.from([0x73, 0xff])), field("description", D))),
    short: await rp(tgt, rf({ reason: "spam", description: "   short    " })),
    shortUnicodeSpace: await rp(tgt, rf({ reason: "spam", description: "\u00a0\u2003 nine char \u3000" })),
    long: await rp(tgt, rf({ reason: "spam", description: "é".repeat(1001) })),
    kind: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "x" })),
    kindOnlyServer: await rp(tgt, rf({ reason: "spam", description: D, source_server_id: "s1" })),
    srcMissing: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_message_id: "dm1" })),
    srcServer: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "channel", source_channel_id: "t1", source_message_id: "m" })),
    privateServerDm: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_server_id: "s1", source_channel_id: "d1", source_message_id: "dm1" })),
    privateServerGroup: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "group", source_server_id: "s1", source_channel_id: "g1", source_message_id: "gm1" })),
    consentNoSource: await rp(tgt, rf({ reason: "spam", description: D, evidence_content: "x", evidence_consent: "true" })),
    consentMissing: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_channel_id: "d1", source_message_id: "dm1", evidence_content: "x" })),
    consentNotTrue: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_channel_id: "d1", source_message_id: "dm1", evidence_content: "x", evidence_consent: "True" })),
    consentOne: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_channel_id: "d1", source_message_id: "dm1", evidence_content: "x", evidence_consent: "1" })),
    evidenceBlank: await rp(tgt, rf({ reason: "spam", description: D, evidence_content: "   " })),
    evidenceLong: await rp(tgt, rf({ reason: "spam", description: D, source_kind: "dm", source_channel_id: "d1", source_message_id: "dm1", evidence_content: "a".repeat(1000), evidence_consent: "true" })),
    self: await rp(id("rep"), rf({ reason: "spam", description: D })),
    missingUser: await rp("nobody", rf({ reason: "spam", description: D })),
    descriptionBytes: await rp(id("oth"), form(field("reason", "spam"), field("description", Buffer.concat([buf(D), Buffer.from([0xff])])))),
  };
  out.reportContentTypes = {
    mixed: await rp(tgt, rf({ reason: "spam", description: D }), { "Content-Type": `multipart/mixed; boundary=${B}` }),
    mixedJson: await rp(id("third"), JSON.stringify({ reason: "spam", description: `${D} mixed json` }), { "Content-Type": "multipart/mixed" }),
    noBoundary: await rp(tgt, rf({ reason: "spam", description: D }), { "Content-Type": "multipart/form-data" }),
    formDataX: await rp(tgt, rf({ reason: "spam", description: D }), { "Content-Type": `multipart/form-dataX; boundary=${B}` }),
    upperCase: await rp(tgt, rf({ reason: "spam", description: D }), { "Content-Type": `Multipart/form-data; boundary=${B}` }),
    jsonBody: await rp(tgt, JSON.stringify({ reason: "spam", description: D }), MP),
    urlencoded: await rp(tgt, "reason=spam&description=this+is+long+enough", { "Content-Type": "application/x-www-form-urlencoded" }),
    sixFiles: await rp(tgt, rf({ reason: "spam", description: D }, ...Array.from({ length: 6 }, (_, i) => file(`e${i}.png`, PNG(600, i))))),
    overCap: await rp(tgt, rf({ reason: "spam", description: D }, file("huge.png", PNG(5 * MAX + (1 << 20) + 1)))),
    badQuery: await rp(tgt, rf({ reason: "spam", description: D }), MP, "rep", "?x=%zz"),
  };
  out.reportsBefore = q(`SELECT count(*) FROM reports`);

  // ---- sources: DM
  const dm = (o = {}) => ({ reason: "harassment", description: D, source_kind: "dm", source_channel_id: "d1", source_message_id: "dm1", ...o });
  out.reportDm = {
    notMember: await rp(tgt, rf(dm({ source_channel_id: "d2", source_message_id: "dm4" }))),
    unknownChannel: await rp(tgt, rf(dm({ source_channel_id: "nope" }))),
    unknownMessage: await rp(tgt, rf(dm({ source_message_id: "nope" }))),
    otherChannelMessage: await rp(tgt, rf(dm({ source_message_id: "dm4" }))),
    groupIdAsDm: await rp(tgt, rf(dm({ source_channel_id: "g1", source_message_id: "gm1" }))),
    wrongAuthor: await rp(id("oth"), rf(dm())),
    ownMessage: await rp(tgt, rf(dm({ source_message_id: "dm2" }))),
    messageBytes: await rp(tgt, form(...fields({ reason: "spam", description: D, source_kind: "dm", source_channel_id: "d1" }), field("source_message_id", Buffer.from([0x64, 0xff])))),
    // Metadata only: consent is false, so the evidence fields stay empty.
    ok: await rp(tgt, rf(dm({ description: `  ${D} <dm>  ` }))),
    again: await rp(tgt, rf(dm({ reason: "spam" }))),
    againJson: await rp(tgt, JSON.stringify(dm({ reason: "spam" })), JSONH),
    // Another message of the same DM, with consented evidence and files.
    evidence: await rp(tgt, rf(dm({ source_message_id: "dm3", evidence_consent: "true", evidence_content: "  what was said <b>  " }),
      file("proof.png", PNG(1800, 31), "image/png"), file("notes.txt", "text evidence"), file("proof2.jpg", JPG(900, 32)))),
    // The other user of the DM reports the reporter's message, as JSON.
    reverse: await rp(id("rep"), JSON.stringify(dm({ source_message_id: "dm2", evidence_consent: true })), JSONH, "tgt"),
    jsonConsentString: await rp(id("rep"), JSON.stringify(dm({ source_message_id: "dm2", evidence_consent: "true" })), JSONH, "tgt"),
  };
  // ---- sources: group
  const gr = (o = {}) => ({ reason: "inappropriate_content", description: D, source_kind: "group", source_channel_id: "g1", source_message_id: "gm1", ...o });
  out.reportGroup = {
    notMember: await rp(tgt, rf(gr({ source_channel_id: "g2", source_message_id: "gm4" }))),
    removedMember: await rp(tgt, rf(gr()), MP, "third"),
    unknownGroup: await rp(tgt, rf(gr({ source_channel_id: "nope" }))),
    unknownMessage: await rp(tgt, rf(gr({ source_message_id: "nope" }))),
    otherGroupMessage: await rp(tgt, rf(gr({ source_message_id: "gm4" }))),
    dmIdAsGroup: await rp(tgt, rf(gr({ source_channel_id: "d1", source_message_id: "dm1" }))),
    wrongAuthor: await rp(tgt, rf(gr({ source_message_id: "gm2" }))),
    ok: await rp(tgt, rf(gr())),
    again: await rp(tgt, JSON.stringify(gr()), JSONH),
    evidence: await rp(tgt, JSON.stringify(gr({ source_message_id: "gm3", evidence_consent: true, evidence_content: " decrypted " })), JSONH),
    // The author left the group: its message is still the group's.
    leftAuthor: await rp(id("third"), rf(gr({ source_message_id: "gm5" }), file("g.gif", GIF(650, 33)))),
    byOther: await rp(tgt, rf(gr({ source_message_id: "gm1", evidence_consent: "true" })), MP, "oth"),
  };
  // ---- sources: channel, through the form
  const ch = (o = {}) => ({ reason: "spam", description: D, source_kind: "channel", source_server_id: "s1", source_channel_id: "t1", source_message_id: chanMsg, ...o });
  out.reportChannel = {
    unknown: await rp(tgt, rf(ch({ source_message_id: "nope" }))),
    notMember: await rp(tgt, rf(ch()), MP, "peer"),
    ok: await rp(tgt, rf(ch({ evidence_consent: "true", evidence_content: "rude" }), file("chan.webp", WEBP(640, 34)))),
    again: await rp(tgt, rf(ch())),
  };
  // ---- plain reports with files; the pending pair check
  out.reportPlain = {
    // rep already has pending reports against tgt (message ones count).
    pendingPair: await rp(tgt, rf({ reason: "other", description: D }, file("never.png", PNG()))),
    files: await rp(tgt, rf({ reason: "impersonation", description: `${D} files` },
      file("one.png", PNG(2100, 35)), file("two.gif", GIF(700, 36)), file("big.png", PNG(MAX + 1, 37)),
      file("exact.png", PNG(MAX, 38)), file("svg.png", SVG)), MP, "peer"),
    otherField: await rp(id("oth"), rf({ reason: "other", description: `${D} other field` }, file("ignored.png", PNG(), "image/png", "file")), MP, "peer"),
    query: await rp(id("rep"), rf({ reason: "spam", description: "from the form body" }), MP, "peer", "?reason=other&description=from%20the%20query%20string"),
    noFilesNull: await rp(id("third"), rf({ reason: "other", description: `${D} no files` }), MP, "peer"),
    hostile: await rp(id("root"), rf({ reason: "other", description: `${D} hostile` }, file("que?stion.png", PNG(600, 39)), file("résumé.png", PNG(600, 40))), MP, "peer"),
  };

  // ---- what an admin reads back
  q(`UPDATE reports r SET created_at=${T("2025-04-01 00:00:00+00")} + (SELECT count(*) FROM reports o WHERE (o.created_at,o.id) < (r.created_at,r.id)) * INTERVAL '1 second'`);
  q(`UPDATE report_attachments a SET created_at=${T("2025-04-02 00:00:00+00")} + (SELECT count(*) FROM report_attachments o WHERE o.report_id=a.report_id AND (o.created_at,o.filename) < (a.created_at,a.filename)) * INTERVAL '1 second'`);
  const admin = async (qs) => sum(await send("GET", `/api/admin/reports${qs}`, undefined, as("root")));
  out.adminReports = { all: await admin("?limit=100"), pending: await admin("?status=pending&limit=2") };
  const evidenceId = q(`SELECT id FROM reports WHERE source_message_id='dm3'`);
  out.adminStatus = sum(await send("PATCH", `/api/admin/reports/${evidenceId}/status`, JSON.stringify({ status: "resolved" }), { ...as("root"), ...JSONH }));
  // Resolved: the same message can be reported again.
  out.reportDmAfterResolve = await rp(tgt, rf(dm({ source_message_id: "dm3" })));
  out.reportRows = q(`SELECT (SELECT username FROM users WHERE id=reporter_id), (SELECT username FROM users WHERE id=reported_user_id), reason, description, status,
     coalesce(source_kind,'NULL'), coalesce(source_server_id,'NULL'), coalesce(source_channel_id,'NULL'),
     CASE WHEN source_message_id IS NULL THEN 'NULL' WHEN source_message_id='${chanMsg}' THEN 'chan' ELSE source_message_id END,
     coalesce(evidence_content,'NULL'), evidence_shared FROM reports ORDER BY created_at, description`).split("\n");
  out.reportAttachmentRows = q(`SELECT r.description, a.filename, a.file_size, a.mime_type, a.file_url ~ '^/api/uploads/[0-9a-f]{16}_', a.id ~ '^[0-9a-f]{16}$'
    FROM report_attachments a JOIN reports r ON r.id=a.report_id ORDER BY r.description, a.filename`).split("\n");
  const rurls = q(`SELECT a.file_url FROM report_attachments a JOIN reports r ON r.id=a.report_id ORDER BY r.description, a.filename`).split("\n");
  out.reportFiles = rurls.map((u) => [u.replace(/[0-9a-f]{16}_/, "HEX_"), stored(u)]);
  const proof = q(`SELECT file_url FROM report_attachments WHERE filename='proof.png'`);
  out.serveReport = {
    reporter: await serve(proof, "rep"),
    admin: await serve(proof, "root"),
    reported: await serve(proof, "tgt"),
    other: await serve(proof, "oth"),
    anonymous: await serve(proof),
    gif: await serve(q(`SELECT file_url FROM report_attachments WHERE filename='g.gif'`), "rep"),
  };
  out.diskAfterReports = disk();
  out.reportLogs = q(`SELECT count(*) FROM app_logs WHERE category='feedback'`);
  out.tables = h.tables();

  // ================= a larger per-file size: the form's memory budget =================
  // 3 MiB a file: the cap is 16 MiB and the form may keep 3 MiB + 10 MiB
  // in memory (names, values and headers; files past 3 MiB go to disk).
  const MAX2 = 3 << 20;
  await h.restart({ UPLOAD_MAX_SIZE: String(MAX2) });
  turn = 0; // the limiter lives in memory: every user has two turns again
  const budget = MAX2 + (10 << 20);
  // One value named "content" costs 7 + 200 and its bytes.
  const fits = budget - 207;
  out.budget = {
    valueFits: await fb(form(field("content", Buffer.alloc(fits, 0x61)))),
    valueOver: await fb(form(field("content", Buffer.alloc(fits + 1, 0x61)))),
    // A file kept in memory (3 MiB fits) leaves 10 MiB less its headers.
    fileThenValue: await fb(form(file("mem.png", PNG(MAX2, 41)), field("content", Buffer.alloc(9 << 20, 0x61)))),
    fileThenValueOver: await fb(form(file("mem.png", PNG(MAX2, 41)), field("content", Buffer.alloc(10 << 20, 0x61)))),
    // A file over 3 MiB goes to disk and costs nothing: the same value fits.
    diskFileThenValue: await fb(form(file("disk.png", PNG(MAX2 + 1, 42)), field("content", Buffer.alloc(10 << 20, 0x61)))),
    exactFile: await fb(form(...fields({ ...good, subject: "exact file" }), file("exact3.png", PNG(MAX2, 43)), file("over3.png", PNG(MAX2 + 1, 44)))),
    reportValueOver: await rp(tgt, form(field("reason", "spam"), field("description", Buffer.alloc(budget, 0x61)))),
    reportValueFits: await rp(tgt, form(field("reason", "spam"), field("description", Buffer.alloc(budget - 600, 0x61)))),
  };
  out.budgetLogs = await feedbackLogs();
  out.budgetFiles = q(`SELECT a.filename, a.file_size, a.mime_type FROM feedback_attachments a JOIN feedback_tickets t ON t.id=a.ticket_id WHERE t.subject='exact file'`).split("\n");
  out.budgetStored = stored(q(`SELECT file_url FROM feedback_attachments WHERE filename='exact3.png'`));
  out.tablesEnd = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(JSON.parse(anon(JSON.stringify(out))));
