// Owner-managed bot accounts on a fresh database: creating a bot (the
// strict body, the username rules, the token that then authenticates),
// listing them (game applications marked), revoking every token, and the
// ownership transfer requests (create, list, decline, accept with a fresh
// token, expiry, bots refused), and logout-all sent with a bot token. Run
// once per server and diff.
// Usage: node contract/parity/bots.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const ids = new Map();
const maskTokens = (s) => s.replace(/hb_[A-Za-z0-9_-]{43}/g, "hb_TOKEN").replace(/"(id|application_id)":"([0-9a-f]{16,32})"/g, (m, k, v) => {
  if (!ids.has(v)) ids.set(v, `X${ids.size}`);
  return `"${k}":"${ids.get(v)}"`;
});
const live = (s) => s.replace(/"(created_at|expires_at|last_seen_at)":"20[^"]+"/g, '"$1":"<live>"');
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? "<no data>" : JSON.parse(live(maskTokens(anon(JSON.stringify(r.json.data)))))), r.text.endsWith("\n")];
const bearer = (t) => ({ Authorization: `Bearer ${t}` });

const out = {};
try {
  await h.register(["alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  const mk = (body, u = "alice") => call("POST", "/api/bots", typeof body === "string" ? body : JSON.stringify(body), as(u));
  for (const [name, body] of Object.entries({
    empty: "", nul: "null", arr: "[]", unknown: { username: "botx", x: 1 }, trailing: '{"username":"botx"} {}',
    big: { username: "botx", display_name: "d".repeat(9000) }, typed: { username: 5 },
    short: { username: "ab" }, long: { username: "b".repeat(33) }, chars: { username: "bad-name" },
    nameLong: { username: "botx", display_name: "n".repeat(33) }, nameCtl: { username: "botx", display_name: "a\u202eb" },
  })) out[`create_${name}`] = sum(await mk(body));
  const first = await mk({ username: "  helper_bot ", display_name: " Helper <1> " });
  out.create = sum(first);
  const token = first.json?.data?.token;
  out.duplicate = sum(await mk({ username: "HELPER_BOT" }));
  out.taken = sum(await mk({ username: "bob" }));
  const second = await mk({ username: "game_bot", display_name: "" });
  const gameId = second.json?.data?.bot?.id;
  q(`INSERT INTO application_game_identities(bot_user_id) VALUES ('${gameId}')`);
  out.botRows = anon(q(`SELECT username, display_name, password_hash, status, language, is_bot, owner_user_id FROM users WHERE is_bot=1 ORDER BY username`));
  out.tokenRows = q(`SELECT b.username, length(t.id), t.name IS NULL, t.revoked_at IS NULL FROM bot_tokens t JOIN users b ON b.id=t.bot_user_id ORDER BY b.username`);
  out.me = sum(await call("GET", "/api/users/me", undefined, bearer(token)));
  out.botCreates = sum(await call("POST", "/api/bots", JSON.stringify({ username: "child" }), bearer(token)));
  out.list = sum(await call("GET", "/api/bots", undefined, as("alice")));
  out.listEmpty = sum(await call("GET", "/api/bots", undefined, as("carol")));
  out.listAsBot = sum(await call("GET", "/api/bots", undefined, bearer(token)));

  // logout-all with a bot token: the request has no bound session, so the
  // body is never read (a malformed one is not a 400) and LogoutAllDevices
  // runs: token_version raised, the bot offline with last_seen_at stamped,
  // both cookies cleared, and the bot token itself still valid.
  const botId = first.json?.data?.bot?.id;
  q(`UPDATE users SET status='online', last_seen_at=NULL WHERE id='${botId}'`);
  q(`INSERT INTO sessions(id,user_id,refresh_token,expires_at) VALUES ('botsess','${botId}','bot-refresh-token',now() + interval '1 day')`);
  const versionBefore = q(`SELECT token_version FROM users WHERE id='${botId}'`);
  const la = await fetch(`http://127.0.0.1:${port}/api/auth/logout-all`, { method: "POST", headers: { ...bearer(token), "Content-Type": "application/json" }, body: "{" });
  out.botLogoutAll = [la.status, la.headers.get("content-type"), await la.text(), la.headers.getSetCookie()];
  out.botLogoutAllRow = q(`SELECT status, last_seen_at IS NOT NULL, token_version - ${versionBefore}, (SELECT count(*) FROM sessions WHERE user_id=u.id) FROM users u WHERE id='${botId}'`);
  out.botAfterLogoutAll = sum(await call("GET", "/api/users/me", undefined, bearer(token)));
  const la2 = await fetch(`http://127.0.0.1:${port}/api/auth/logout-all`, { method: "POST", headers: bearer(token) });
  out.botLogoutAllAgain = [la2.status, await la2.text(), la2.headers.getSetCookie().length, q(`SELECT token_version - ${versionBefore} FROM users WHERE id='${botId}'`)];

  // Transfers.
  const req = (bot, body, u = "alice") => call("POST", `/api/bots/${bot}/transfer-requests`, typeof body === "string" ? body : JSON.stringify(body), as(u));
  out.reqBot = sum(await call("POST", `/api/bots/${botId}/transfer-requests`, JSON.stringify({ recipient_username: "bob" }), bearer(token)));
  for (const [name, [bot, body, u]] of Object.entries({
    empty: [botId, ""], unknown: [botId, { recipient_username: "bob", x: 1 }], blank: [botId, { recipient_username: "  " }],
    self: [botId, { recipient_username: "alice" }], missingUser: [botId, { recipient_username: "nobody" }],
    toBot: [botId, { recipient_username: "game_bot" }], notOwner: [botId, { recipient_username: "carol" }, "bob"],
    missingBot: ["nobot", { recipient_username: "bob" }],
  })) out[`req_${name}`] = sum(await req(bot, body, u));
  const r1 = await req(botId, { recipient_username: " BOB " });
  out.req = sum(r1);
  out.reqAgain = sum(await req(botId, { recipient_username: "bob" }));
  out.reqRows = anon(q(`SELECT from_user_id, to_user_id, expires_at > now() + interval '6 days' FROM application_transfer_requests ORDER BY created_at`));
  out.incomingBob = sum(await call("GET", "/api/application-transfer-requests", undefined, as("bob")));
  out.incomingCarol = sum(await call("GET", "/api/application-transfer-requests", undefined, as("carol")));
  out.incomingBot = sum(await call("GET", "/api/application-transfer-requests", undefined, bearer(token)));
  const resolve = (rid, body, u = "bob") => call("POST", `/api/application-transfer-requests/${rid}/resolve`, typeof body === "string" ? body : JSON.stringify(body), as(u));
  const rid = r1.json?.data?.id;
  out.resolveBadBody = sum(await resolve(rid, '{"accept":"yes"}'));
  out.resolveUnknown = sum(await resolve(rid, '{"accept":true,"x":1}'));
  out.resolveWrongUser = sum(await resolve(rid, { accept: true }, "carol"));
  out.resolveMissing = sum(await resolve("nope", { accept: false }));
  out.decline = sum(await resolve(rid, { accept: false }));
  out.declineAgain = sum(await resolve(rid, { accept: false }));
  const r2 = await req(botId, { recipient_username: "bob" });
  const r3 = await req(gameId, { recipient_username: "bob" });
  q(`UPDATE application_transfer_requests SET expires_at = now() - interval '1 minute' WHERE id='${r3.json?.data?.id}'`);
  out.expired = sum(await resolve(r3.json?.data?.id, { accept: true }));
  out.incomingAfterExpiry = sum(await call("GET", "/api/application-transfer-requests", undefined, as("bob")));
  const acc = await resolve(r2.json?.data?.id, { accept: true });
  out.accept = sum(acc);
  out.oldToken = sum(await call("GET", "/api/users/me", undefined, bearer(token)));
  out.newToken = sum(await call("GET", "/api/users/me", undefined, bearer(acc.json?.data?.token)));
  out.afterAccept = anon(q(`SELECT b.username, b.owner_user_id, (SELECT count(*) FROM bot_tokens t WHERE t.bot_user_id=b.id AND t.revoked_at IS NULL), (SELECT string_agg(COALESCE(name,'-'), ',' ORDER BY created_at) FROM bot_tokens t WHERE t.bot_user_id=b.id) FROM users b WHERE b.is_bot=1 ORDER BY b.username`));
  out.requestsLeft = q(`SELECT count(*) FROM application_transfer_requests`);
  out.listBob = sum(await call("GET", "/api/bots", undefined, as("bob")));

  // Revoke.
  out.revokeAsBot = sum(await call("POST", `/api/bots/${gameId}/revoke`, "", bearer(acc.json?.data?.token)));
  out.revokeNotOwner = sum(await call("POST", `/api/bots/${botId}/revoke`, "", as("alice")));
  out.revokeMissing = sum(await call("POST", `/api/bots/nobot/revoke`, "", as("bob")));
  out.revoke = sum(await call("POST", `/api/bots/${botId}/revoke`, "", as("bob")));
  out.revokedToken = sum(await call("GET", "/api/users/me", undefined, bearer(acc.json?.data?.token)));
  out.revokeAgain = sum(await call("POST", `/api/bots/${botId}/revoke`, "", as("bob")));
  out.tokenRowsAfter = q(`SELECT b.username, count(*) FILTER (WHERE t.revoked_at IS NULL) FROM bot_tokens t JOIN users b ON b.id=t.bot_user_id GROUP BY b.username ORDER BY b.username`);
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
