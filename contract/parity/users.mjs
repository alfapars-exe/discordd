// User notes, preferences and the download-prompt flags on a fresh
// database: body and envelope errors, the account checks, note
// normalization, every Go JSON rule the preferences store follows (sorted
// re-marshal, kept number literals, HTML escapes, duplicate keys, device-local
// filtering, merging, the 64 KiB patch and 256 KiB stored limits) and stored
// documents written behind the server's back. Run once per server and diff.
// Usage: node contract/parity/users.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, label, users, as } = h;

const shape = (d) => {
  if (d === null || typeof d !== "object") return d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) {
    if (k === "user_id") o[k] = label(v);
    else if (k === "updated_at") o[k] = v === null ? null : v === "" ? "" : /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$/.test(v);
    else o[k] = shape(v);
  }
  return o;
};
// The raw `data` bytes matter (key order, escapes, number literals), so they
// are kept as text next to the summary.
const rawData = (text) => {
  const m = /"user_id":"[^"]*","data":(\{.*\}),"updated_at"/s.exec(text);
  return m ? m[1] : null;
};
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.type,
  r.json === null ? r.text : (r.json?.data === undefined ? null : shape(r.json.data)), rawData(r.text)];

const out = {};
try {
  await h.register(["alice", "bob", "carol"]);
  const A = as("alice");
  const get = (path, u = "alice") => call("GET", path, undefined, as(u));
  const patch = (body, u = "alice") => call("PATCH", "/api/users/me/preferences", typeof body === "string" ? body : JSON.stringify(body), as(u));
  const putNote = (target, body) => call("PUT", `/api/users/${target}/note`, typeof body === "string" ? body : JSON.stringify(body), A);
  const stored = (u = "alice") => q(`SELECT data FROM user_preferences WHERE user_id='${users[u].id}'`);
  const store = (u, text) => q(`INSERT INTO user_preferences(user_id,data) VALUES('${users[u].id}', $tag$${text}$tag$) ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);

  // ---- download prompt and welcome
  out.flags0 = q(`SELECT has_seen_download_prompt, has_seen_welcome FROM users WHERE username='alice'`);
  out.dismiss = sum(await call("POST", "/api/users/me/dismiss-download-prompt", undefined, A));
  out.flags1 = q(`SELECT has_seen_download_prompt, has_seen_welcome FROM users WHERE username='alice'`);
  out.welcome = sum(await call("POST", "/api/users/me/dismiss-welcome", "junk", A));
  out.flags2 = q(`SELECT has_seen_download_prompt, has_seen_welcome FROM users WHERE username='alice'`);

  // ---- notes
  const bob = users.bob.id;
  out.noteEmpty = sum(await get(`/api/users/${bob}/note`));
  out.noteGhostGet = sum(await get(`/api/users/ghost/note`));
  out.noteBadBody = sum(await putNote(bob, "{"));
  out.noteEmptyBody = sum(await putNote(bob, ""));
  out.noteType = sum(await putNote(bob, { note: 5 }));
  out.noteGhost = sum(await putNote("ghost", { note: "hi" }));
  out.noteGhostInvalid = sum(await putNote("ghost", { note: "a\u200bb" }));
  out.noteGhostLong = sum(await putNote("ghost", { note: "é".repeat(1025) }));
  out.noteSet = sum(await putNote(bob, JSON.stringify({ NOTE: " \r\n line1\r\n\tline2 \u00a0" }) + " trailing"));
  out.noteGet = sum(await get(`/api/users/${bob}/note`));
  out.noteRows1 = anon(q(`SELECT owner_user_id, target_user_id, note FROM user_notes ORDER BY 1,2`));
  out.noteMax = sum(await putNote(bob, { note: "é".repeat(1024) }));
  out.noteSelf = sum(await putNote(users.alice.id, { note: "me <b>&" }));
  out.noteNull = sum(await putNote(bob, { note: null }));
  out.noteRows2 = anon(q(`SELECT owner_user_id, target_user_id, length(note) FROM user_notes ORDER BY 1,2`));
  out.noteClear = sum(await putNote(bob, { note: " \r\n " }));
  out.noteClearAgain = sum(await putNote(bob, {}));
  out.noteRows3 = anon(q(`SELECT owner_user_id, target_user_id, note FROM user_notes ORDER BY 1,2`));
  out.noteOther = sum(await get(`/api/users/${users.alice.id}/note`, "bob"));

  // ---- preferences: reads
  out.prefsNone = sum(await get("/api/users/me/preferences"));
  out.prefsMismatch = sum(await get("/api/users/me/preferences?expected_user_id=x"));
  out.prefsMatch = sum(await get(`/api/users/me/preferences?expected_user_id=${users.alice.id}`));

  // ---- preferences: envelope
  out.pEmpty = sum(await patch(""));
  out.pBad = sum(await patch("{"));
  out.pArray = sum(await patch("[]"));
  out.pNull = sum(await patch("null"));
  out.pTrailing = sum(await patch('{"data":{"theme":"a"}} x'));
  out.pTwo = sum(await patch('{"data":{"theme":"a"}}{}'));
  out.pExpectedType = sum(await patch({ expected_user_id: 5, data: { theme: "a" } }));
  out.pMismatch = sum(await patch({ expected_user_id: "x", data: { theme: 5 } }));
  out.pNoData = sum(await patch({}));
  out.pDataNull = sum(await patch({ data: null }));
  out.pDataArray = sum(await patch({ data: [] }));
  out.pUnknown = sum(await patch({ data: { nope: 1 } }));
  out.pWrongType = sum(await patch({ data: { theme: 5 } }));
  out.pTooLarge = sum(await patch(JSON.stringify({ data: { theme: "a" } }) + " ".repeat(70000)));
  out.pTooLargeLead = sum(await patch(" ".repeat(70000) + JSON.stringify({ data: { theme: "a" } })));
  out.pTooLargeSyntax = sum(await patch("{x" + " ".repeat(70000)));
  out.pDataTooLarge = sum(await patch(`{"data":{"theme":"a"${" ".repeat(65536)}}}`));
  out.rowsAfterRefusals = stored();

  // ---- preferences: writes
  out.p1 = sum(await patch(`{"expected_user_id":"${users.alice.id}","data":{"theme":"x<y&\u2028z","voice_settings":{"masterVolume":1.50,"inputDevice":"mic","noiseReductionEngine":"krisp","inputVolume":1E1,"micSensitivity":-0},"appearance":{"uiScale":100,"blurEnabled":true}}}`));
  out.s1 = stored();
  out.p2 = sum(await patch('{"DATA":{"appearance":{"uiScale":5,"uiScale":120},"theme":"b","theme":"c"},"data":{"appearance":{"neonEnabled":false},"locale":{"timeFormat":"24"}}}'));
  out.s2 = stored();
  out.p3 = sum(await patch({ data: { appearance: { bogus: true } } }));
  out.p4 = sum(await patch({ data: { voice_settings: { noiseReductionEngine: "dpdfnet", cameraDevice: "cam", muteHotkeyGlobal: true, muteHotkey: "<Ctrl>" } } }));
  out.s4 = stored();
  out.p5 = sum(await patch({ data: { privacy: { profileAudience: "friends_only", friendRequests: { everyone: false } } } }));
  out.p6 = sum(await patch({ data: { gif_favorites: [{ id: "g1", title: "t", url: "https://static.klipy.com/a.gif", preview_url: "https://STATIC.klipy.com/p.gif", width: 10, height: 20 }] } }));
  out.p7 = sum(await patch({ data: { gif_favorites: [{ id: "g1", title: "t", url: "https://static.klipy.com:443/a.gif", preview_url: "https://static.klipy.com/p", width: 1, height: 2 }] } }));
  out.p8 = sum(await patch({ data: { accessibility: { ttsRate: 2.0, notificationDuration: 15 }, notifications: { desktopDelaySeconds: 4 } } }));
  out.p8b = sum(await patch({ data: { accessibility: { ttsRate: 2.0, notificationDuration: 15 }, notifications: { desktopDelaySeconds: 5 } } }));
  out.p9 = sum(await patch(`{"data":{"appearance":{"blurStrength":1e400}}}`));
  out.p10 = sum(await patch({ data: { voice_settings: { userVolumes: { "": 1 } } } }));
  out.p11 = sum(await patch({ data: { sidebar_sections: { "\u00e9": true, e: false, E: true } } }));
  out.s11 = stored();
  // null takes back one server's DM choice, on a first row and on an existing
  // one; everywhere else it is refused and changes nothing
  out.pNullFirst = sum(await patch({ data: { privacy: { serverDMOverrides: { s1: null, s2: true } } } }, "carol"));
  out.sNullFirst = stored("carol");
  q(`DELETE FROM user_preferences WHERE user_id='${users.carol.id}'`);
  out.pDmSet = sum(await patch({ data: { privacy: { serverDMOverrides: { s1: false, s2: true } } } }));
  out.pDmNull = sum(await patch({ data: { privacy: { serverDMOverrides: { s1: null } } } }));
  out.pDmNullAgain = sum(await patch({ data: { privacy: { serverDMOverrides: { s1: null } } } }));
  out.sDmNull = stored();
  const refusedNulls = [];
  for (const privacy of [{ serverDMOverrides: null }, { serverDMOverrides: { "": null } }, { serverDMOverrides: { s2: null, s3: "x" } },
    { serverDMDefault: null }, { ignoredUsers: { u: null } }, { gameActivityServerOverrides: { s1: null } }]) refusedNulls.push(sum(await patch({ data: { privacy } })));
  out.refusedNulls = refusedNulls;
  out.sRefusedNulls = stored();
  out.getAfter = sum(await get("/api/users/me/preferences"));

  // ---- stored documents written behind the server's back
  store("bob", '{"zeta":{"b":1,"a":2,"b":3},"alpha":[ 1 , 2 ],"voice_settings":{"outputDevice":"x","noiseReductionEngine":"krisp","z":1},"t":"<&>"}');
  out.bobGet = sum(await get("/api/users/me/preferences", "bob"));
  out.bobPatch = sum(await patch({ data: { theme: "n" } }, "bob"));
  out.bobStored = stored("bob");
  store("bob", '{"voice_settings":"oops","privacy":{"profileAudience":"weird"}}');
  out.bobGet2 = sum(await get("/api/users/me/preferences", "bob"));
  out.bobAudience = sum(await patch({ data: { privacy: { profileAudience: "small_servers" } } }, "bob"));
  out.bobOther = sum(await patch({ data: { theme: "ok" } }, "bob"));
  out.bobStored2 = stored("bob");
  store("bob", '{"voice_settings":null} trailing');
  out.bobTrailingGet = sum(await get("/api/users/me/preferences", "bob"));
  out.bobTrailingPatch = sum(await patch({ data: { theme: "t" } }, "bob"));
  out.bobStored3 = stored("bob");
  store("carol", "null");
  out.carolNullGet = sum(await get("/api/users/me/preferences", "carol"));
  out.carolNullPatch = sum(await patch({ data: { theme: "t" } }, "carol"));
  store("carol", "{bad");
  out.carolBadGet = sum(await get("/api/users/me/preferences", "carol"));
  out.carolBadPatch = sum(await patch({ data: { theme: "t" } }, "carol"));
  store("carol", "[1]");
  out.carolArrayPatch = sum(await patch({ data: { theme: "t" } }, "carol"));
  out.carolStored = stored("carol");

  // ---- the stored limit: six maps of about 60 KB each, one per request
  const map = (prefix, value) => {
    const m = {};
    for (let i = 0; i < 1024; i++) m[`${String(i).padStart(4, "0")}${"k".repeat(42)}`] = value;
    return m;
  };
  store("carol", "{}");
  const limits = [];
  for (const [ns, key, value] of [["voice_settings", "userVolumes", 100], ["voice_settings", "screenShareVolumes", 50], ["voice_settings", "localMutedUsers", true],
    ["privacy", "ignoredUsers", true], ["privacy", "serverDMOverrides", false], ["privacy", "gameActivityServerOverrides", true]]) {
    const body = JSON.stringify({ data: { [ns]: { [key]: map(key, value) } } });
    const r = await patch(body, "carol");
    limits.push([body.length, ...sum(r).slice(0, 4)]);
  }
  out.limits = limits;
  out.carolSize = q(`SELECT length(data) > 0, length(data) <= 262144 FROM user_preferences WHERE user_id='${users.carol.id}'`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
