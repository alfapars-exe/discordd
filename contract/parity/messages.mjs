// Channel messages on a fresh database: send (mentions, role mentions,
// replies, E2EE, client_message_id replays and conflicts, every refusal and
// the message limiter), edit, delete (own and moderated, with its audit row),
// the three history cursors, the outbox the triggers fill and the worker
// drains and the event replay. Run once per server and diff. Multipart sends
// are left out (the Rust server answers 501 until the uploads domain is
// ported), and so is the delivery health, behind the platform-admin gate of
// the admin domain.
// Usage: node contract/parity/messages.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
// An upload file that a deleted message's attachment names.
const area = join(tmpdir(), `hichat-parity-messages-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
mkdirSync(join(uploads, "m"), { recursive: true });
const upload = join(uploads, "m", "gone.png");
writeFileSync(upload, "x");
process.env.UPLOAD_DIR = uploads;
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Message and notification ids are random: each gets a label in the order
// it is first seen. Fixed 2025 times are compared as they are; live ones
// keep their zone and whether the fraction is Go's (1 to 6 digits for a
// database time, no trailing zero).
const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `ID${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/\b[0-9a-f]{16}\b/g, (m) => label(m));
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,5}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(relabel(anon(JSON.stringify(v))))));
// Rows ordered by random ids: relabel each line, then sort.
const sorted = (text, sep = "\n") => relabel(anon(text)).split(sep).sort().join(sep);
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.retry ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];
// An edit answers with the process clock in its local zone (Go) or UTC
// (Rust), to the nanosecond: only its presence is compared.
const sumEdit = (r) => {
  if (r.json?.data?.edited_at) r.json.data.edited_at = "set";
  return sum(r);
};

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, MANAGE = 1 << 4;
  q(`UPDATE users SET display_name='Al <i> & "ce"' WHERE id='${id("alice")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob", "carol", "dave"].map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mod','s1','Mod','#00FF00',5,${VIEW | READ | SEND | MANAGE},0,0,1,${T}),
     ('quiet','s1','Quiet','#0000FF',4,0,0,0,0,${T}),
     ('mute','s1','Mute','#000000',3,${VIEW | READ},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','mod','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1'),('${id("dave")}','mute','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s1','random','text',1,${T}), ('tx','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,parent_channel_id,archived_at,created_at) VALUES ('th','s1','old thread','thread',0,'t1',${T},${T})`);
  // Dave may view but not send; t2 hides itself from carol.
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  // t3's history, written as a client never could: fixed times whose
  // fractions end in zeros, attachments with and without their optional
  // columns and preparation slots, reactions, a reply whose target is gone,
  // and a message with a bookmark, an upload file and a queued job.
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t3','s1','archive','text',2,${T})`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('h1','t3','${id("alice")}','with files',TIMESTAMPTZ '2025-03-04 10:11:12.345670+00')`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,reply_to_id,created_at) VALUES ('h2','t3','${id("bob")}','orphan reply','gonemsg',TIMESTAMPTZ '2025-03-04 10:11:13.300000+00')`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at,edited_at) VALUES ('h3','t3','${id("bob")}','edited <@${id("alice")}>',TIMESTAMPTZ '2025-03-04 10:11:14+00',TIMESTAMPTZ '2025-03-05 01:02:03.100000+00')`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,reply_to_id,created_at) VALUES ('h4','t3','${id("bob")}','reply to files','h1',TIMESTAMPTZ '2025-03-04 10:11:15.000001+00')`);
  q(`INSERT INTO channel_attachment_jobs(message_id,file_index,filename,status,error) VALUES ('h1',0,'a.png','preparing',NULL),('h1',1,'b.bin','failed','too large'),('h1',2,'c.txt','preparing',NULL)`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,channel_file_index,created_at) VALUES ('att1','h1','a.png','/api/uploads/a.png',1234,'image/png',0,TIMESTAMPTZ '2025-03-04 10:11:12.5+00')`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url,created_at) VALUES ('att2','h1','plain.txt','/api/uploads/plain.txt',TIMESTAMPTZ '2025-03-04 10:11:12.6+00'), ('att3','h2','gone.png','/api/uploads/m/gone.png',${T})`);
  q(`UPDATE channel_attachment_jobs SET status='failed',error='attachment preparation interrupted' WHERE message_id='h1' AND file_index=2`);
  q(`INSERT INTO reactions(message_id,user_id,emoji,created_at) VALUES ('h1','${id("alice")}','👍',${T}),('h1','${id("bob")}','👍',${T}),('h1','${id("bob")}','🎉',TIMESTAMPTZ '2025-03-04 10:11:13+00'),('h3','${id("alice")}','<&>',${T})`);
  q(`INSERT INTO message_mentions(message_id,user_id) VALUES ('h3','${id("alice")}')`);
  q(`INSERT INTO saved_messages(id,user_id,message_id) VALUES ('sv1','${id("alice")}','h2'),('sv2','${id("alice")}','h1')`);
  q(`INSERT INTO channel_message_notification_jobs(message_id,server_id,channel_id,actor_id,next_attempt_at) VALUES ('h2','s1','t3','${id("bob")}','2099-01-01')`);
  q(`INSERT INTO member_timeouts(server_id,user_id,expires_at,applied_by) VALUES ('s1','${id("carol")}',now() + interval '1 hour','${id("owner")}')`);

  const send = (method, path, body, u) => call(method, path, body === null ? null : (typeof body === "string" ? body : JSON.stringify(body)), as(u));
  const C = (ch = "t1", s = "s1") => `/api/servers/${s}/channels/${ch}/messages`;
  const M = (m, s = "s1") => `/api/servers/${s}/messages/${m}`;
  const post = async (body, u = "owner", path = C()) => sum(await send("POST", path, body, u));
  // Spread one user's sends below the 10-per-5s limiter.
  let sends = 0;
  const pace = async () => { if (++sends % 8 === 0) await sleep(5200); };
  const created = {};
  const make = async (key, body, u = "owner", path = C()) => {
    await pace();
    const r = await send("POST", path, body, u);
    if (r.json?.data?.id) { created[key] = r.json.data.id; label(r.json.data.id); }
    return sum(r);
  };

  // send
  const first = { content: ` hi <@${id("alice")}> <@${id("alice")}> <@nobody1> <@&mod> <@&quiet> <@&every> & é <b> `, client_message_id: "c1" };
  out.create = await make("m1", first);
  out.replay = await post(first);
  out.replayOther = await post({ ...first, content: "other" });
  out.replayCompact = await post(`{"content":${JSON.stringify(first.content)},"client_message_id":"c1"}`);
  await pace();
  out.reply = await make("m2", { content: "reply", reply_to_id: "", client_message_id: "" }, "bob");
  out.replyTo = await make("m3", { content: `re <@${id("bob")}>`, reply_to_id: created.m2 }, "alice");
  out.replyToMentioned = await make("m4", { content: `re <@${id("owner")}>`, reply_to_id: created.m1 }, "bob");
  out.replyOtherChannel = await make("x", { content: "x", reply_to_id: created.m1 }, "alice", C("t2"));
  out.replyMissing = await make("x", { content: "x", reply_to_id: "nope" }, "alice");
  out.e2eeMissingCipher = await make("x", { content: "", encryption_version: 1 });
  out.e2eeMissingDevice = await make("x", { content: "", encryption_version: 1, ciphertext: "Y2k=" });
  out.e2ee = await make("m5", { content: "ignored", encryption_version: 1, ciphertext: "Y2k=", sender_device_id: "dev1",
    e2ee_metadata: JSON.stringify({ mention_user_ids: [id("bob"), id("bob"), "BAD!", "", id("carol")] }) });
  out.e2eeBadMeta = await make("m6", { encryption_version: 1, ciphertext: "Y2k=", sender_device_id: "dev1", e2ee_metadata: `{"mention_user_ids":[1]}` });
  out.emptyContent = await make("x", { content: "   " });
  out.tooLong = await make("x", { content: "x".repeat(1000) });
  out.maxRunes = await make("m7", { content: "é".repeat(999) });
  out.badClientId = await make("x", { content: "x", client_message_id: "a\nb" });
  out.longClientId = await make("x", { content: "x", client_message_id: "c".repeat(129) });
  out.badJson = await make("x", "{");
  out.unknownField = await make("m8", { content: "u", extra: 1 });
  out.otherServerChannel = await make("x", { content: "x" }, "owner", C("tx"));
  out.missingChannel = await make("x", { content: "x" }, "owner", C("nope"));
  out.archivedThread = await make("x", { content: "x" }, "owner", C("th"));
  out.timedOut = await post({ content: "x" }, "carol");
  out.noSend = await post({ content: "x" }, "dave");
  out.hiddenChannel = await post({ content: "x" }, "carol", C("t2"));
  out.anonymous = sum(await call("POST", C(), JSON.stringify({ content: "x" })));
  await sleep(5200);
  // The limiter: ten sends pass, the eleventh waits.
  const burst = [];
  for (let i = 0; i < 11; i++) burst.push((await send("POST", C(), { content: `b${i}` }, "bob")).status);
  out.burst = burst;
  out.burstAfter = await post({ content: "late" }, "bob");
  await sleep(5200);

  // edit
  out.edit = sumEdit(await send("PATCH", M(created.m1), { content: ` edited <@${id("bob")}> <@&mod> ` }, "owner"));
  out.editOthers = sum(await send("PATCH", M(created.m1), { content: "x" }, "alice"));
  out.editMissing = sum(await send("PATCH", M("nope"), { content: "x" }, "owner"));
  out.editEmpty = sum(await send("PATCH", M(created.m1), { content: " " }, "owner"));
  out.editVersion = sum(await send("PATCH", M(created.m1), { encryption_version: 1, ciphertext: "x" }, "owner"));
  out.editE2ee = sumEdit(await send("PATCH", M(created.m5), { encryption_version: 1, ciphertext: "bmV3", sender_device_id: "dev2", e2ee_metadata: `{"mention_user_ids":["${id("alice")}"]}` }, "owner"));
  out.editOtherServer = sum(await send("PATCH", M(created.m1, "s2"), { content: "x" }, "owner"));
  out.editBadJson = sum(await send("PATCH", M(created.m1), "[", "owner"));

  // history
  const list = async (query, u = "alice", ch = "t1") => sum(await send("GET", `${C(ch)}${query}`, null, u));
  out.list = await list("");
  out.listLimit = await list("?limit=2");
  out.listBadLimit = await list("?limit=500");
  out.listBefore = await list(`?before=${created.m3}&limit=2`);
  out.listAfter = await list(`?after=${created.m2}&limit=2`);
  out.listAround = await list(`?around=${created.m3}&limit=3`);
  out.listAroundMissing = await list("?around=nope");
  out.listAfterMissing = await list("?after=nope");
  out.listBeforeMissing = await list("?before=nope");
  out.listExclusive = await list(`?before=a&after=b`);
  out.listHidden = await list("", "carol", "t2");
  out.listOtherServer = sum(await send("GET", C("tx"), null, "owner"));

  // the seeded history, before and after one of its messages goes
  out.seeded = await list("", "alice", "t3");
  out.seededAround = await list("?around=h2&limit=2", "alice", "t3");
  out.seededDelete = sum(await send("DELETE", M("h2"), null, "bob"));
  out.seededAfter = await list("?after=h1", "alice", "t3");
  out.seededSide = q(`SELECT (SELECT string_agg(id, ',' ORDER BY id) FROM saved_messages), (SELECT string_agg(id, ',' ORDER BY id) FROM attachments), (SELECT count(*) FROM channel_message_notification_jobs j WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.id=j.message_id))`);
  out.seededFile = existsSync(upload);

  // delete
  out.deleteByBob = sum(await send("DELETE", M(created.m3), null, "bob"));
  out.deleteOwn = sum(await send("DELETE", M(created.m3), null, "alice"));
  out.deleteModerated = sum(await send("DELETE", M(created.m4), null, "alice"));
  out.deleteAgain = sum(await send("DELETE", M(created.m4), null, "alice"));
  out.deleteOtherServer = sum(await send("DELETE", M(created.m2, "s2"), null, "owner"));

  // The worker drains the outbox: wait for every row to be published.
  // Rows the seed wrote wait for the 10-second preparation recovery.
  for (let i = 0; i < 120 && q("SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL") !== "0"; i++) await sleep(250);
  out.outbox = relabel(anon(q(`SELECT string_agg(concat_ws(' ', channel_id, channel_sequence, op, coalesce(recipient_id,'-'), ready, published_at IS NOT NULL, attempts, lease_until IS NULL, coalesce(last_error,'-')), E'\n' ORDER BY channel_id, channel_sequence) FROM channel_delivery_outbox`)));
  out.sequences = relabel(q(`SELECT string_agg(id || '=' || coalesce(source_sequence::text,'-'), ',' ORDER BY source_sequence) FROM messages`));
  out.lastSequence = q(`SELECT string_agg(id || '=' || last_event_sequence, ',' ORDER BY id) FROM channels`);
  // request_hash is sha256 of Go's json.Marshal of the decoded request.
  const goJson = (v) => JSON.stringify(v).replace(/[<>&\u2028\u2029]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
  const firstHash = createHash("sha256").update(goJson({ client_message_id: first.client_message_id, content: first.content, encryption_version: 0 })).digest("hex");
  out.sendOps = relabel(anon(q(`SELECT string_agg(concat_ws(' ', user_id, channel_id, client_message_id, request_hash = '${firstHash}', coalesce(message_id,'-')), E'\n' ORDER BY client_message_id) FROM channel_send_operations`)));
  out.mentions = sorted(q(`SELECT string_agg(message_id || '>' || user_id, ',') FROM message_mentions`), ",");
  out.roleMentions = relabel(q(`SELECT string_agg(message_id || '>' || role_id, ',' ORDER BY message_id, role_id) FROM message_role_mentions`));
  out.notifications = sorted(q(`SELECT string_agg(concat_ws(' ', user_id, kind, actor_id, coalesce(server_id,'NULL'), channel_id, message_id, payload, read_at IS NULL, length(id)), E'\n') FROM notifications WHERE kind <> 'system'`));
  out.stored = relabel(anon(q(`SELECT string_agg(concat_ws(' ', id, coalesce(content,'NULL'), coalesce(ciphertext,'NULL'), coalesce(sender_device_id,'NULL'), coalesce(e2ee_metadata,'NULL'), encryption_version, coalesce(reply_to_id,'NULL'), edited_at IS NOT NULL), E'\n' ORDER BY source_sequence) FROM messages`)));

  // events
  const events = async (query, u = "alice", ch = "t1") => sum(await send("GET", `/api/servers/s1/channels/${ch}/message-events${query}`, null, u));
  out.eventsReset = await events("?after_sequence=0");
  out.eventsFrom1 = await events("?after_sequence=1");
  out.eventsBob = await events("?after_sequence=1", "bob");
  out.eventsAhead = await events("?after_sequence=9999");
  out.eventsBad = await events("?after_sequence=x");
  out.eventsNegative = await events("?after_sequence=-1");
  out.eventsMissing = await events("");
  out.eventsHidden = await events("?after_sequence=1", "carol", "t2");
  out.eventsSeeded = await events("?after_sequence=1", "alice", "t3");
  out.eventsOtherServer = sum(await send("GET", "/api/servers/s1/channels/tx/message-events?after_sequence=1", null, "owner"));

  // Moderated deletes leave an audit row (written in the background).
  for (let i = 0; i < 20 && q("SELECT count(*) FROM audit_logs WHERE event_type='message_delete'") === "0"; i++) await sleep(250);
  out.audit = relabel(anon(q(`SELECT string_agg(concat_ws(' ', server_id, actor_user_id, target_user_id, event_type, metadata), E'\n') FROM audit_logs WHERE event_type='message_delete'`)));
  // Go's channel notification worker drains its job queue; Rust ports it
  // next, so that table is left out of the counts.
  out.tables = h.tables().replace(/channel_message_notification_jobs=\d+,?/, "");
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
