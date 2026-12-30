// The notification inbox (Notification.List, Count, MarkRead, MarkAllRead)
// over rows seeded through psql: page sizes and the keyset cursor, the
// unread filter, actor objects, invalid payloads, the DM badge rule, reads
// of other users' rows; then the personalization nudges
// (Personalization.Recommendations) and the public showcase. Run once per
// server and diff.
// Usage: node contract/parity/notifications.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;

const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? r.text : (r.json?.data === undefined ? null : JSON.parse(anon(JSON.stringify(r.json.data))))];

const out = {};
try {
  await h.register(["alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  // Register times differ per run: pin them.
  q(`UPDATE users SET created_at='2025-05-05 05:05:05.123456+00'`);
  const dm = `{"action":"incoming_message","source":"dm"}`;
  const rows = [];
  for (let i = 0; i < 25; i++) {
    const ts = `2026-01-01 00:00:${String(i).padStart(2, "0")}.${String(i * 37).padStart(6, "0")}+00`;
    const kind = ["mention", "reply", "friend_request", "dm_request", "system"][i % 5];
    const payload = i === 3 ? "not json" : i === 4 ? `{"b": 1, "a":"<x>"}` : "{}";
    const actor = i % 3 === 0 ? `'${id("bob")}'` : i % 3 === 1 ? "NULL" : "'ghost'";
    const read = i % 4 === 0 ? `'2026-01-02 03:04:05.123456+00'` : "NULL";
    rows.push(`('n${String(i).padStart(2, "0")}','${id("alice")}','${kind}',${actor},'${payload}',${read},'${ts}')`);
  }
  // Two incoming DM rows that the badge leaves out, on the same instant.
  rows.push(`('dm1','${id("alice")}','system','${id("bob")}','${dm}',NULL,'2026-01-03 00:00:00+00')`);
  rows.push(`('dm2','${id("alice")}','system','${id("bob")}','${dm}',NULL,'2026-01-03 00:00:00+00')`);
  rows.push(`('c1','${id("carol")}','mention',NULL,'{}',NULL,'2026-01-03 00:00:00+00')`);
  q(`INSERT INTO notifications(id,user_id,kind,actor_id,payload,read_at,created_at) VALUES ${rows.join(",")}`);
  q(`UPDATE notifications SET message_id='m1', dm_channel_id='d1' WHERE id IN ('dm1','dm2')`);
  q(`UPDATE notifications SET server_id='s', channel_id='c', message_id='m' WHERE id='n05'`);

  const list = (qs, u = "alice") => call("GET", `/api/users/me/notifications${qs}`, undefined, as(u));
  out.first = sum(await list(""));
  const page1 = await list("?limit=5");
  out.page1 = sum(page1);
  const last = page1.json.data.notifications.at(-1);
  out.page2 = sum(await list(`?limit=5&before=${last.id}`));
  out.unread = sum(await list("?unread_only=true&limit=3"));
  out.unread1 = sum(await list("?unread_only=1&limit=100"));
  out.unreadNo = sum(await list("?unread_only=yes&limit=0"));
  out.limitBad = sum(await list("?limit=abc"));
  out.limitNeg = sum(await list("?limit=-4"));
  out.beforeBad = sum(await list("?before=yesterday"));
  out.beforeOld = sum(await list("?before=2000-01-01T00:00:00Z"));
  out.carol = sum(await list("", "carol"));
  out.count = sum(await call("GET", "/api/users/me/notifications/count", undefined, as("alice")));
  out.readOther = sum(await call("POST", "/api/users/me/notifications/c1/read", undefined, as("alice")));
  out.readMissing = sum(await call("POST", "/api/users/me/notifications/zz/read", undefined, as("alice")));
  out.readOne = sum(await call("POST", "/api/users/me/notifications/n01/read", undefined, as("alice")));
  out.readAgain = sum(await call("POST", "/api/users/me/notifications/n01/read", undefined, as("alice")));
  out.readAt = q(`SELECT read_at IS NOT NULL, read_at > now() - interval '1 minute' FROM notifications WHERE id='n01'`);
  out.readKept = q(`SELECT read_at FROM notifications WHERE id='n00'`);
  out.countAfter = sum(await call("GET", "/api/users/me/notifications/count", undefined, as("alice")));
  out.readAll = sum(await call("POST", "/api/users/me/notifications/read-all", undefined, as("alice")));
  out.readAllAgain = sum(await call("POST", "/api/users/me/notifications/read-all", undefined, as("alice")));
  out.countEnd = sum(await call("GET", "/api/users/me/notifications/count", undefined, as("alice")));
  out.carolCount = sum(await call("GET", "/api/users/me/notifications/count", undefined, as("carol")));
  out.noAuth = sum(await call("GET", "/api/users/me/notifications"));

  // Personalization.Recommendations.
  const rec = (u) => call("GET", "/api/users/me/recommendations", undefined, as(u));
  out.recOff = sum(await rec("alice"));
  out.prefsPatch = sum(await call("PATCH", "/api/users/me/preferences", JSON.stringify({ privacy: { experiencePersonalization: true } }), as("alice")));
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("alice")}','{"privacy":{"experiencePersonalization":true}}') ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
  out.recOn = sum(await rec("alice"));
  q(`UPDATE users SET avatar_url='/a.png', bio='hi' WHERE id='${id("alice")}'`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('f1','${id("alice")}','${id("bob")}','accepted')`);
  out.recSome = sum(await rec("alice"));
  q(`UPDATE users SET bio='' WHERE id='${id("alice")}'`);
  out.recEmptyBio = sum(await rec("alice"));
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{"privacy":{"experiencePersonalization":"yes"}}')`);
  out.recBadType = sum(await rec("bob"));
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("carol")}','{"privacy":{"experiencePersonalization":true}}')`);
  out.recCarol = sum(await rec("carol"));
  out.recNoAuth = sum(await call("GET", "/api/users/me/recommendations"));

  // The startup drains of the friend anniversary and server event workers.
  q(`DELETE FROM notifications`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status,accepted_at,anniversary_day) VALUES
     ('fa','${id("bob")}','${id("carol")}','accepted',now() - interval '2 years',TO_CHAR(now() AT TIME ZONE 'UTC','MM-DD')),
     ('fb','${id("carol")}','${id("alice")}','accepted',now() - interval '1 day',TO_CHAR(now() AT TIME ZONE 'UTC','MM-DD'))`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("bob")}','{}') ON CONFLICT(user_id) DO UPDATE SET data='{"notifications":{"friendAnniversaryNotifications":false}}'`);
  const sid = "s1";
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Club','${id("carol")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("carol")}')`);
  q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at) VALUES
     ('ev1','${sid}','${id("carol")}','Soon <party>',now() + interval '5 minutes'),
     ('ev2','${sid}','${id("carol")}','Later',now() + interval '2 hours')`);
  q(`INSERT INTO server_event_rsvps(event_id,user_id) VALUES ('ev1','${id("carol")}'),('ev2','${id("carol")}')`);
  q(`UPDATE users SET email_verified_at=1700000000 WHERE username='carol'`);
  await h.restart();
  await new Promise((r) => setTimeout(r, 4000));
  out.workerNotifications = anon(q(`SELECT id,user_id,kind,actor_id,payload,read_at FROM notifications ORDER BY id`));
  out.anniversaries = anon(q(`SELECT friendship_id,anniversary_year=extract(year from now())::int,recipient_id,notification_id FROM friendship_anniversary_deliveries ORDER BY friendship_id,notification_id NULLS FIRST`));
  out.eventDeliveries = anon(q(`SELECT event_id,user_id,starts_at=(SELECT starts_at FROM server_events WHERE id=event_id) FROM server_event_deliveries ORDER BY event_id`));
  out.eventJobs = anon(q(`SELECT user_id,category,dedupe_key LIKE 'server-event:ev1:%',subject,body_html,status FROM email_delivery_jobs ORDER BY id`));
  const cl = await list("", "carol");
  for (const n of cl.json?.data?.notifications ?? []) n.created_at = Date.now() - Date.parse(n.created_at) < 60000 ? "recent" : n.created_at;
  out.carolList = sum(cl);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
