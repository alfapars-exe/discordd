// Server events on a fresh database: create (field limits, the time window,
// Go's lenient RFC 3339 forms, PostgreSQL's microsecond rounding, linked
// channels and their permissions, strict bodies and the 16 KiB limit with
// and without a Content-Length), list paging, get with the channel redacted
// for a viewer who cannot read it, compare-and-swap update and cancel, and
// RSVPs. Times the server takes from its clock are masked. Run once per
// server and diff.
// Usage: node contract/parity/server-events.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const ISO = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$/;
const mask = (v) => {
  if (Array.isArray(v)) return v.map(mask);
  if (v && typeof v === "object") {
    return Object.fromEntries(Object.entries(v).map(([k, x]) =>
      [k, (k === "created_at" || k === "updated_at") ? (ISO.test(x) ? "T" : `bad:${x}`) : mask(x)]));
  }
  return v;
};
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? null : mask(JSON.parse(anon(JSON.stringify(r.json.data)))))];

// A body sent without a Content-Length (chunked).
const chunked = async (path, text, u) => {
  const enc = new TextEncoder().encode(text);
  const stream = new ReadableStream({
    start(c) {
      for (let i = 0; i < enc.length; i += 4096) c.enqueue(enc.slice(i, i + 4096));
      c.close();
    },
  });
  const r = await fetch(`http://127.0.0.1:${port}${path}`, {
    method: "POST", body: stream, duplex: "half", headers: { "Content-Type": "application/json", ...as(u) },
  });
  const t = await r.text();
  let json = null; try { json = JSON.parse(t); } catch {}
  return sum({ status: r.status, json, text: t });
};

