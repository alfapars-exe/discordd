// E-mail verification with an e-mail provider configured: the link-request
// refusals that only a configured provider reaches (stale generation, an
// address already verified, no address, the cooldown, a bot) and the status
// with delivery_available. No request here passes every refusal, so neither
// server stores a link or calls the provider; the run also checks that no
// e-mail job was queued. Run once per server and diff.
// Usage: node contract/parity/verification-provider.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs),
// and RESEND_API_KEY / RESEND_FROM set to dummy values, with HTTPS_PROXY at
// a closed local port so any stray provider call fails on this machine.
import { open } from "./harness.mjs";

if (!process.env.RESEND_API_KEY || !process.env.RESEND_FROM || !process.env.HTTPS_PROXY) {
  throw new Error("set dummy RESEND_API_KEY and RESEND_FROM, and HTTPS_PROXY to a closed local port");
}
const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.retry, r.cache, r.json === null ? r.text : (r.json?.data === undefined ? null : r.json.data)];

const out = {};
try {
  await h.register(["alice", "bob", "carol", "erin", "gus"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_bot=1 WHERE username='gus'`);
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username='bob'`);
  q(`UPDATE users SET email=NULL WHERE username='carol'`);
  q(`INSERT INTO account_email_tokens(user_id,email,generation,token_hash,expires_at,last_requested_at)
     VALUES ('${id("erin")}','erin@x.io',0,'cooling',0,extract(epoch from now())::bigint)`);

  const st = (u) => call("GET", `/api/users/me/email-verification?expected_user_id=${id(u)}`, undefined, as(u));
  const rq = (u, generation, body) => call("POST", "/api/users/me/email-verification",
    body ?? JSON.stringify({ expected_user_id: id(u), generation }), as(u));

  out.stAlice = sum(await st("alice"));
  out.stCarol = sum(await st("carol"));
  const erin = await st("erin");
  out.stErin = [erin.status, erin.json?.data?.delivery_available, erin.json?.data?.retry_after > 0 && erin.json?.data?.retry_after <= 61];
  out.rqStale = sum(await rq("alice", 9));
  out.rqStaleMismatch = sum(await rq("alice", 0, JSON.stringify({ expected_user_id: "x", generation: 9 })));
  out.rqBadBody = sum(await rq("alice", 0, "[]"));
  out.rqVerified = sum(await rq("bob", 0));
  out.rqVerifiedStale = sum(await rq("bob", 1));
  out.rqNoEmail = sum(await rq("carol", 1));
  out.rqNoEmailStale = sum(await rq("carol", 0));
  out.rqCooldown = sum(await rq("erin", 0));
  out.rqCooldownStale = sum(await rq("erin", 3));
  out.rqBot = sum(await rq("gus", 0));
  out.jobs = q(`SELECT count(*) FROM email_delivery_jobs`);
  out.tokens = q(`SELECT u.username, t.token_hash FROM account_email_tokens t JOIN users u ON u.id = t.user_id ORDER BY u.username`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
