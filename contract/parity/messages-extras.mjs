// Saved messages, message reminders (and their delivery worker), server
// message search and link previews on a fresh database. Run once per server
// and diff. The preview fetcher never leaves the machine: Go refuses
// loopback and private targets, so the script checks those refusals, the
// URL validation and the cache (fresh, expired and failed rows seeded in
// link_previews); the HTML parsing is covered by the Rust unit tests against
// Go vectors (crates/server/tools/preview-vectors.go).
// Usage: node contract/parity/messages-extras.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createServer } from "node:net";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const labels = new Map();
const label = (id) => {
  if (!labels.has(id)) labels.set(id, `ID${labels.size + 1}`);
  return labels.get(id);
};
const relabel = (s) => s.replace(/\b[0-9a-f]{16}\b/g, (m) => label(m));
// Fixed 2025 times are compared as they are; live ones keep their zone and
// whether the fraction is Go's (none, or 1 to 9 digits without a trailing
// zero).
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const norm = (v) => (v === undefined ? null : JSON.parse(mask(relabel(anon(JSON.stringify(v))))));
// The body's keys in order show whether an error carries a request id.
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data), r.json === null ? null : Object.keys(r.json).join(",")];
const rows = (sql) => mask(relabel(anon(q(sql))));
// Go keeps resolved channel permissions for 30 seconds (Rust has no
// cache): wait that out after a permission change written in SQL.
const settle = () => sleep(31000);

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave"]);
  const id = (u) => users[u].id;
  const T = (s) => `TIMESTAMPTZ '2025-03-04 10:11:${s}+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5;
  q(`UPDATE users SET display_name='Al <i> & "ce"', custom_status='busy' WHERE id='${id("alice")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main <&>','${id("owner")}',${T("00")}), ('s2','Other','${id("owner")}',${T("00")})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob", "carol"].map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T("00")}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T("00")}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T("00")}),
     ('seer','s1','Seer','#00FF00',5,${VIEW | READ},0,0,1,${T("00")})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','seer','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T("00")}),
     ('t2','s1','secret <b>','text',1,${T("00")}), ('t3','s1','third','text',2,${T("00")}), ('tx','s2','elsewhere','text',0,${T("00")})`);
  q(`INSERT INTO channels(id,server_id,name,type,position,parent_channel_id,created_at) VALUES ('th','s1','a thread','thread',0,'t1',${T("00")})`);
  // t2 is hidden from @everyone; alice's Seer role lets her in.
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW}), ('t2','seer',${VIEW | READ},0)`);
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at,edited_at,encryption_version,ciphertext,sender_device_id,e2ee_metadata) VALUES
     ('m1','t1','${id("alice")}','hello world <b>&',${T("01.5")},NULL,0,NULL,NULL,NULL),
     ('m2','t1','${id("bob")}','Hello there, HELLO again',${T("02")},${T("09.25")},0,NULL,NULL,NULL),
     ('m3','t2','${id("alice")}','hello from the secret room',${T("03")},NULL,0,NULL,NULL,NULL),
     ('m4','t1','${id("bob")}','50% off_sale now',${T("04")},NULL,0,NULL,NULL,NULL),
     ('m5','t1','${id("bob")}','back\\slash and 50x offXsale',${T("05")},NULL,0,NULL,NULL,NULL),
     ('m6','t1','${id("alice")}','hello encrypted',${T("06")},NULL,1,'CIPHER','dev1','{"k":1}'),
     ('m7','tx','${id("owner")}','hello other server',${T("07")},NULL,0,NULL,NULL,NULL),
     ('m8','th','${id("carol")}','hello in a thread',${T("08")},NULL,0,NULL,NULL,NULL),
     ('m9','t3','${id("carol")}','hello hello',${T("08")},NULL,0,NULL,NULL,NULL),
     ('m10','t3','${id("dave")}','quote "hel*lo" çağrı',${T("08")},NULL,0,NULL,NULL,NULL)`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,created_at) VALUES ('a1','m1','a.png','/u/a.png',3,'image/png',${T("01")}), ('a2','m1','b.png','/u/b.png',3,'image/png',${T("01")})`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,created_at) VALUES ('d1','${id("alice")}','${id("bob")}',${T("00")}), ('d2','${id("bob")}','${id("carol")}',${T("00")})`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content,created_at,encryption_version,ciphertext,sender_device_id,e2ee_metadata) VALUES
     ('dm1','d1','${id("bob")}','dm hello',${T("10")},0,NULL,NULL,NULL),
     ('dm2','d1','${id("alice")}',NULL,${T("11.123456")},1,'CT','devA','{"m":true}'),
     ('dm3','d2','${id("carol")}','not yours',${T("12")},0,NULL,NULL,NULL)`);
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url,created_at) VALUES ('da1','dm1','x.txt','/u/x.txt',${T("10")})`);

  // ------------------------------------------------------------ saved
  const S = "/api/users/me/saved";
  const post = (u, body) => call("POST", S, body, as(u));
  for (const body of ["", "{", "[]", "null", `{"message_id":5}`, `{"note":7,"message_id":"m1"}`, `{}`, `{"message_id":"m1","dm_message_id":"dm1"}`,
    `{"message_id":"m1"} trailing`, `{"MESSAGE_ID":"m1","note":"  \\r\\n  "}`]) {
    out[`saved create ${body}`] = sum(await post("bob", body));
  }
  out["saved create again"] = sum(await post("bob", `{"message_id":"m1","note":"other note"}`));
  out["saved note too long"] = sum(await post("bob", JSON.stringify({ message_id: "m2", note: "x".repeat(1001) })));
  out["saved note control"] = sum(await post("bob", JSON.stringify({ message_id: "m2", note: "a\u0007b" })));
  out["saved note bidi"] = sum(await post("bob", JSON.stringify({ message_id: "m2", note: "a\u202eb" })));
  out["saved missing message"] = sum(await post("bob", `{"message_id":"nope"}`));
  out["saved hidden channel"] = sum(await post("carol", `{"message_id":"m3"}`));
  out["saved non-member"] = sum(await post("dave", `{"message_id":"m1"}`));
  out["saved missing dm"] = sum(await post("bob", `{"dm_message_id":"nope"}`));
  out["saved foreign dm"] = sum(await post("alice", `{"dm_message_id":"dm3"}`));
  out["saved alice m3"] = sum(await post("alice", JSON.stringify({ message_id: "m3", note: " \tsecret\n note\t " })));
  out["saved alice dm2"] = sum(await post("alice", `{"dm_message_id":"dm2","note":null}`));
  out["saved alice m6"] = sum(await post("alice", `{"message_id":"m6"}`));
  out["saved alice m8 thread"] = sum(await post("alice", `{"message_id":"m8"}`));
  out["saved alice m2"] = sum(await post("alice", `{"message_id":"m2"}`));
  out["saved bob dm1"] = sum(await post("bob", `{"dm_message_id":"dm1","note":"dm note"}`));
  // Equal creation times: the id breaks the tie (ids made predictable).
  q(`UPDATE saved_messages SET id='alice-'||coalesce(message_id,dm_message_id) WHERE user_id='${id("alice")}'`);
  q(`UPDATE saved_messages SET created_at=${T("30")} WHERE user_id='${id("alice")}'`);
  q(`UPDATE saved_messages SET created_at=${T("31")} WHERE user_id='${id("alice")}' AND message_id='m2'`);
  const alicePages = [];
  for (const query of ["", "?limit=2", "?limit=abc", "?limit=0", "?limit=-3", "?limit=100", "?limit=1&before=nope"]) {
    out[`saved list ${query}`] = sum(await call("GET", S + query, undefined, as("alice")));
  }
  let before = "";
  for (let i = 0; i < 6; i++) {
    const r = await call("GET", `${S}?limit=2${before ? `&before=${before}` : ""}`, undefined, as("alice"));
    alicePages.push(sum(r));
    if (!r.json?.data?.has_more) break;
    before = r.json.data.next_before;
  }
  out["saved alice pages"] = alicePages;
  out["saved ids alice"] = sum(await call("GET", `${S}/ids`, undefined, as("alice")));
  out["saved ids dave"] = sum(await call("GET", `${S}/ids`, undefined, as("dave")));
  // Alice loses t2 and t1: her rows there turn into stubs.
  q(`DELETE FROM user_roles WHERE user_id='${id("alice")}' AND role_id='seer'`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t1','every',0,${READ})`);
  await settle();
  out["saved list after loss"] = sum(await call("GET", S, undefined, as("alice")));
  const aliceM3 = q(`SELECT id FROM saved_messages WHERE user_id='${id("alice")}' AND message_id='m3'`);
  const aliceDm2 = q(`SELECT id FROM saved_messages WHERE user_id='${id("alice")}' AND dm_message_id='dm2'`);
  for (const [name, sid, body] of [["bad body", aliceM3, "{"], ["note type", aliceM3, `{"note":1}`], ["stub", aliceM3, `{"note":"still"}`],
    ["dm", aliceDm2, `{"note":"  dm  "}`], ["clear", aliceDm2, `{}`], ["missing", "nope", `{"note":"x"}`], ["too long", aliceDm2, JSON.stringify({ note: "y".repeat(1001) })]]) {
    out[`saved update ${name}`] = sum(await call("PATCH", `${S}/${sid}`, body, as("alice")));
  }
  out["saved update foreign"] = sum(await call("PATCH", `${S}/${aliceDm2}`, `{"note":"x"}`, as("bob")));
  out["saved delete foreign"] = sum(await call("DELETE", `${S}/${aliceDm2}`, undefined, as("bob")));
  out["saved delete"] = sum(await call("DELETE", `${S}/${aliceDm2}`, undefined, as("alice")));
  out["saved delete again"] = sum(await call("DELETE", `${S}/${aliceDm2}`, undefined, as("alice")));
  q(`DELETE FROM channel_permissions WHERE channel_id='t1'`);
  await settle();
  // The 500-row cap.
  q(`INSERT INTO messages(id,channel_id,user_id,content,created_at) SELECT 'bulk'||g,'t3','${id("carol")}','bulk',${T("40")} FROM generate_series(1,499) g`);
  q(`INSERT INTO saved_messages(id,user_id,message_id,created_at) SELECT 'sv'||g,'${id("carol")}','bulk'||g,${T("40")} FROM generate_series(1,499) g`);
  out["saved 500th"] = sum(await post("carol", `{"message_id":"m9"}`));
  out["saved 501st"] = sum(await post("carol", `{"message_id":"m8"}`));
  out["saved 501st existing"] = sum(await post("carol", `{"message_id":"m9"}`));
  out["saved carol first page"] = sum(await call("GET", `${S}?limit=3`, undefined, as("carol")));
  q(`DELETE FROM saved_messages WHERE user_id='${id("carol")}'; DELETE FROM messages WHERE id LIKE 'bulk%'`);
  out["saved no token"] = sum(await call("GET", S));
  out["saved rows"] = rows(`SELECT user_id, coalesce(message_id,'-'), coalesce(dm_message_id,'-'), coalesce(note,'NULL') FROM saved_messages ORDER BY 1,2,3`).split("\n").sort();

  // ------------------------------------------------------------ reminders
  const R = "/api/users/me/reminders";
  const iso = (ms) => new Date(ms).toISOString();
  const day = 86400e3;
  const future = Math.floor(Date.now() / 1000) * 1000 + 3 * day;
  const due = iso(future + 789); // a fraction: stored to the second
  const dueUTC = iso(future).replace(".000Z", "Z");
  const rem = (u, body, qs = "") => call("POST", R + qs, typeof body === "string" ? body : JSON.stringify(body), as(u));
  const ch = (extra) => ({ source_kind: "channel", server_id: "s1", channel_id: "t1", message_id: "m1", due_at: due, ...extra });
  const dmr = (extra) => ({ source_kind: "dm", channel_id: "d1", message_id: "dm1", due_at: due, ...extra });
  out["rem list empty"] = sum(await call("GET", R, undefined, as("bob")));
  out["rem list mismatch"] = sum(await call("GET", `${R}?expected_user_id=someone`, undefined, as("bob")));
  out["rem list match"] = sum(await call("GET", `${R}?expected_user_id=${id("bob")}`, undefined, as("bob")));
  out["rem create mismatch"] = sum(await rem("bob", ch(), "?expected_user_id=x"));
  for (const [name, body] of [["empty", ""], ["bad json", "{"], ["array", "[]"], ["due type", `{"due_at":5}`], ["server type", `{"server_id":5}`]]) {
    out[`rem create ${name}`] = sum(await rem("bob", body));
  }
  const cases = [
    ["request id bad", ch({ request_id: "not-a-uuid" })],
    ["request id nil", ch({ request_id: "00000000-0000-0000-0000-000000000000" })],
    ["request id braces", ch({ request_id: "{11111111-2222-3333-4444-555555555555}" })],
    ["request id urn", ch({ request_id: "urn:uuid:11111111-2222-3333-4444-555555555555" })],
    ["request id no dashes", ch({ request_id: "11111111222233334444555555555555" })],
    ["due bad", ch({ due_at: "tomorrow" })],
    ["due date only", ch({ due_at: "2030-01-01" })],
    ["due past", ch({ due_at: "2020-01-01T00:00:00Z" })],
    ["due too far", ch({ due_at: iso(Date.now() + 400 * day) })],
    ["due lowercase", ch({ due_at: due.replace("T", "t").replace("Z", "z") })],
    ["no channel", ch({ channel_id: "" })],
    ["no message", ch({ message_id: "" })],
    ["no server", ch({ server_id: undefined })],
    ["empty server", ch({ server_id: "" })],
    ["missing message", ch({ message_id: "nope" })],
    ["message elsewhere", ch({ channel_id: "t2" })],
    ["wrong server", ch({ server_id: "s2", channel_id: "tx", message_id: "m7" })],
    ["server mismatch", ch({ server_id: "s2" })],
    ["dm with server", dmr({ server_id: "s1" })],
    ["dm with empty server", dmr({ server_id: "" })],
    ["dm missing", dmr({ message_id: "nope" })],
    ["dm elsewhere", dmr({ channel_id: "d2" })],
    ["bad kind", ch({ source_kind: "group" })],
    ["no kind", ch({ source_kind: undefined })],
  ];
  for (const [name, body] of cases) out[`rem create ${name}`] = sum(await rem("bob", body));
  out["rem create dm foreign"] = sum(await rem("alice", dmr({ channel_id: "d2", message_id: "dm3" })));
  out["rem create hidden"] = sum(await rem("carol", ch({ channel_id: "t2", message_id: "m3" })));
  out["rem create non-member"] = sum(await rem("dave", ch()));
  const c1 = await rem("bob", ch({ request_id: "AAAAAAAA-bbbb-4ccc-8ddd-eeeeeeeeeeee" }));
  out["rem create channel"] = [...sum(c1), c1.json?.data?.due_at === dueUTC];
  out["rem replay"] = sum(await rem("bob", ch({ request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", due_at: iso(future) })));
  out["rem replay other due"] = sum(await rem("bob", ch({ request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", due_at: iso(future + 5000) })));
  out["rem replay other message"] = sum(await rem("bob", ch({ request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", message_id: "m2" })));
  out["rem replay bad due"] = sum(await rem("bob", ch({ request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", due_at: "x" })));
  out["rem same token other user"] = sum(await rem("alice", ch({ request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee" })));
  const offsetDue = new Date(future + day).toISOString().replace("Z", "").replace(/\.\d+$/, "");
  const c2 = await rem("bob", dmr({ due_at: `${offsetDue}+03:00`, server_id: null }));
  out["rem create dm offset"] = [...sum(c2), c2.json?.data?.due_at === iso(future + day - 3 * 3600e3).replace(".000Z", "Z")];
  const c3 = await rem("bob", ch({ message_id: "m2", due_at: iso(future - day) }));
  out["rem create plain"] = sum(c3);
  out["rem list"] = sum(await call("GET", R, undefined, as("bob")));
  const rid = c3.json?.data?.id;
  out["rem update bad body"] = sum(await call("PATCH", `${R}/${rid}`, "{", as("bob")));
  out["rem update bad due"] = sum(await call("PATCH", `${R}/${rid}`, `{"due_at":"soon"}`, as("bob")));
  out["rem update past"] = sum(await call("PATCH", `${R}/${rid}`, `{"due_at":"2001-01-01T00:00:00Z"}`, as("bob")));
  out["rem update missing"] = sum(await call("PATCH", `${R}/nope`, JSON.stringify({ due_at: due }), as("bob")));
  out["rem update foreign"] = sum(await call("PATCH", `${R}/${rid}`, JSON.stringify({ due_at: due }), as("alice")));
  const u1 = await call("PATCH", `${R}/${rid}`, JSON.stringify({ due_at: iso(future + 2 * day + 1) }), as("bob"));
  out["rem update"] = [...sum(u1), u1.json?.data?.due_at === iso(future + 2 * day).replace(".000Z", "Z")];
  out["rem update mismatch"] = sum(await call("PATCH", `${R}/${rid}?expected_user_id=x`, JSON.stringify({ due_at: due }), as("bob")));
  out["rem cancel foreign"] = sum(await call("DELETE", `${R}/${rid}`, undefined, as("alice")));
  out["rem cancel"] = sum(await call("DELETE", `${R}/${rid}`, undefined, as("bob")));
  out["rem cancel again"] = sum(await call("DELETE", `${R}/${rid}`, undefined, as("bob")));
  out["rem update cancelled"] = sum(await call("PATCH", `${R}/${rid}`, JSON.stringify({ due_at: due }), as("bob")));
  out["rem list after"] = sum(await call("GET", R, undefined, as("bob")));
  // The delivery worker: past-due rows written behind the API's back, one
  // per source kind, plus a cancelled and a future one that must stay.
  q(`INSERT INTO message_reminders(id,user_id,source_kind,server_id,channel_id,message_id,due_at,status,created_at,updated_at) VALUES
     ('due-channel','${id("alice")}','channel','s1','t1','m1',${T("50")},'scheduled',${T("50")},${T("50")}),
     ('due-dm','${id("alice")}','dm',NULL,'d1','dm1',${T("51")},'scheduled',${T("50")},${T("50")}),
     ('due-cancelled','${id("alice")}','channel','s1','t1','m2',${T("52")},'cancelled',${T("50")},${T("50")}),
     ('due-later','${id("alice")}','channel','s1','t1','m2',now() + interval '1 hour','scheduled',${T("50")},${T("50")})`);
  let delivered = "";
  for (let i = 0; i < 40; i++) {
    delivered = q(`SELECT count(*) FROM message_reminders WHERE id LIKE 'due-%' AND status='delivered'`);
    if (delivered === "2") break;
    await sleep(1000);
  }
  await sleep(500);
  out["worker delivered"] = delivered;
  out["worker reminders"] = rows(`SELECT r.id, r.status, r.notification_id IS NOT NULL, r.delivered_at IS NOT NULL, r.delivered_at = r.updated_at,
    r.delivered_at = date_trunc('second', r.delivered_at), r.delivered_at = n.created_at
    FROM message_reminders r LEFT JOIN notifications n ON n.id = r.notification_id WHERE r.id LIKE 'due-%' ORDER BY r.id`);
  out["worker notifications"] = rows(`SELECT n.user_id, n.kind, coalesce(n.actor_id,'NULL'), coalesce(n.server_id,'NULL'), coalesce(n.channel_id,'NULL'),
    coalesce(n.message_id,'NULL'), coalesce(n.dm_channel_id,'NULL'), n.payload, n.read_at IS NULL, length(n.id)
    FROM notifications n JOIN message_reminders r ON r.notification_id = n.id ORDER BY r.id`);
  out["worker list"] = sum(await call("GET", R, undefined, as("alice")));

  // ------------------------------------------------------------ search
  const F = (u, qs) => call("GET", `/api/servers/s1/search${qs}`, undefined, as(u));
  for (const [name, u, qs] of [
    ["no q", "owner", ""], ["empty q", "owner", "?q="], ["blank q", "owner", "?q=%20%20"], ["tab q", "owner", "?q=%09"],
    ["long q", "owner", `?q=${encodeURIComponent("é".repeat(51))}`], ["100 bytes", "owner", `?q=${"a".repeat(100)}`],
    ["short words", "owner", "?q=hi%20ab"], ["owner hello", "owner", "?q=hello"], ["alice hello", "alice", "?q=hello"],
    ["carol hello", "carol", "?q=HELLO"], ["carol t2", "carol", "?q=hello&channel_id=t2"], ["alice t3", "alice", "?q=hello&channel_id=t3"],
    ["owner tx", "owner", "?q=hello&channel_id=tx"], ["owner thread", "owner", "?q=hello&channel_id=th"], ["carol thread", "carol", "?q=hello&channel_id=th"],
    ["missing channel", "carol", "?q=hello&channel_id=nope"], ["two words", "owner", "?q=hello%20again"], ["percent", "owner", "?q=50%25"],
    ["underscore", "owner", "?q=off_sale"], ["backslash", "owner", "?q=back%5Cslash"], ["quotes", "owner", "?q=%22hel*lo%22"],
    ["stripped short", "owner", "?q=%22h*%22"], ["unicode", "owner", "?q=%C3%A7a%C4%9Fr%C4%B1"], ["upper unicode", "owner", "?q=%C3%87A%C4%9ERI"],
    ["page", "owner", "?q=hello&limit=2&offset=1"], ["limit 0", "owner", "?q=hello&limit=0"], ["limit big", "owner", "?q=hello&limit=1000"],
    ["limit bad", "owner", "?q=hello&limit=x&offset=y"], ["offset negative", "owner", "?q=hello&offset=-4"], ["offset past", "owner", "?q=hello&offset=50"],
    ["encrypted only", "owner", "?q=encrypted"], ["non-member", "dave", "?q=hello"], ["unknown server", "owner", "?q=hello"],
  ]) {
    out[`search ${name}`] = sum(name === "unknown server" ? await call("GET", "/api/servers/nope/search?q=hello", undefined, as(u)) : await F(u, qs));
  }
  // A deleted author: the join finds no user.
  q(`SET session_replication_role = replica; INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES ('m11','t1','ghost','hello from nobody',${T("20")})`);
  out["search ghost"] = sum(await F("owner", "?q=nobody"));
  // Alice without any readable channel.
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t1','every',0,${VIEW}), ('t3','every',0,${VIEW})`);
  await settle();
  out["search none readable"] = sum(await F("alice", "?q=hello"));

  // ------------------------------------------------------------ link previews
  const L = (u, url) => call("GET", url === undefined ? "/api/link-preview" : `/api/link-preview?url=${encodeURIComponent(url)}`, undefined, as(u));
  // A local listener that would answer, to prove nothing reaches it.
  let hits = 0;
  const trap = createServer((s) => { hits++; s.destroy(); });
  await new Promise((r) => trap.listen(0, "127.0.0.1", r));
  const trapPort = trap.address().port;
  q(`INSERT INTO link_previews(url,title,description,image_url,site_name,favicon_url,fetched_at,error) VALUES
     ('https://cached.example/page','Cached <title> & "q"','Desc é \u2028',NULL,'Site','https://cached.example/favicon.ico',now() - interval '1 hour',0),
     ('https://www.youtube.com/watch?v=abc','A video','Someone','https://i.ytimg.com/x.jpg','YouTube','https://www.youtube.com/favicon.ico',now() - interval '23 hours',0),
     ('https://failed.example/','',NULL,NULL,NULL,NULL,now() - interval '30 seconds',1),
     ('http://127.0.0.1:${trapPort}/old','Old',NULL,NULL,NULL,NULL,now() - interval '25 hours',0),
     ('http://127.0.0.1/failed','',NULL,NULL,NULL,NULL,now() - interval '2 minutes',1)`);
  for (const [name, url] of [
    ["missing", undefined], ["empty", ""], ["no scheme", "example.com/x"], ["ftp", "ftp://example.com/"], ["user info", "https://u:p@example.com/"],
    ["no host", "https:///path"], ["bad host", "http://[::1/"], ["bad escape", "https://example.com/%zz"], ["space host", "https://exa mple.com/"],
    ["too long", `https://example.com/${"a".repeat(4100)}`], ["javascript", "javascript:alert(1)"], ["mailto", "mailto:a@b.c"],
    ["cached", "https://cached.example/page"], ["cached case and fragment", "https://CACHED.EXAMPLE/page#top"], ["cached other path", "http://127.0.0.1/FAILED"],
    ["youtube cached", "https://www.youtube.com/watch?v=abc"], ["failed cached", "https://failed.example/"],
    ["expired loopback port", `http://127.0.0.1:${trapPort}/old`], ["failure expired loopback", "http://127.0.0.1/failed"],
    ["loopback", "http://127.0.0.1/"], ["localhost", "http://localhost/"], ["mapped v6", "http://[::ffff:127.0.0.1]/"], ["v6 loopback", "https://[::1]/"],
    ["private", "http://10.0.0.1/"], ["metadata", "http://169.254.169.254/latest/meta-data"], ["cgnat", "https://100.64.0.1/"],
    ["unspecified", "http://0.0.0.0/"], ["port 8080", "http://127.0.0.1:8080/"], ["port 443 on http", "http://127.0.0.1:443/"],
  ]) {
    out[`preview ${name}`] = sum(await L("bob", url));
  }
  out["preview no token"] = sum(await call("GET", "/api/link-preview?url=https%3A%2F%2Fcached.example%2Fpage"));
  out["preview trap hits"] = hits;
  trap.close();
  out["preview rows"] = rows(`SELECT url, coalesce(title,'NULL'), error FROM link_previews ORDER BY url`).replaceAll(`:${trapPort}/`, ":TRAP/");
  // Go writes its per-minute runtime_telemetry rollup (not this domain).
  out.tables = h.tables().replace(/runtime_telemetry=\d+/, "runtime_telemetry=*");
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
