// WebSocket game activity and game join on a fresh database: what each
// viewer receives when a user reports a game (self, accepted friends in the
// global context, fellow members per server with the join-time audience
// snapshot), the live-transition flag, renames, renewals that send nothing,
// invalid payloads, a second tab's newer game and the fallback when it
// closes, the snapshot a new connection gets, and every privacy revocation
// (sharing turned off, a server override, invisibility, a block, an
// unfriend, a kick, a server delete); then game_join_offer answers
// (invalid, stale, accepted, withdrawn, a replayed revision), the
// /api/game-join targets, mint and consume end to end (wrong revision,
// another session, a re-consume, a non-friend, the voice context without
// voice, an expired ticket), an offer retired by a newer tab, and a lease
// that lapses without renewal.
// Revisions are per target and Go hands them out in map order, so each
// client's revisions are checked to increase per user and then masked.
// Usage: node contract/parity/game.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const G1 = "11111111-1111-4111-8111-111111111111";
const G2 = "22222222-2222-4222-8222-222222222222";
const R1 = "33333333-3333-4333-8333-333333333333";
const LOBBY = "109212290963734529", INVITER = "76561197960265729";
const recipe = { adapter: "cs2-steam", lobbyId: LOBBY, inviterId: INVITER };

const out = { order: [] };
// Revisions: increasing per client and target user, then masked.
const seen = new Map();
const checkRevisions = (name, frames) => {
  for (const f of frames) {
    if (f.op !== "game_activity_update") continue;
    const key = `${name}/${f.d.user_id}`;
    const last = seen.get(key) ?? 0;
    if (!(f.d.revision > last)) out.order.push(`${anon(key)}: ${f.d.revision} after ${last}`);
    seen.set(key, f.d.revision);
  }
};
const ws = wsClients(h, port, { fix: (f) => {
  if (f.op === "game_activity_update" && typeof f.d?.revision === "number") f.d.revision = "R";
  return f;
} });
const clients = {};
const openAs = async (name, user = name) => {
  const c = await ws.open(user);
  const take = c.take;
  c.take = () => { const fs = take(); checkRevisions(name, fs); return fs; };
  clients[name] = c;
  return c;
};
const step = async (wait = 900) => ws.step(clients, wait);
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.cache ?? null,
  r.json === null ? anon(r.text) : JSON.parse(anon(JSON.stringify(r.json?.data ?? null))
    .replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?Z/g, (m, _, frac = "") => `TS[${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : frac}]`)
    .replace(/"ticket":"([A-Za-z0-9_-]*)"/, (m, t) => `"ticket":"${t.length}:b64url"`))];
const J = (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));
// Both game ops allow a burst of 3, then one per 10 s, per connection: sends
// wait for a token so no frame is dropped by the limiter.
const buckets = new Map();
const send = async (name, frame) => {
  const key = `${name}/${frame.op}`;
  const b = buckets.get(key) ?? { tokens: 3, at: Date.now() };
  const now = Date.now();
  b.tokens = Math.min(3, b.tokens + (now - b.at) / 10000);
  b.at = now;
  if (b.tokens < 1) {
    await sleep((1 - b.tokens) * 10000 + 400);
    b.tokens = 1;
    b.at = Date.now();
  }
  b.tokens -= 1;
  buckets.set(key, b);
  clients[name].send(frame);
};
const game = (id, name, canonical) => ({ op: "game_activity_update", d: { game: canonical ? { id, name, canonical_game_id: canonical } : { id, name } } });

