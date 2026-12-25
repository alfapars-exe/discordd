// The profile on a fresh database: the showcase document (strict decoding,
// validation, optimistic versions, scopes, the 64 KiB limits, documents
// written behind the server's back), the profile audience that guards the
// public showcase and profile (friends, blocks, shared and small servers,
// invalid stored preferences, bot viewers), and PATCH /api/users/me/profile
// with its validation and the friends' profile-update notifications.
// Run once per server and diff.
// Usage: node contract/parity/profile.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const iso = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$/;
const pgText = /^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(\.\d{1,6})?\+00$/;
const shape = (d) => {
  if (d === null || typeof d !== "object") return typeof d === "string" ? anon(d) : d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) {
    if (k === "updated_at") o[k] = typeof v === "string" ? (pgText.test(v) ? "pgtime" : iso.test(v) ? "time" : v) : v;
    else if (k === "created_at" || k === "last_seen_at") o[k] = typeof v === "string" && iso.test(v) ? "time" : v;
    else o[k] = shape(v);
  }
  return o;
};
// The raw response bytes after the timestamps: key order and escapes.
const raw = (text) => anon(text.replace(/"(updated_at|created_at)":"[^"]*"/g, '"$1":"T"'));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry,
  r.json === null ? r.text : (r.json?.data === undefined ? null : shape(r.json.data)), raw(r.text)];

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "erin", "frank", "gus", "hana", "ivo"]);
  // Changes to the auth user go in before its first request: Go caches it.
  // gus is a bot; hana and ivo have been seen before, ivo is invisible.
  q(`UPDATE users SET is_bot=1 WHERE username='gus'`);
  q(`UPDATE users SET last_seen_at = TIMESTAMPTZ '2026-01-02 03:04:05.123456+00' WHERE username IN ('hana','ivo')`);
  q(`UPDATE users SET pref_status='offline' WHERE username='ivo'`);
  const get = (path, u = "alice") => call("GET", path, undefined, as(u));
  const put = (body, u = "alice", query = "", headers = {}) =>
    call("PUT", `/api/users/me/profile-showcase${query}`, typeof body === "string" ? body : JSON.stringify(body), { ...as(u), ...headers });
  const patch = (body, u = "alice", query = "") =>
    call("PATCH", `/api/users/me/profile${query}`, typeof body === "string" ? body : JSON.stringify(body), as(u));
  const prefs = (data, u) => call("PATCH", "/api/users/me/preferences", JSON.stringify({ data }), as(u));
  const id = (u) => users[u].id;

  // bob is alice's friend; carol shares server s1 with her; erin shares the
  // big server s2 (201 members); dave shares nothing.
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('f1','${id("alice")}','${id("bob")}','accepted',now(),now())`);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S1','${id("carol")}'), ('s2','S2','${id("erin")}'), ('s3','S3','${id("dave")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'), ('s1','${id("carol")}'), ('s2','${id("alice")}'), ('s2','${id("erin")}'), ('s3','${id("dave")}')`);
  q(`INSERT INTO users(id,username,password_hash,email) SELECT 'filler'||g, 'filler'||g, 'x', 'filler'||g||'@x.io' FROM generate_series(1,199) g`);
  q(`INSERT INTO server_members(server_id,user_id) SELECT 's2', 'filler'||g FROM generate_series(1,199) g`);

  // ---- the owner's showcase
  const me = "/api/users/me/profile-showcase";
  out.getEmpty = sum(await get(me));
  out.getMismatch = sum(await get(`${me}?expected_user_id=nope`));
  out.getMatch = sum(await get(`${me}?expected_user_id=${id("alice")}`));
  out.getScopeLong = sum(await get(`${me}?server_id=${"x".repeat(129)}`));
  out.getScopeTrim = sum(await get(`${me}?server_id=%20${"x".repeat(128)}%20`));
  out.getScopeMember = sum(await get(`${me}?server_id=s1`));
  out.getScopeOther = sum(await get(`${me}?server_id=s3`));

  const doc = {
    theme: { primary: "#AABBCC", secondary: "" },
    watching: "  <b>Dune</b> & more\u2028 ",
    widgets: [
      { id: " w1 ", type: "favorite_game", title: " Fav ", game: "Chess", items: [] },
      { id: "w2", type: "liked_games", items: [" a ", "b"], url: "https://Example.com/x?y#z" },
    ],
    links: [
      { id: "l1", label: "Site", url: "https://a.example", visible: true },
      { id: "l2", label: "Hidden", url: "http://b.example", visible: false },
    ],
    version: 77, updated_at: "x", scope_server_id: "zzz",
  };
  out.put1 = sum(await put({ expected_version: 0, showcase: doc }));
  out.put1Again = sum(await put({ expected_version: 0, showcase: doc }));
  out.put2 = sum(await put({ expected_version: 1, showcase: { ...doc, watching: "two" } }));
  out.putStale = sum(await put({ expected_version: 1, showcase: doc }));
  out.putFuture = sum(await put({ expected_version: 9, showcase: doc }));
  out.putNegative = sum(await put({ expected_version: -1, showcase: doc }));
  out.putBadUrl = sum(await put({ expected_version: 2, showcase: { links: [{ id: "x", label: "x", url: "javascript:alert(1)" }] } }));
  out.putDupWidget = sum(await put({ expected_version: 2, showcase: { widgets: [{ id: "a", type: "wishlist" }, { id: "a", type: "wishlist" }] } }));
  out.putUnknown = sum(await put({ expected_version: 2, showcase: {}, extra: 1 }));
  out.putUnknownNested = sum(await put({ expected_version: 2, showcase: { theme: { tertiary: "#000000" } } }));
  out.putTypeError = sum(await put({ expected_version: "2", showcase: {} }));
  out.putFloat = sum(await put(`{"expected_version":2.0,"showcase":{}}`));
  out.putInt = sum(await put({ expected_version: 2, showcase: {} }));
  out.putEmpty = sum(await put(""));
  out.putNull = sum(await put("null"));
  out.putTrailing = sum(await put(`{"expected_version":2,"showcase":{"watching":"three"}} trailing {`));
  out.putCaseKeys = sum(await put(`{"Expected_Version":3,"SHOWCASE":{"Watching":"four","LINKS":null}}`));
  out.putMismatch = sum(await put({ expected_version: 4, showcase: {} }, "alice", "?expected_user_id=nope"));
  out.putScopeOther = sum(await put({ expected_version: 0, showcase: {} }, "alice", "?server_id=s3"));
  out.putScoped = sum(await put({ expected_version: 0, showcase: { watching: "scoped" } }, "alice", "?server_id=s1"));
  const pad = " ".repeat(64 * 1024);
  out.putTooLarge = sum(await put(`{"expected_version":4,"showcase":{}}${pad}`));
  const fits = `{"expected_version":4,"showcase":{"watching":"five"}}`;
  out.putExactLimit = sum(await put(fits + " ".repeat(64 * 1024 - fits.length)));
  out.getAfter = sum(await get(me));
  out.getScopedAfter = sum(await get(`${me}?server_id=s1`));
  out.stored = q(`SELECT scope_server_id, document, version FROM profile_showcases WHERE user_id='${id("alice")}' ORDER BY scope_server_id`);

  // ---- documents written behind the server's back
  q(`INSERT INTO profile_showcases(user_id,scope_server_id,document,version) VALUES
    ('${id("dave")}','','{"widgets":null,"Links":[{"ID":"k","visible":true,"url":"u"}],"version":42,"extra":1}',7),
    ('${id("erin")}','','not json',1), ('${id("frank")}','','{"version":"1"}',1)`);
  out.daveStored = sum(await get(me, "dave"));
  out.erinStored = sum(await get(me, "erin"));
  out.frankStored = sum(await get(me, "frank"));

  // ---- the audience: public showcase and profile
  const pub = (target, viewer, query = "") => get(`/api/users/${id(target)}/profile-showcase${query}`, viewer);
  const prof = (target, viewer) => get(`/api/users/${id(target)}/profile`, viewer);
  const audience = async (tag) => {
    for (const v of ["alice", "bob", "carol", "dave", "erin"]) {
      out[`${tag}Pub_${v}`] = sum(await pub("alice", v));
      out[`${tag}Prof_${v}`] = sum(await prof("alice", v));
    }
  };
  await audience("all");
  out.pubScopeShared = sum(await pub("alice", "carol", "?server_id=s1"));
  out.pubScopeNotShared = sum(await pub("alice", "erin", "?server_id=s1"));
  out.pubScopeFriendOutside = sum(await pub("alice", "bob", "?server_id=s1"));
  out.pubScopeLong = sum(await pub("alice", "bob", `?server_id=${"x".repeat(129)}`));
  out.pubMissing = sum(await get("/api/users/nobody/profile-showcase", "bob"));
  out.profMissing = sum(await get("/api/users/nobody/profile", "bob"));
  out.audSmall = sum(await prefs({ privacy: { profileAudience: "small_servers" } }, "alice"));
  await audience("small");
  out.audFriends = sum(await prefs({ privacy: { profileAudience: "friends_only" } }, "alice"));
  await audience("friends");
  q(`UPDATE user_preferences SET data='{"privacy":{"profileAudience":"weird"}}' WHERE user_id='${id("alice")}'`);
  await audience("weird");
  q(`UPDATE user_preferences SET data='null' WHERE user_id='${id("alice")}'`);
  out.nullPrefsPub = sum(await pub("alice", "carol"));
  out.nullPrefsSelf = sum(await prof("alice", "alice"));
  q(`UPDATE user_preferences SET data='{}' WHERE user_id='${id("alice")}'`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('b1','${id("carol")}','${id("alice")}','blocked',now(),now())`);
  out.blockedPub = sum(await pub("alice", "carol"));
  out.blockedProf = sum(await prof("alice", "carol"));
  q(`DELETE FROM friendships WHERE id='b1'`);
  out.botProf = sum(await prof("alice", "gus"));
  out.botPub = sum(await pub("alice", "gus"));
  out.botSelf = sum(await prof("gus", "gus"));

  // ---- PATCH /api/users/me/profile
  const row = (u) => q(`SELECT username, display_name, avatar_url, custom_status, language, dm_privacy, bio, pronouns, accent_color FROM users WHERE id='${id(u)}'`);
  const notes = () => q(`SELECT u.username, n.kind, n.actor_id = '${id("alice")}', n.payload FROM notifications n JOIN users u ON u.id = n.user_id ORDER BY u.username, n.created_at`);
  out.pBio = sum(await patch({ bio: "  Hello\r\n<world>  ", pronouns: " they/them ", accent_color: "#ABCDEF" }));
  out.pNotesBio = notes();
  out.pLanguage = sum(await patch({ language: "tr", dm_privacy: "friends_only" }));
  out.pNotesLanguage = notes();
  out.pUser = sum(await patch({ username: " Alice_2 ", display_name: "Ali <ce>", custom_status: "busy" }));
  out.pUserCase = sum(await patch({ username: "ALICE_2" }));
  out.pUserTaken = sum(await patch({ username: "BOB" }));
  out.pUserShort = sum(await patch({ username: "ab" }));
  out.pUserChars = sum(await patch({ username: "ali ce" }));
  out.pClear = sum(await patch({ display_name: "", bio: "", pronouns: "", accent_color: "", custom_status: "" }));
  out.pAvatar = sum(await patch({ avatar_url: "/api/uploads/x.png" }));
  out.pAvatarType = sum(await patch({ avatar_url: 5 }));
  out.pNullField = sum(await patch({ bio: "kept", pronouns: null }));
  out.pNull = sum(await patch("null"));
  out.pEmpty = sum(await patch(""));
  out.pArray = sum(await patch("[]"));
  out.pTrailing = sum(await patch(`{"custom_status":"t"} {`));
  out.pDup = sum(await patch(`{"bio":"one","BIO":"two"}`));
  out.pLang = sum(await patch({ language: "de" }));
  out.pDm = sum(await patch({ dm_privacy: "nobody" }));
  out.pAccent = sum(await patch({ accent_color: "#abc" }));
  out.pDisplayLong = sum(await patch({ display_name: "x".repeat(33) }));
  out.pDisplaySteer = sum(await patch({ display_name: "a\u202eb" }));
  out.pStatusLong = sum(await patch({ custom_status: "s".repeat(129) }));
  out.pBioLong = sum(await patch({ bio: "b".repeat(191) }));
  out.pBioTab = sum(await patch({ bio: "a\tb\nc" }));
  out.pPronounsNewline = sum(await patch({ pronouns: "a\nb" }));
  out.pMismatch = sum(await patch({ bio: "x" }, "alice", "?expected_user_id=nope"));
  out.pMe = sum(await get("/api/users/me"));
  out.pSeen = sum(await patch({ bio: "seen" }, "hana"));
  out.pSeenInvisible = sum(await patch({ bio: "seen" }, "ivo"));
  out.aliceRow = row("alice");
  out.pNotesAll = notes();
  // The friend opts out, then the actor stops sharing.
  await prefs({ notifications: { profileUpdateNotifications: false } }, "bob");
  out.pOptOut = sum(await patch({ bio: "after opt-out" }));
  out.pNotesOptOut = notes();
  await prefs({ notifications: { profileUpdateNotifications: true } }, "bob");
  await prefs({ privacy: { shareProfileUpdates: false } }, "alice");
  out.pNoShare = sum(await patch({ bio: "not shared" }));
  out.pNotesNoShare = notes();
  await prefs({ privacy: { shareProfileUpdates: true } }, "alice");
  q(`UPDATE user_preferences SET data='{"notifications":{"profileUpdateNotifications":"yes"}}' WHERE user_id='${id("bob")}'`);
  out.pBadFriendPrefs = sum(await patch({ bio: "bad friend prefs" }));
  out.pNotesFinal = notes();
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