const out = {};
try {
  await h.register(["owner", "mgr", "alice", "bob"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','One','${id("owner")}',${T}), ('s2','Two','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),('s1','${id("mgr")}'),('s1','${id("alice")}'),('s2','${id("owner")}'),('s2','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('e1','s1','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o1','s1','Owner','#E74C3C',100,1073741823,0,1,0,${T}),
     ('m1','s1','Events','#000000',50,${6144 | (1 << 23)},0,0,0,${T}),
     ('e2','s2','everyone','#99AAB5',1,6144,1,0,1,${T}), ('o2','s2','Owner','#E74C3C',100,1073741823,0,1,0,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','o1','s1'),('${id("mgr")}','e1','s1'),('${id("mgr")}','m1','s1'),
     ('${id("alice")}','e1','s1'),('${id("owner")}','o2','s2'),('${id("bob")}','e2','s2')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('c1','s1','general','text',0,${T}), ('c2','s1','staff','text',1,${T}), ('x1','s2','elsewhere','text',0,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('c2','e1',0,4096)`);
  q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at,status,version) VALUES
     ('past1','s1','${id("owner")}','Past',TIMESTAMPTZ '2026-01-01 00:00:00+00','scheduled',1),
     ('ev2','s2','${id("owner")}','Elsewhere',TIMESTAMPTZ '2027-02-01 00:00:00+00','scheduled',1)`);

  const ev = "/api/servers/s1/events";
  const post = async (body, u = "owner", path = ev) => sum(await call("POST", path, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const base = { name: "Base", starts_at: "2027-03-01T10:00:00Z" };

  // ---- create
  out.cBasic = await post({ name: "  Game night ", description: " desc <b> ", starts_at: " 2027-03-01T13:00:00.123456789+03:00 " });
  out.cFull = await post({ name: "Full", description: "", starts_at: "2027-03-02T10:00:00Z", ends_at: "2027-03-02T12:30:00.5Z", channel_id: " c1 " });
  out.cPrivate = await post({ name: "Staff", starts_at: "2027-03-03T10:00:00Z", channel_id: "c2" });
  out.cMgrPrivate = await post({ name: "Nope", starts_at: "2027-03-03T10:00:00Z", channel_id: "c2" }, "mgr");
  out.cMgr = await post({ name: "Mgr", starts_at: "2027-03-04T10:00:00Z", channel_id: "c1" }, "mgr");
  out.cOtherChannel = await post({ ...base, channel_id: "x1" });
  out.cMissingChannel = await post({ ...base, channel_id: "nope" });
  out.cBlankChannel = await post({ ...base, channel_id: "  " });
  out.cNullChannel = await post({ name: "NullChannel", starts_at: "2027-03-05T10:00:00Z", channel_id: null, ends_at: null });
  out.cPast = await post({ ...base, starts_at: "2020-01-01T00:00:00Z" });
  out.cFar = await post({ ...base, starts_at: "2028-12-31T00:00:00Z" });
  out.cEndBefore = await post({ ...base, ends_at: "2027-03-01T09:00:00Z" });
  out.cEndEqual = await post({ ...base, ends_at: "2027-03-01T10:00:00Z" });
  out.cEndRounds = await post({ ...base, ends_at: "2027-03-01T10:00:00.0000001Z" });
  out.cEndFar = await post({ ...base, ends_at: "9999-12-31T23:59:59-01:00" });
  out.cHour1 = await post({ name: "Hour1", starts_at: "2027-03-06T9:00:00,25Z" });
  out.cOffset24 = await post({ name: "Offset24", starts_at: "2027-03-07T10:00:00+24:00" });
  out.cLower = await post({ ...base, starts_at: "2027-03-01t10:00:00z" });
  out.cNoZone = await post({ ...base, starts_at: "2027-03-01T10:00:00" });
  out.cDate = await post({ ...base, starts_at: "2027-03-01" });
  out.cFeb29 = await post({ ...base, starts_at: "2027-02-29T10:00:00Z" });
  out.cNoName = await post({ name: "   ", starts_at: base.starts_at });
  out.cName100 = await post({ name: "ğ".repeat(100), starts_at: "2027-03-08T10:00:00Z" });
  out.cName101 = await post({ ...base, name: "a".repeat(101) });
  out.cDesc2000 = await post({ name: "Desc", description: "ç".repeat(2000), starts_at: "2027-03-09T10:00:00Z" });
  out.cDesc2001 = await post({ ...base, description: "a".repeat(2001) });
  out.cUnknown = await post({ ...base, extra: 1 });
  out.cCaseKeys = await post(`{"NAME":"Case","Starts_At":"2027-03-10T10:00:00Z"}`);
  out.cTrailing = await post(`${JSON.stringify(base)} {}`);
  out.cTrailingWs = await post(`${JSON.stringify({ name: "Ws", starts_at: "2027-03-11T10:00:00Z" })} \n\t `);
  out.cTypeErr = await post(`{"name":5,"starts_at":"2027-03-01T10:00:00Z"}`);
  out.cNull = await post("null");
  out.cEmpty = await post("");
  out.cSyntax = await post("{");
  out.cArray = await post("[]");
  out.cMember = await post(base, "alice");
  out.cExpectedBad = await post(base, "owner", `${ev}?expected_user_id=someone`);
  out.cExpectedTwice = await post(base, "owner", `${ev}?expected_user_id=${id("owner")}&expected_user_id=${id("owner")}`);
  out.cExpectedOk = await post({ name: "Expected", starts_at: "2027-03-12T10:00:00Z" }, "owner", `${ev}?expected_user_id=${id("owner")}`);
  const pad = (s, n) => s + " ".repeat(n - s.length);
  out.cDeclaredBig = await post(pad(JSON.stringify(base), 16385));
  out.cDeclaredLimit = await post(pad(JSON.stringify({ name: "Limit", starts_at: "2027-03-13T10:00:00Z" }), 16384));
  out.cChunkedBigValue = await chunked(ev, JSON.stringify({ ...base, description: "a".repeat(17000) }), "owner");
  out.cChunkedWsAfter = await chunked(ev, pad(JSON.stringify(base), 17000), "owner");
  out.cChunkedWsOnly = await chunked(ev, " ".repeat(17000), "owner");
  out.cChunkedStrAtEdge = await chunked(ev, `"${"a".repeat(16382)}"${" ".repeat(100)}`, "owner");
  out.cChunkedNumAtEdge = await chunked(ev, `${"1".repeat(16384)} `, "owner");
  out.cChunkedSyntax = await chunked(ev, `{"name":}${" ".repeat(17000)}`, "owner");
  out.cChunkedSmall = await chunked(ev, JSON.stringify({ name: "Chunked", starts_at: "2027-03-14T10:00:00Z" }), "owner");

  // ---- list and get
  const list = async (qs = "", u = "alice") => sum(await call("GET", `${ev}${qs}`, undefined, as(u)));
  out.lAlice = await list();
  out.lMgr = await list("", "mgr");
  out.lOwner = await list("", "owner");
  const all = (await call("GET", `${ev}?limit=100`, undefined, as("owner"))).json.data.events;
  out.lLimit2 = await list("?limit=2");
  out.lAfter = await list(`?limit=2&before_id=${all[1].id}`);
  out.lAfterSpaced = await list(`?limit=1&before_id=%20${all[1].id}%20`);
  out.lAfterMissing = await list("?before_id=nope");
  out.lAfterLong = await list(`?before_id=${"a".repeat(129)}`);
  out.lAfterBadUtf8 = await list("?before_id=%FF");
  out.lLimit0 = await list("?limit=0");
  out.lLimit101 = await list("?limit=101");
  out.lLimitPlus = await list("?limit=%2B3");
  out.lLimitWord = await list("?limit=abc");
  out.lLimitEmpty = await list("?limit=");
  out.lLimitTwice = await list("?limit=1&limit=2");
  out.lOutsider = await list("", "bob");
  out.lExpectedLong = await list(`?expected_user_id=${"a".repeat(129)}`);
  out.lOtherServer = sum(await call("GET", "/api/servers/s2/events", undefined, as("bob")));
  const byName = Object.fromEntries(all.map((e) => [e.name, e.id]));
  const get = async (eid, u = "alice") => sum(await call("GET", `${ev}/${eid}`, undefined, as(u)));
  out.gPrivateAlice = await get(byName.Staff);
  out.gPrivateOwner = await get(byName.Staff, "owner");
  out.gMissing = await get("nope");
  out.gOtherServer = await get("ev2");
  out.gLong = await get("a".repeat(129));
  out.gBlank = await get("%20");
  // An escaped id is unescaped before the lookup; one that unescapes to
  // invalid UTF-8 reaches PostgreSQL, which refuses it.
  out.gEscaped = await get("%61b");
  out.gBadUtf8 = await get("%FF");

  // ---- update
  const patch = async (eid, body, u = "owner") => sum(await call("PATCH", `${ev}/${eid}`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const upd = { name: " Game night 2 ", description: "x", starts_at: "2027-04-01T08:00:00.987654321+02:00", ends_at: "2027-04-01T09:00:00Z", channel_id: "c2" };
  out.uOk = await patch(byName["Game night"], { ...upd, expected_version: 1 });
  out.uOkAlice = await get(byName["Game night"]);
  out.uStale = await patch(byName["Game night"], { ...upd, expected_version: 1 });
  out.uNoVersion = await patch(byName["Game night"], upd);
  out.uVersionFloat = await patch(byName["Game night"], `{"name":"a","starts_at":"2027-04-01T08:00:00Z","expected_version":2.0}`);
  out.uVersionStr = await patch(byName["Game night"], `{"name":"a","starts_at":"2027-04-01T08:00:00Z","expected_version":"2"}`);
  out.uMissing = await patch("nope", { ...upd, expected_version: 1 });
  out.uBadTime = await patch(byName["Game night"], { ...upd, starts_at: "soon", expected_version: 2 });
  out.uBadChannel = await patch(byName["Game night"], { ...upd, channel_id: "x1", expected_version: 2 });
  out.uMgrPrivate = await patch(byName.Mgr, { name: "Mgr", starts_at: "2027-03-04T10:00:00Z", channel_id: "c2", expected_version: 1 }, "mgr");
  out.uMgr = await patch(byName.Mgr, { name: "Mgr 2", starts_at: "2027-03-04T11:00:00Z", expected_version: 1 }, "mgr");
  out.uMember = await patch(byName.Mgr, { ...upd, expected_version: 2 }, "alice");
  out.uLongId = await patch("a".repeat(129), { ...upd, expected_version: 1 });

  // ---- cancel
  const cancel = async (eid, body, u = "owner") => sum(await call("POST", `${ev}/${eid}/cancel`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  out.kOk = await cancel(byName.Full, { expected_version: 1 });
  out.kAgain = await cancel(byName.Full, { expected_version: 2 });
  out.kStale = await cancel(byName.Hour1, { expected_version: 5 });
  out.kZero = await cancel(byName.Hour1, { expected_version: 0 });
  out.kEmpty = await cancel(byName.Hour1, {});
  out.kUnknown = await cancel(byName.Hour1, { expected_version: 1, why: "x" });
  out.kMissing = await cancel("nope", { expected_version: 1 });
  out.uCancelled = await patch(byName.Full, { ...upd, expected_version: 2 });

  // ---- RSVP
  const rsvp = async (eid, body, u = "alice") => sum(await call("PUT", `${ev}/${eid}/rsvp`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  out.rYes = await rsvp(byName.Mgr, { interested: true });
  out.rYesAgain = await rsvp(byName.Mgr, { interested: true });
  out.rGetAlice = await get(byName.Mgr);
  out.rGetOwner = await get(byName.Mgr, "owner");
  out.rListAlice = await list("?limit=3");
  out.rNo = await rsvp(byName.Mgr, { interested: false });
  out.rNoAgain = await rsvp(byName.Mgr, { interested: false });
  out.rKeep = await rsvp(byName.Staff, { interested: true });
  out.rNull = await rsvp(byName.Mgr, { interested: null });
  out.rMissingField = await rsvp(byName.Mgr, {});
  out.rString = await rsvp(byName.Mgr, `{"interested":"true"}`);
  out.rCancelled = await rsvp(byName.Full, { interested: true });
  out.rCancelledNo = await rsvp(byName.Full, { interested: false });
  out.rPast = await rsvp("past1", { interested: true });
  out.rPastNo = await rsvp("past1", { interested: false });
  out.rMissing = await rsvp("nope", { interested: true });
  out.rOtherServer = await rsvp("ev2", { interested: true });
  out.rBadUtf8 = await rsvp("%FF", { interested: true });
  out.kBadUtf8 = await cancel("%FF", { expected_version: 1 });
  out.rOutsider = await rsvp(byName.Mgr, { interested: true }, "bob");

  out.events = anon(q(`SELECT name, length(description), 't' || (extract(epoch from starts_at)*1000000)::bigint, coalesce('t' || (extract(epoch from ends_at)*1000000)::bigint,'NULL'),
    coalesce(channel_id,'NULL'), status, version, creator_id, length(id) FROM server_events ORDER BY name`));
  out.rsvps = q(`SELECT e.name, count(r.user_id) FROM server_events e LEFT JOIN server_event_rsvps r ON r.event_id = e.id GROUP BY e.name ORDER BY e.name`);
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
