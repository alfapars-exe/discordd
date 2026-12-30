// Game application identities and messaging grants on a fresh database:
// registering a bot as a game application (the empty-or-{} body, owner
// only), and a user's grant to it (create at revision 0, optimistic
// revisions and their conflicts, revoke and re-enable, the strict body,
// bots refused, banned and deleted bots), listed per user.
// Usage: node contract/parity/game-grants.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const maskTimes = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`);
const norm = (v) => (v === undefined ? "<no data>" : JSON.parse(maskTimes(anon(JSON.stringify(v)))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : norm(r.json?.data)];
const bearer = (t) => ({ Authorization: `Bearer ${t}` });
const body = (b) => (typeof b === "string" ? b : JSON.stringify(b));

const out = {};
try {
  await h.register(["alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  const mkBot = async (u, username, display_name = "") => (await call("POST", "/api/bots", JSON.stringify({ username, display_name }), as(u))).json?.data;
  const game = await mkBot("alice", "game_bot", "Game <&> Bot");
  const plain = await mkBot("alice", "plain_bot");
  const bobs = await mkBot("bob", "bobs_game");
  const G = game.bot.id, P = plain.bot.id, BG = bobs.bot.id;
  h.label(G); h.label(P); h.label(BG);

  const reg = (bot, b = "", hdr = as("alice")) => call("POST", `/api/bots/${bot}/game-identity`, body(b), hdr);
  out.regAsBot = sum(await reg(G, "", bearer(game.token)));
  for (const [name, b] of Object.entries({
    obj: "{}", nul: "null", unknown: { x: 1 }, arr: "[]", str: '"x"', trailing: "{} {}", trailingSpace: "{} \n",
    spaces: " ".repeat(1000), bigSpaces: " ".repeat(1100), bigObj: `{${" ".repeat(1100)}}`, bad: "{",
  })) out[`reg_${name}`] = sum(await reg(G, b));
  out.regNotOwner = sum(await reg(G, "", as("bob")));
  out.regMissing = sum(await reg("nobot"));
  out.regHuman = sum(await reg(id("bob")));
  out.reg = sum(await reg(G));
  out.regAgain = sum(await reg(G, "{}"));
  out.regBob = sum(await reg(BG, "", as("bob")));
  out.identities = anon(q(`SELECT bot_user_id FROM application_game_identities ORDER BY bot_user_id`)).split("\n").sort();
  out.botsList = sum(await call("GET", "/api/bots", undefined, as("alice")));

  const list = (u, hdr = as(u)) => call("GET", "/api/application-game-grants", undefined, hdr);
  out.listEmpty = sum(await list("bob"));
  out.listAsBot = sum(await list("", bearer(game.token)));

  const put = (bot, b, u = "bob", hdr = as(u)) => call("PUT", `/api/application-game-grants/${bot}`, body(b), hdr);
  const del = (bot, b, u = "bob", hdr = as(u)) => call("DELETE", `/api/application-game-grants/${bot}`, body(b), hdr);
  out.putAsBot = sum(await put(G, { expected_revision: 0, messaging_enabled: true }, "", bearer(plain.token)));
  for (const [name, b] of Object.entries({
    empty: "", nul: "null", obj: {}, noEnabled: { expected_revision: 0 }, nullRev: { expected_revision: null, messaging_enabled: true },
    negative: { expected_revision: -1, messaging_enabled: true }, strRev: { expected_revision: "0", messaging_enabled: true },
    frac: '{"expected_revision":1.5,"messaging_enabled":true}', unknown: { expected_revision: 0, messaging_enabled: true, x: 1 },
    strBool: { expected_revision: 0, messaging_enabled: "yes" }, big: { expected_revision: 0, messaging_enabled: true, p: "x".repeat(2100) },
    trailing: '{"expected_revision":0,"messaging_enabled":true} 1',
  })) out[`put_${name}`] = sum(await put(G, b));
  out.putNoIdentity = sum(await put(P, { expected_revision: 0, messaging_enabled: true }));
  out.putMissing = sum(await put("nobot", { expected_revision: 0, messaging_enabled: true }));
  out.put = sum(await put(G, { Expected_Revision: 0, messaging_enabled: true }));
  out.putAgainZero = sum(await put(G, { expected_revision: 0, messaging_enabled: false }));
  out.putStale = sum(await put(G, { expected_revision: 5, messaging_enabled: false }));
  out.putNext = sum(await put(G, { expected_revision: 1, messaging_enabled: false }));
  out.revokeZero = sum(await del(G, { expected_revision: 0 }));
  out.revokeWithEnabled = sum(await del(G, { expected_revision: 2, messaging_enabled: false }));
  out.revokeNoBody = sum(await del(G, ""));
  out.revokeStale = sum(await del(G, { expected_revision: 1 }));
  out.revoke = sum(await del(G, { expected_revision: 2 }));
  out.revokeAgain = sum(await del(G, { expected_revision: 3 }));
  out.reenable = sum(await put(G, { expected_revision: 4, messaging_enabled: true }));
  out.aliceOwnGrant = sum(await put(G, { expected_revision: 0, messaging_enabled: true }, "alice"));
  out.carolGrantBob = sum(await put(BG, { expected_revision: 0, messaging_enabled: false }, "carol"));
  out.bobGrantBob = sum(await put(BG, { expected_revision: 0, messaging_enabled: true }));
  q(`UPDATE users SET is_platform_banned=1 WHERE id='${G}'`);
  out.putBanned = sum(await put(G, { expected_revision: 5, messaging_enabled: false }));
  out.listWithBanned = sum(await list("bob"));
  q(`UPDATE users SET is_platform_banned=0 WHERE id='${G}'`);
  out.listBob = sum(await list("bob"));
  out.listAlice = sum(await list("alice"));
  out.grantRows = anon(q(`SELECT user_id, bot_user_id, messaging_enabled, revision, revoked_at IS NULL, authorized_at <= updated_at FROM application_game_grants ORDER BY user_id, bot_user_id`)).split("\n").sort();
  q(`UPDATE users SET deleted_at=1 WHERE id='${BG}'`);
  out.listCarolDeleted = sum(await list("carol"));
  out.putDeleted = sum(await put(BG, { expected_revision: 1, messaging_enabled: true }, "carol"));
  out.badReg = sum(await reg("%FF"));
  out.badPut = sum(await put("ab%C3", { expected_revision: 0, messaging_enabled: true }));
  out.badRevoke = sum(await del("%FF", { expected_revision: 1 }));
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
