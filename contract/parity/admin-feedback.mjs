// Feedback tickets (JSON bodies) and the admin feedback routes on a fresh
// database. The feedback limiter allows 2 submissions (tickets and replies
// together) a minute per user, so most calls use their own user.
// Usage: node contract/parity/admin-feedback.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(anon(JSON.stringify(v)))));
// On Windows, Go's coarse clock can report a fresh 30-second cooldown as 31
// seconds (PARITY.md); the cooldown is normalized.
const cool = (s) => (typeof s === "string" ? s.replace(/\b3[01]\b/g, "30") : s);
const sum = (r) => [r.status, cool(anon(r.json?.error ?? null)), r.json?.code ?? null, cool(r.retry ?? null),
  r.json === null ? anon(r.text) : norm(r.json?.data)];
const json = (v) => (typeof v === "string" ? v : JSON.stringify(v));

const out = {};
try {
  const names = ["root", ...Array.from({ length: 16 }, (_, i) => `usr${i + 1}`)];
  await h.register(names);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`UPDATE users SET display_name='Uno <1>' WHERE id='${id("usr1")}'`);
  const T = (s) => `TIMESTAMPTZ '${s}'`;
  const fb = async (u, body, path = "/api/feedback", m = "POST", headers = {}) =>
    sum(await call(m, path, body === undefined ? undefined : json(body), { ...as(u), ...headers }));
  const good = { type: "bug", subject: "abc", content: "0123456789" };

  out.create = {
    bad: await fb("usr2", "{"),
    typed: await fb("usr3", { type: 1 }),
    type: await fb("usr4", { ...good, type: "Bug" }),
    subject: await fb("usr5", { ...good, subject: "ab" }),
    subjectLong: await fb("usr5", { ...good, subject: "é".repeat(101) }),
    content: await fb("usr6", { ...good, content: "short" }),
    contentLong: await fb("usr6", { ...good, content: "x".repeat(5001) }),
    ok1: await fb("usr1", { ...good, subject: "first <b>", extra: 1 }),
    ok2: await fb("usr1", { type: "question", subject: "é".repeat(100), content: "y".repeat(5000) }),
    limited: await fb("usr1", good),
    ok3: await fb("usr8", { type: "other", subject: "u8 one", content: "0123456789" }),
  };
  const ticket = (subject) => q(`SELECT id FROM feedback_tickets WHERE subject='${subject}'`);
  const t1 = ticket("first <b>");
  const t3 = ticket("u8 one");
  q(`UPDATE feedback_tickets SET created_at=${T("2025-01-01 00:00:00+00")}, updated_at=${T("2025-01-01 00:00:00+00")} WHERE id='${t1}'`);
  q(`UPDATE feedback_tickets SET created_at=${T("2025-01-02 00:00:00+00")}, updated_at=${T("2025-01-02 00:00:00+00")} WHERE id<>'${t1}' AND user_id='${id("usr1")}'`);
  q(`UPDATE feedback_tickets SET created_at=${T("2025-01-03 00:00:00.5+00")}, updated_at=${T("2025-01-03 00:00:00.5+00")} WHERE id='${t3}'`);

  out.replies = {
    bad: await fb("usr8", "[", `/api/feedback/${t3}/reply`),
    empty: await fb("usr9", {}, `/api/feedback/${t3}/reply`),
    long: await fb("usr9", { content: "z".repeat(5001) }, `/api/feedback/${t3}/reply`),
    missing: await fb("usr10", { content: "hi" }, `/api/feedback/nope/reply`),
    other: await fb("usr10", { content: "hi" }, `/api/feedback/${t3}/reply`),
    own: await fb("usr12", { content: "first" }, `/api/feedback/${t3}/reply`),
  };
  // u12 does not own t3: move it so u12's next reply is its own.
  q(`UPDATE feedback_tickets SET user_id='${id("usr12")}' WHERE id='${t3}'`);
  out.replies.own2 = await fb("usr12", { content: "<second>" }, `/api/feedback/${t3}/reply`);
  out.replies.admin = await fb("root", { content: "admin says" }, `/api/admin/feedback/${t3}/reply`);
  out.replies.adminBad = await fb("root", "x", `/api/admin/feedback/${t3}/reply`);
  out.replies.adminMissing = await fb("root", { content: "x" }, `/api/admin/feedback/nope/reply`);
  out.replies.member = await fb("usr13", { content: "x" }, `/api/admin/feedback/${t3}/reply`);
  q(`UPDATE feedback_replies SET created_at=${T("2025-02-01 00:00:00+00")} + (CASE content WHEN 'first' THEN 0 WHEN '<second>' THEN 1 ELSE 2 END) * INTERVAL '1 second'`);
  q(`INSERT INTO feedback_attachments(id,ticket_id,reply_id,filename,file_url,file_size,mime_type,created_at) VALUES
     ('fa1','${t3}',NULL,'a.png','/api/uploads/feedback/a.png',10,'image/png',${T("2025-02-02 00:00:00+00")}),
     ('fa2','${t3}',(SELECT id FROM feedback_replies WHERE content='first'),'b.txt','/api/uploads/feedback/b.txt',NULL,NULL,${T("2025-02-03 00:00:00+00")})`);

  const get = async (u, p) => sum(await call("GET", p, undefined, as(u)));
  out.get = {
    own: await get("usr12", `/api/feedback/${t3}`),
    other: await get("usr1", `/api/feedback/${t3}`),
    missing: await get("usr1", "/api/feedback/nope"),
    noReplies: await get("usr1", `/api/feedback/${t1}`),
    admin: await get("root", `/api/admin/feedback/${t3}`),
    adminMissing: await get("root", "/api/admin/feedback/nope"),
  };
  out.list = {
    mine: await get("usr1", "/api/feedback"),
    mineEmpty: await get("usr14", "/api/feedback"),
    mineLimit: await get("usr1", "/api/feedback?limit=1&offset=1"),
    mineLimit60: await get("usr1", "/api/feedback?limit=60"),
    mineBad: await get("usr1", "/api/feedback?limit=x&offset=-4"),
    all: await get("root", "/api/admin/feedback"),
    status: await get("root", "/api/admin/feedback?status=open&type=bug"),
    none: await get("root", "/api/admin/feedback?status=zzz"),
    page: await get("root", "/api/admin/feedback?limit=1&offset=2"),
    big: await get("root", "/api/admin/feedback?limit=500"),
  };
  const st = async (p, body) => sum(await call("PATCH", p, json(body), as("root")));
  out.status = {
    bad: await st(`/api/admin/feedback/${t1}/status`, "{"),
    invalid: await st(`/api/admin/feedback/${t1}/status`, { status: "done" }),
    missing: await st(`/api/admin/feedback/nope/status`, { status: "closed" }),
    ok: await st(`/api/admin/feedback/${t1}/status`, { status: "in_progress" }),
  };
  out.del = {
    other: await fb("usr2", undefined, `/api/feedback/${t1}`, "DELETE"),
    missing: await fb("usr1", undefined, "/api/feedback/nope", "DELETE"),
    ok: await fb("usr12", undefined, `/api/feedback/${t3}`, "DELETE"),
  };
  out.rows = q(`SELECT u.username, t.type, t.subject, t.status, t.updated_at > t.created_at FROM feedback_tickets t JOIN users u ON u.id=t.user_id ORDER BY t.subject`);
  out.replyRows = q(`SELECT count(*) FROM feedback_replies`);
  out.attRows = q(`SELECT count(*) FROM feedback_attachments`);
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(JSON.parse(anon(JSON.stringify(out))));
