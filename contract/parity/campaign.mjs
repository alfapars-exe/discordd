// The platform admin's e-mail campaigns on a fresh database, with a fake
// Resend API on this machine: the strict draft body (size, unknown keys,
// trailing data), every validation rule, the preview's rendered body and
// audience (verified, opted-in, not disabled, not bots, the 10000 cap),
// publishing (the frozen audience, the queued jobs, idempotent repeats,
// expired drafts) and the jobs the delivery worker then sends. Run once per
// server and diff.
// Usage: node contract/parity/campaign.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createServer } from "node:http";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const seen = [];
const fake = createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    seen.push(body);
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(`{"id":"re_${seen.length}"}`);
  });
});
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
Object.assign(process.env, {
  RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test",
  RESEND_BASE_URL: `http://127.0.0.1:${fake.address().port}/`,
});

const h = await open(exe, port);
const { q, call, anon, as } = h;
const ids = new Map();
const maskId = (s) => s.replace(/ec_[0-9a-f]{32}/g, (m) => { if (!ids.has(m)) ids.set(m, `ec_${ids.size}`); return ids.get(m); });
const live = (s) => s.replace(/"(created_at|published_at)":"[^"]+"/g, '"$1":"<live>"').replace(/"expires_at":"20[0-8][^"]*"/g, '"expires_at":"<live>"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? "<no data>" : JSON.parse(live(maskId(anon(JSON.stringify(r.json.data)))))), r.text.endsWith("\n")];
const iso = (ms) => new Date(Date.now() + ms).toISOString();
const H = 3600e3, D = 24 * H;

const out = {};
try {
  await h.register(["root", "alice", "bob", "carol", "dave", "erin", "bot", "frank"]);
  const id = (u) => h.users[u].id;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username IN ('alice','bob','carol','dave','erin','bot')`);
  q(`UPDATE users SET is_bot=1 WHERE username='bot'`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"email_preferences":{"tips":false}}'),
     ('${id("carol")}','{"email_preferences":{"marketingUnsubscribed":true}}'), ('${id("dave")}','not json'),
     ('${id("erin")}','{"email_preferences":{"recommendations":true},"privacy":{}}')`);
  q(`INSERT INTO account_lifecycle(user_id,disabled_at) VALUES ('${id("alice")}',NULL)`);

  const post = (body, u = "root", headers = {}) => call("POST", "/api/admin/email-campaigns", typeof body === "string" ? body : JSON.stringify(body), { ...as(u), ...headers });
  const good = (extra = {}) => ({ category: "tips", subject: "Hello <you> & co", body: "Line 1 <b>\r\nLine 'two' \"q\"\n\tthree", expires_at: iso(2 * D), ...extra });
  const cases = {
    notAdmin: [good(), "alice"],
    empty: [""], nul: ["null"], arr: ["[]"], syntax: ["{"],
    unknown: [{ ...good(), x: 1 }], trailing: [`${JSON.stringify(good())} {}`], trailingSpace: [`${JSON.stringify(good())}  \n`],
    typeSubject: [{ ...good(), subject: 5 }], folded: [{ Category: "tips", SUBJECT: "s", Body: "b", Expires_At: iso(2 * D) }],
    category: [good({ category: "news" })], categoryCase: [good({ category: "Tips" })],
    subjectEmpty: [good({ subject: "" })], subjectSpace: [good({ subject: " s" })], subjectNbsp: [good({ subject: "s\u00a0" })],
    subjectTab: [good({ subject: "a\tb" })], subjectNl: [good({ subject: "a\nb" })], subjectZw: [good({ subject: "a\u200bb" })],
    subject120: [good({ subject: "é".repeat(120) })], subject121: [good({ subject: "x".repeat(121) })],
    bodyEmpty: [good({ body: "" })], bodyTrail: [good({ body: "b\n" })], bodyDel: [good({ body: "a\u007fb" })], bodyNul: [good({ body: "a\u0000b" })],
    body10000: [good({ body: "ş".repeat(10000) })], body10001: [good({ body: "x".repeat(10001) })],
    expiresBad: [good({ expires_at: "tomorrow" })], expiresSoon: [good({ expires_at: iso(30 * 60e3) })],
    expiresLate: [good({ expires_at: iso(31 * D) })], expiresOffset: [good({ expires_at: new Date(Date.now() + 3 * D).toISOString().replace("Z", "+00:00") })],
    expiresNoZone: [good({ expires_at: iso(2 * D).replace("Z", "") })],
    expiresNanos: [good({ expires_at: iso(2 * D).replace(/\.\d{3}Z$/, ".123456789Z") })],
    expiresLower: [good({ expires_at: iso(2 * D).replace("T", "t") })],
  };
  for (const [name, [body, u]] of Object.entries(cases)) out[`create_${name}`] = sum(await post(body, u));
  out.createLengthHeader = await fetch(`http://127.0.0.1:${port}/api/admin/email-campaigns`, { method: "POST", headers: { ...as("root"), "Content-Length": String(200 << 10) }, body: "x".repeat(200 << 10) }).then(async (r) => [r.status, await r.text()]).catch((e) => String(e.cause?.code ?? e));
  const chunked = async (text) => {
    const stream = new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode(text)); c.close(); } });
    const r = await fetch(`http://127.0.0.1:${port}/api/admin/email-campaigns`, { method: "POST", headers: as("root"), body: stream, duplex: "half" });
    return [r.status, anon(await r.text())];
  };
  out.chunkedBig = await chunked(JSON.stringify(good({ body: "x".repeat(140 << 10) })));
  out.chunkedTrailBig = await chunked(JSON.stringify(good()) + " ".repeat(140 << 10) + "x");
  out.chunkedSyntaxBig = await chunked("{]" + " ".repeat(140 << 10));

  const created = (await post(good())).json?.data;
  const cid = created?.id;
  out.createdShape = created ? { ...created, id: /^ec_[0-9a-f]{32}$/.test(created.id), created_by: anon(created.created_by), created_at: "<live>", expires_at: created.expires_at.length > 10 } : null;
  out.row = anon(q(`SELECT category, subject, body_text, status, created_by, published_by IS NULL, published_at IS NULL, recipient_count FROM email_campaigns WHERE id='${cid}'`));
  const nanos = (await post(good({ expires_at: iso(2 * D).replace(/\.\d{3}Z$/, ".123456789Z") }))).json?.data;
  out.nanosCreate = nanos ? nanos.expires_at.slice(19) : null;
  // Past the 30 days in DB is fine: preview reads the stored (rounded) time.
  const pv = (cid, u = "root") => call("GET", `/api/admin/email-campaigns/${cid}`, undefined, as(u));
  const pub = (cid, u = "root") => call("POST", `/api/admin/email-campaigns/${cid}/publish`, "", as(u));
  out.previewNanos = nanos ? (await pv(nanos.id)).json?.data?.campaign?.expires_at?.slice(19) : null;
  out.preview = sum(await pv(cid));
  out.previewUpper = sum(await pv(cid.toUpperCase().replace("EC_", "ec_")));
  out.previewBadIds = [];
  for (const bad of ["x", "ec_123", `${cid}0`, `EC_${cid.slice(3)}`, `ec_${"g".repeat(32)}`]) out.previewBadIds.push(sum(await pv(bad)));
  out.previewMissing = sum(await pv(`ec_${"0".repeat(32)}`));
  out.previewNotAdmin = sum(await pv(cid, "alice"));
  for (const cat of ["announcements", "recommendations"]) {
    const c = (await post(good({ category: cat }))).json?.data;
    out[`preview_${cat}`] = sum(await pv(c.id));
  }

  out.publishNotAdmin = sum(await pub(cid, "alice"));
  out.publishBad = sum(await pub("ec_nope"));
  out.publishMissing = sum(await pub(`ec_${"1".repeat(32)}`));
  out.publish = sum(await pub(cid));
  out.publishedRow = anon(q(`SELECT status, published_by, published_at IS NOT NULL, recipient_count FROM email_campaigns WHERE id='${cid}'`));
  out.jobs = anon(q(`SELECT user_id, category, dedupe_key LIKE 'campaign:ec_%', subject, body_html, expires_at = (SELECT expires_at FROM email_campaigns WHERE id='${cid}'), status, length(id) FROM email_delivery_jobs ORDER BY (SELECT username FROM users WHERE id=user_id)`));
  // Audience changes after publishing do not change the published campaign.
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username='frank'`);
  out.publishAgain = sum(await pub(cid));
  out.previewPublished = sum(await pv(cid));
  out.jobsAgain = q(`SELECT count(*) FROM email_delivery_jobs`);

  const exp = (await post(good())).json?.data;
  q(`ALTER TABLE email_campaigns DISABLE TRIGGER USER`);
  q(`UPDATE email_campaigns SET expires_at = now() - interval '1 minute' WHERE id='${exp.id}'`);
  q(`ALTER TABLE email_campaigns ENABLE TRIGGER USER`);
  out.publishExpired = sum(await pub(exp.id));
  out.previewExpired = sum(await pv(exp.id));

  // The 10000 cap.
  const big = (await post(good({ category: "announcements" }))).json?.data;
  q(`INSERT INTO users(id,username,password_hash,email,email_verified_at) SELECT 'bulk' || lpad(g::text, 6, '0'), 'bulk' || g, 'x', 'bulk' || g || '@x.io', 1 FROM generate_series(1, 9996) g`);
  out.previewAtCap = sum(await pv(big.id));
  q(`INSERT INTO users(id,username,password_hash,email,email_verified_at) VALUES ('zzbulk','zzbulk','x','zz@x.io',1)`);
  out.previewOverCap = sum(await pv(big.id));
  out.publishOverCap = sum(await pub(big.id));
  q(`DELETE FROM users WHERE id LIKE 'bulk%' OR id='zzbulk'`);

  // The worker sends the published campaign's jobs.
  seen.splice(0);
  await h.restart();
  for (let i = 0; i < 40 && seen.length < 3; i++) await sleep(500);
  await sleep(1000);
  out.sent = seen.splice(0).map((b) => JSON.parse(anon(b).replace(/token=[A-Za-z0-9_-]+/g, "token=T"))).map((j) => ({ to: j.to, subject: j.subject, html: j.html.slice(0, 200) })).sort((a, b) => (a.to < b.to ? -1 : 1));
  out.jobStatus = anon(q(`SELECT user_id, status, attempts FROM email_delivery_jobs ORDER BY (SELECT username FROM users WHERE id=user_id)`));
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
