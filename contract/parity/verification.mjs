// E-mail verification and WebSocket tickets on a fresh database, with no
// e-mail provider configured: the status document (verified, stale and
// missing addresses, the request cooldown), every refusal of a link request,
// links written behind the server's back (unknown, expired, stale generation,
// changed address, upper-case hex, reuse), the body rules of
// decodeVerificationBody, the per-IP verify limit, and ws-ticket issuing with
// its bot refusal and per-IP limit. Run once per server and diff.
// Usage: node contract/parity/verification.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.retry, r.cache, r.json === null ? r.text : (r.json?.data === undefined ? null : r.json.data)];
const sha = (s) => createHash("sha256").update(s).digest("hex");
const tok = (c) => c.repeat(64 / c.length);

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "erin", "gus"]);
  const id = (u) => users[u].id;
  // Changes to the auth user go in before its first request: Go caches it.
  q(`UPDATE users SET is_bot=1 WHERE username='gus'`);
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username='bob'`);
  q(`UPDATE users SET email=NULL WHERE username='carol'`);
  q(`UPDATE users SET email_verified_at=5 WHERE username='carol'`);

  // ---- status
  const st = (u, query) => call("GET", `/api/users/me/email-verification${query ?? `?expected_user_id=${id(u)}`}`, undefined, as(u));
  out.stNoQuery = sum(await st("alice", ""));
  out.stMismatch = sum(await st("alice", "?expected_user_id=nope"));
  out.stAlice = sum(await st("alice"));
  out.stFirstWins = sum(await st("alice", `?expected_user_id=${id("alice")}&expected_user_id=x`));
  out.stSecond = sum(await st("alice", `?expected_user_id=x&expected_user_id=${id("alice")}`));
  out.stBadEscape = sum(await st("alice", `?expected_user_id=%zz&expected_user_id=${id("alice")}`));
  out.stSemicolon = sum(await st("alice", `?a=1;b=2&expected_user_id=${id("alice")}`));
  out.stVerified = sum(await st("bob"));
  out.stNoEmail = sum(await st("carol"));
  out.stBot = sum(await st("gus"));
  out.stAnon = sum(await call("GET", `/api/users/me/email-verification?expected_user_id=x`));
  q(`INSERT INTO account_email_tokens(user_id,email,generation,token_hash,expires_at,last_requested_at)
     VALUES ('${id("erin")}','erin@x.io',0,'cooling',0,extract(epoch from now())::bigint + 1000)`);
  const cooling = await st("erin");
  out.stCooldown = [cooling.status, cooling.json?.data?.retry_after > 1000 && cooling.json?.data?.retry_after <= 1060];
  q(`UPDATE account_email_tokens SET last_requested_at = extract(epoch from now())::bigint - 61 WHERE user_id='${id("erin")}'`);
  out.stCooledDown = sum(await st("erin"));

  // ---- link requests
  const rq = (body, u = "alice") => call("POST", "/api/users/me/email-verification", typeof body === "string" ? body : JSON.stringify(body), as(u));
  const good = { expected_user_id: id("alice"), generation: 0 };
  out.rqEmpty = sum(await rq(""));
  out.rqSyntax = sum(await rq("{"));
  out.rqTrailing = sum(await rq(JSON.stringify(good) + " {}"));
  out.rqTooBig = sum(await rq(JSON.stringify(good) + " ".repeat(4097)));
  out.rqMismatch = sum(await rq({ ...good, expected_user_id: "nope" }));
  out.rqNoGeneration = sum(await rq({ expected_user_id: id("alice") }));
  out.rqNullGeneration = sum(await rq({ ...good, generation: null }));
  out.rqNegative = sum(await rq({ ...good, generation: -1 }));
  out.rqFloat = sum(await rq(`{"expected_user_id":"${id("alice")}","generation":0.0}`));
  out.rqStringGeneration = sum(await rq({ ...good, generation: "0" }));
  out.rqTypeAndMismatch = sum(await rq({ expected_user_id: 5, generation: 0 }));
  out.rqFolded = sum(await rq(`{"EXPECTED_USER_ID":"${id("alice")}","Generation":0}`));
  out.rqGood = sum(await rq(good));
  out.rqStale = sum(await rq({ ...good, generation: 9 }));
  out.rqVerified = sum(await rq({ expected_user_id: id("bob"), generation: 0 }, "bob"));
  out.rqBot = sum(await rq({ expected_user_id: id("gus"), generation: 0 }, "gus"));

  // ---- links (10 attempts per IP per 5 minutes)
  const vf = (body) => call("POST", "/api/auth/verify-email", typeof body === "string" ? body : JSON.stringify(body));
  const now = "extract(epoch from now())::bigint";
  const link = (u, token, { generation = 0, email = `${u}@x.io`, expires = `${now} + 1200` } = {}) =>
    q(`INSERT INTO account_email_tokens(user_id,email,generation,token_hash,expires_at,last_requested_at)
       VALUES ('${id(u)}','${email}',${generation},'${sha(token)}',${expires},${now})
       ON CONFLICT(user_id) DO UPDATE SET email=excluded.email,generation=excluded.generation,token_hash=excluded.token_hash,expires_at=excluded.expires_at`);
  out.vfEmpty = sum(await vf(""));
  out.vfShort = sum(await vf({ token: "abc" }));
  out.vfNotHex = sum(await vf({ token: tok("zz") }));
  out.vfUnknown = sum(await vf({ token: tok("ab") }));
  link("alice", tok("0f"), { expires: `${now} - 1` });
  out.vfExpired = sum(await vf({ token: tok("0f") }));
  link("alice", tok("1e"), { generation: 4 });
  out.vfStaleGeneration = sum(await vf({ token: tok("1e") }));
  link("alice", tok("2d"), { email: "old@x.io" });
  out.vfChangedEmail = sum(await vf({ token: tok("2d") }));
  link("dave", tok("3C"));
  out.vfUpper = sum(await vf({ token: tok("3C") }));
  out.vfReuse = sum(await vf({ token: tok("3C") }));
  out.vfTenth = sum(await vf({ token: tok("4b") }));
  out.vfLimited = sum(await vf({ token: tok("4b") }));
  const dave = await st("dave");
  const at = dave.json?.data?.verified_at;
  out.daveStatus = [sum(dave).slice(0, 6), { ...dave.json?.data, verified_at: typeof at === "number" && Math.abs(at - Date.now() / 1000) < 120 ? "now" : at }];
  out.rqAfterVerify = sum(await rq({ expected_user_id: id("dave"), generation: 0 }, "dave"));
  out.tokens = q(`SELECT u.username, t.email, t.generation, t.token_hash = '${sha(tok("3C"))}' FROM account_email_tokens t JOIN users u ON u.id = t.user_id ORDER BY u.username`);
  out.users = q(`SELECT username, email, email_generation, email_verified_at IS NOT NULL FROM users ORDER BY username`);

  // ---- ws tickets (30 per IP per minute)
  const wt = (u) => call("POST", "/api/auth/ws-ticket", "", u ? as(u) : {});
  const ticket = await wt("alice");
  out.wtAlice = [ticket.status, /^[0-9a-f]{64}$/.test(ticket.json?.data?.ticket ?? ""), Object.keys(ticket.json ?? {}), ticket.cache];
  out.wtDistinct = (await wt("alice")).json?.data?.ticket !== ticket.json?.data?.ticket;
  out.wtBot = sum(await wt("gus"));
  out.wtAnon = sum(await wt());
  const statuses = [];
  for (let i = 0; i < 27; i++) statuses.push((await wt("bob")).status);
  out.wtStatuses = statuses.join(",");
  const limited = await wt("alice");
  out.wtLimited = [limited.status, (limited.json?.error ?? "").replace(/\d+/g, "N"), limited.json?.code ?? null, Number(limited.retry) > 0 && Number(limited.retry) <= 60];
  out.wtLimitedBot = sum(await wt("gus")).slice(0, 3);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