try {
  const names = ["owner", "alice", "bob", "carol", "dave", "erin", "gina"];
  await h.register(names);
  const id = (u) => users[u].id;
  for (const g of [G1, G2, R1]) h.label(g);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, SEND = 1 << 11, CONNECT = 64;
  // s1: alice joined with the audience snapshot on; s2: a legacy NULL row.
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at) VALUES ('s1','Main','${id("owner")}',NULL,${T}),('s2','Side','${id("owner")}',NULL,${T})`);
  q(`INSERT INTO server_members(server_id,user_id,position,game_activity_audience) VALUES
     ('s1','${id("owner")}',0,1),('s1','${id("alice")}',0,1),('s1','${id("bob")}',0,1),('s1','${id("carol")}',0,1),
     ('s2','${id("owner")}',1,1),('s2','${id("alice")}',1,NULL),('s2','${id("carol")}',1,1)`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | SEND | CONNECT},1,0,0,${T}),('owner1','s1','Owner','#FF0000',9,${(1 << 3) | 512},0,1,1,${T}),
     ('every2','s2','@everyone','#99AAB5',0,${VIEW | SEND | CONNECT},1,0,0,${T}),('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ${["alice", "bob", "carol"].map((u) => `('${id(u)}','every','s1')`).join(",")},('${id("alice")}','every2','s2'),('${id("carol")}','every2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${T})`);
  // alice's accepted friends: bob, dave, erin; gina has only a pending request.
  const fr = (a, b, status, i) => `('fr${i}','${id(a)}','${id(b)}','${status}')`;
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${[fr("alice", "bob", "accepted", 1), fr("dave", "alice", "accepted", 2),
    fr("alice", "erin", "accepted", 3), fr("gina", "alice", "pending", 4)].join(",")}`);
  const share = { shareGameActivity: true, allowFriendsToJoinGame: true, allowVoiceParticipantsToJoinGame: true };
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("alice")}','${JSON.stringify({ privacy: share })}')`);

  for (const u of ["alice", "bob", "carol", "dave", "erin", "gina"]) { await openAs(u); await sleep(200); }
  const ready = clients.alice.frames.find((f) => f.op === "ready");
  const epoch = ready?.d?.game_activity_epoch ?? "";
  h.label(epoch);
  out.epochShape = /^[0-9a-f-]{36}$/.test(epoch);
  await ws.drain(clients, 800);

  // ---- publish, renew, rename
  await send("alice", game(G1, "Counter-Strike 2", "steam:730"));
  out.publish = await step();
  await send("alice", game(G1, "Counter-Strike 2", "steam:730"));
  out.renew = await step();
  await send("alice", game(G1, "CS2 Premier", "steam:730"));
  out.rename = await step();

  // ---- invalid payloads (each drops the frame)
  const bad = [
    { op: "game_activity_update", d: { game: { id: G1, name: "x", extra: 1 } } },
    { op: "game_activity_update", d: { game: { id: "not-a-uuid-not-a-uuid-not-a-uuid-xx", name: "x" } } },
    { op: "game_activity_update", d: { game: { id: G1, name: "a:b" } } },
    { op: "game_activity_update", d: { game: { id: G1, name: " x" } } },
    { op: "game_activity_update", d: { game: { id: G1, name: "x", canonical_game_id: "steam:1" } } },
    { op: "game_activity_update", d: { game: {} } },
    { op: "game_activity_update", d: "x" },
  ];
  out.invalid = [];
  for (const b of bad) {
    await send("alice", b);
    out.invalid.push(await step(600));
  }

  // ---- a new connection gets the snapshot (both of bob's tabs)
  await openAs("bob2", "bob");
  out.snapshot = await step();

  // ---- a second tab with a newer game, then it closes (fallback, no transition)
  await openAs("alice2", "alice");
  await ws.drain(clients, 600);
  await send("alice2", game(G2, "Dota 2"));
  out.secondTab = await step();
  clients.alice2.end();
  delete clients.alice2;
  out.secondTabClosed = await step(1200);

  // A source lives 90 s unless renewed: the same game again renews it and
  // sends nothing.
  out.renewals = [];
  const renew = async () => {
    await send("alice", game(G1, "CS2 Premier", "steam:730"));
    out.renewals.push(await step(500));
  };

  // ---- game join offers (alice is the host on her first tab)
  await renew();
  const offer = (extra) => ({ op: "game_join_offer", d: { request_id: R1, activity_epoch: epoch, source_game_id: G1, canonical_game_id: "steam:730", offer_revision: 1, recipe, ...extra } });
  out.offers = {};
  const sendOffer = async (name, frame) => {
    await send("alice", frame);
    out.offers[name] = await step(700);
  };
  await sendOffer("badEpoch", offer({ activity_epoch: G2 }));
  await sendOffer("badRequestId", offer({ request_id: "nope" }));
  await sendOffer("badRecipe", offer({ recipe: { ...recipe, lobbyId: INVITER } }));
  await sendOffer("unknownField", { op: "game_join_offer", d: { ...offer().d, extra: 1 } });
  await sendOffer("staleSource", offer({ source_game_id: G2 }));
  await renew();
  await sendOffer("roundedRevision", offer({ offer_revision: 18014398509481985, recipe: null }));
  await sendOffer("fraction", offer({ offer_revision: 1.5 }));
  await sendOffer("first", offer({ offer_revision: 5 }));
  await sendOffer("renewed", offer({ offer_revision: 6 }));
  await sendOffer("replayed", offer({ offer_revision: 5 }));
  // A d nested 9,998 arrays deep: 9,999 levels with the frame, within
  // encoding/json's 10,000. json.Marshal of it is over 2048 bytes, so Go
  // answers nothing (server/game_join_offer_adapter.go:19-21). The replay
  // after it shows that the connection and the server still answer.
  let deep = 0;
  for (let i = 0; i < 9998; i++) deep = [deep];
  await sendOffer("deep", { op: "game_join_offer", d: deep });
  await sendOffer("replayedAfterDeep", offer({ offer_revision: 5 }));
  out.offers.aliceAfterDeep = { destroyed: clients.alice.socket.destroyed, closed: clients.alice.closed };

  await renew();
  // ---- targets, mint, consume
  const friendCtx = { target_user_id: id("alice"), context: "friend" };
  const voiceCtx = { target_user_id: id("alice"), context: "voice", server_id: "s1", channel_id: "v1" };
  out.join = {};
  out.join.targetsBob = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("bob"), targets: [friendCtx, voiceCtx, { target_user_id: id("bob"), context: "friend" }] }, "bob"));
  out.join.targetsGina = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("gina"), targets: [friendCtx] }, "gina"));
  const rev = out.join.targetsBob[4]?.targets?.[0]?.offer_revision ?? 0;
  out.join.mintWrongRevision = sum(await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("bob"), expected_offer_revision: rev + 1 }, "bob"));
  out.join.mintGina = sum(await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("gina"), expected_offer_revision: rev }, "gina"));
  out.join.mintVoice = sum(await J("POST", "/api/game-join/tickets", { ...voiceCtx, expected_user_id: id("bob"), expected_offer_revision: rev }, "bob"));
  out.join.mintSelf = sum(await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("alice"), expected_offer_revision: rev }, "alice"));
  const minted = await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("bob"), expected_offer_revision: rev }, "bob");
  out.join.mint = sum(minted);
  const ticket = minted.json?.data?.ticket ?? "";
  // bob's other session (a fresh login) holds the same account, not the ticket's session.
  const login = await call("POST", "/api/auth/login", JSON.stringify({ username: "bob", password: "password123" }), { "X-Forwarded-For": "203.0.113.77" });
  const other = { Authorization: `Bearer ${login.json?.data?.access_token}` };
  out.join.consumeOtherSession = sum(await call("POST", "/api/game-join/tickets/consume", JSON.stringify({ expected_user_id: id("bob"), ticket }), other));
  out.join.consumeWrongUser = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("dave"), ticket }, "dave"));
  out.join.consumeExpectedOther = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("bob"), ticket }, "dave"));
  out.join.consumeShort = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("bob"), ticket: "abc" }, "bob"));
  out.join.consume = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("bob"), ticket }, "bob"));
  out.join.reconsume = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("bob"), ticket }, "bob"));
  // A ticket past its 30 s: 410 GAME_JOIN_EXPIRED (the offer and the
  // source are still live).
  const late = await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("bob"), expected_offer_revision: rev }, "bob");
  out.join.mintLate = sum(late);
  await sleep(31000);
  out.join.consumeExpired = sum(await J("POST", "/api/game-join/tickets/consume", { expected_user_id: id("bob"), ticket: late.json?.data?.ticket ?? "" }, "bob"));
  out.join.frames = await step(400);

  // ---- an offer retired by a newer tab, then withdrawn ones
  await renew();
  await openAs("alice3", "alice");
  await ws.drain(clients, 600);
  await send("alice3", game(G2, "Dota 2"));
  out.retire = await step();
  out.join.targetsAfterRetire = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("bob"), targets: [friendCtx] }, "bob"));
  out.join.mintAfterRetire = sum(await J("POST", "/api/game-join/tickets", { ...friendCtx, expected_user_id: id("bob"), expected_offer_revision: rev }, "bob"));
  clients.alice3.end();
  delete clients.alice3;
  out.retireClosed = await step(1200);
  out.join.targetsFallback = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("bob"), targets: [friendCtx] }, "bob"));
  await sendOffer("renewedAfterFallback", offer({ offer_revision: 7 }));
  out.join.targetsRenewed = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("bob"), targets: [friendCtx] }, "bob"));
  await sendOffer("withdraw", offer({ offer_revision: 8, recipe: null }));
  out.join.targetsWithdrawn = sum(await J("POST", "/api/game-join/targets", { expected_user_id: id("bob"), targets: [friendCtx] }, "bob"));

  // ---- privacy revocations
  const prefs = async (privacy) => sum(await J("PATCH", "/api/users/me/preferences", { data: { privacy } }, "alice"));
  out.privacy = {};
  out.privacy.overrideS1 = [await prefs({ ...share, gameActivityServerOverrides: { s1: false } }), await step()];
  out.privacy.overrideCleared = [await prefs({ ...share, gameActivityServerOverrides: { s1: true, s2: true } }), await step()];
  out.privacy.shareOff = [await prefs({ ...share, shareGameActivity: false }), await step()];
  out.privacy.shareOn = [await prefs(share), await step()];
  await send("alice", game(G1, "CS2 Premier", "steam:730"));
  out.privacy.republish = await step();
  clients.alice.send({ op: "presence_update", d: { status: "offline" } });
  out.privacy.invisible = await step(1200);
  clients.alice.send({ op: "presence_update", d: { status: "online" } });
  out.privacy.visible = await step(1200);
  await send("alice", game(G1, "CS2 Premier", "steam:730"));
  out.privacy.republish2 = await step();
  out.privacy.block = [sum(await J("POST", `/api/users/${id("erin")}/block`, undefined, "alice")), await step()];
  out.privacy.unfriend = [sum(await J("DELETE", `/api/friends/${id("dave")}`, undefined, "alice")), await step()];
  out.privacy.kick = [sum(await J("DELETE", `/api/servers/s1/members/${id("carol")}`, undefined, "owner")), await step()];
  out.privacy.deleteS2 = [sum(await J("DELETE", "/api/servers/s2", undefined, "owner")), await step()];
  await send("alice", { op: "game_activity_update" });
  out.privacy.clear = await step();

  // ---- the host disconnects
  await send("alice", game(G1, "CS2 Premier", "steam:730"));
  out.final = await step();
  // No renewal: the 90 s lease lapses and the 10 s worker clears the game.
  await sleep(101000);
  out.leaseLapsed = await step(1500);
  await send("alice", game(G1, "CS2 Premier", "steam:730"));
  out.republishAfterLapse = await step();
  clients.alice.end();
  delete clients.alice;
  out.hostGone = await step(1500);
} finally {
  ws.closeAll();
}
h.done(out);
