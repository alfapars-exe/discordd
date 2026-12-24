// E-mail with a provider configured, against a fake Resend API on this
// machine (RESEND_BASE_URL): the password-reset and verification sends, a
// failing provider, the delivery queue worker (footer, unsubscribe link,
// idempotency key, retries), and the public unsubscribe page and form with
// the token the footer carried. Captured provider requests are part of the
// output, with tokens masked. Run once per server and diff.
// Usage: node contract/parity/email.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createServer } from "node:http";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// The fake provider: 200 with an id, a 500 for any address with "fail".
const seen = [];
const fake = createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    seen.push({ method: req.method, url: req.url, headers: { ...req.headers }, body });
    const fail = body.includes("fail");
    res.writeHead(fail ? 500 : 200, { "Content-Type": "application/json" });
    res.end(fail ? `{"statusCode":500,"name":"application_error","message":"boom"}` : `{"id":"re_${seen.length}"}`);
  });
});
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
Object.assign(process.env, {
  RESEND_API_KEY: " 're_test_key' ", RESEND_FROM: "noreply@hichat.test",
  RESEND_BASE_URL: `http://127.0.0.1:${fake.address().port}/`,
});

const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const mask = (s) => anon(String(s))
  .replace(/[0-9a-f]{64}/g, "HEX64")
  .replace(/token=[A-Za-z0-9_-]{43}/g, "token=UTOKEN")
  .replace(/value="[A-Za-z0-9_-]{43}"/g, 'value="UTOKEN"')
  .replace(/re_\d+/g, "re_N")
  .replace(/hichat-email\/[0-9a-f]+/g, "hichat-email/JOB");
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.retry, r.cache, r.type, r.json === null ? mask(r.text) : (r.json?.data === undefined ? null : r.json.data)];
const take = () => {
  const got = seen.splice(0).map((s) => ({
    method: s.method, url: s.url,
    headers: Object.fromEntries(["content-type", "accept", "user-agent", "authorization", "idempotency-key", "accept-encoding"]
      .map((k) => [k, s.headers[k] ? mask(s.headers[k]) : null])),
    body: mask(s.body),
  }));
  return got.sort((a, b) => (a.body < b.body ? -1 : 1));
};
const waitFor = async (n) => { for (let i = 0; i < 60 && seen.length < n; i++) await sleep(500); await sleep(500); };

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "erin", "failfrank"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET email='fail@x.io' WHERE username='dave'`);
  q(`UPDATE users SET email=NULL WHERE username='carol'`);
  take();

  // ForgotPassword: by e-mail, by username, unknown, no address, cooldown,
  // a failing provider; each answers the same 200.
  let ip = 0;
  const forgot = (identifier) => call("POST", "/api/auth/forgot-password", JSON.stringify({ identifier }),
    { "X-Forwarded-For": `192.0.2.${++ip}` });
  out.fpEmail = sum(await forgot(" alice@x.io "));
  out.fpUser = sum(await forgot("bob"));
  out.fpUnknown = sum(await forgot("nobody"));
  out.fpNoAddress = sum(await forgot("carol"));
  out.fpCooldown = sum(await forgot("alice"));
  out.fpFail = sum(await forgot("dave"));
  await waitFor(3);
  out.fpSent = take();
  out.fpTokens = q(`SELECT u.username, length(t.token_hash), t.expires_at > now() + interval '19 minutes', t.expires_at < now() + interval '21 minutes'
    FROM password_reset_tokens t JOIN users u ON u.id=t.user_id ORDER BY u.username`);

  // EmailVerification.Request through the provider.
  const rq = (u, generation = 0) => call("POST", "/api/users/me/email-verification",
    JSON.stringify({ expected_user_id: id(u), generation }), as(u));
  out.evOk = sum(await rq("erin"));
  out.evCooldown = sum(await rq("erin"));
  out.evFail = sum(await rq("failfrank"));
  await waitFor(2);
  out.evSent = take();
  out.evTokens = q(`SELECT u.username, t.email, t.generation, length(t.token_hash), t.expires_at - t.last_requested_at
    FROM account_email_tokens t JOIN users u ON u.id=t.user_id ORDER BY u.username`);
  const st = await call("GET", `/api/users/me/email-verification?expected_user_id=${id("erin")}`, undefined, as("erin"));
  if (st.json?.data?.retry_after > 0 && st.json.data.retry_after <= 60) st.json.data.retry_after = "1..60";
  out.evStatus = sum(st);

  // The delivery worker: queued jobs, delivered at the next start.
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username IN ('alice','bob','dave')`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"email_preferences":{"tips":false}}')`);
  q(`INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html) VALUES
     ('j1','${id("alice")}','announcements','k1','Hello <there>','<p>News & more</p>'),
     ('j2','${id("bob")}','tips','k2','Tip','<p>tip</p>'),
     ('j3','${id("dave")}','announcements','k3','Fails','<p>x</p>'),
     ('j4','${id("erin")}','announcements','k4','Unverified','<p>x</p>'),
     ('j5','${id("alice")}','announcements','k5','Expired','<p>x</p>')`);
  q(`UPDATE email_delivery_jobs SET expires_at=now() - interval '1 minute' WHERE id='j5'`);
  await h.restart();
  await waitFor(2);
  const delivered = take();
  out.delivered = delivered;
  out.jobs = q(`SELECT id,status,attempts,last_error,delivered_at IS NOT NULL,next_attempt_at > now() FROM email_delivery_jobs ORDER BY id`);
  out.attempts = q(`SELECT job_id,provider_key,length(payload)>0,provider_id,outcome FROM email_delivery_attempts ORDER BY job_id`);
  out.unsubTokens = q(`SELECT u.username, t.category, t.email_generation, length(t.token_hash), t.expires_at - t.issued_at, t.used_at IS NULL FROM email_unsubscribe_tokens t JOIN users u ON u.id=t.user_id ORDER BY u.username`);

  // The unsubscribe page and form with the footer's token.
  const real = q(`SELECT payload FROM email_delivery_attempts WHERE job_id='j1'`);
  const token = (real.match(/token=([A-Za-z0-9_-]{43})/) || [])[1] ?? "missing";
  out.hasToken = token !== "missing";
  const page = (qs, method = "GET", body, type) => call(method, `/api/email/unsubscribe${qs}`, body,
    type ? { "Content-Type": type, "X-Forwarded-For": "198.51.100.7" } : { "X-Forwarded-For": "198.51.100.7" });
  out.confirm = sum(await page(`?token=${token}`));
  out.confirmBad = sum(await page(`?token=short`));
  out.confirmNone = sum(await page(``));
  out.confirmHead = sum(await page(`?token=${token}`, "HEAD"));
  out.postWrongType = sum(await page(``, "POST", `token=${token}`, "application/json"));
  out.postBadForm = sum(await page(``, "POST", `token=%zz`, "application/x-www-form-urlencoded"));
  out.postBig = sum(await page(``, "POST", "token=" + "a".repeat(2000), "application/x-www-form-urlencoded"));
  out.post = sum(await page(``, "POST", `token=${token}`, "application/x-www-form-urlencoded"));
  out.postAgain = sum(await page(``, "POST", `token=${token}`, "application/x-www-form-urlencoded"));
  out.confirmUsed = sum(await page(`?token=${token}`));
  out.prefs = q(`SELECT data FROM user_preferences WHERE user_id='${id("alice")}'`);
  const limited = [];
  for (let i = 0; i < 14; i++) limited.push((await page(`?token=x`)).status);
  out.limited = limited;
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
fake.close();
h.done(out);
