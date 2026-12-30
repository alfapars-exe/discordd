// Where the server prints or cuts by its local time (Go's time.Local), and
// where it does not, with the zone kept in the summary:
// - a message edit answers with the in-memory clock in the local zone, while
//   the stored time read back (list, message_update) is UTC;
// - checks.account_asset_cleanup in /api/health carries local times;
// - an emoji's created_at is read from the database and is UTC;
// - the metrics history cutoff is the local wall clock compared as UTC, so
//   on a machine east of UTC a period is that much shorter.
// The summary names each zone ("Z" or "+hh:mm") and says whether it is the
// machine's own; run it on a machine that is not in UTC for it to tell the
// two apart.
// Usage: node contract/parity/localtime.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const minutes = -new Date().getTimezoneOffset();
const machine = minutes === 0 ? "Z" : `${minutes < 0 ? "-" : "+"}${String(Math.floor(Math.abs(minutes) / 60)).padStart(2, "0")}:${String(Math.abs(minutes) % 60).padStart(2, "0")}`;
// A time as its zone, whether that is the machine's zone, whether the
// instant is the present, and whether the fraction is Go's (no trailing zero).
const time = (s) => {
  const m = typeof s === "string" && s.match(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?(Z|[+-]\d\d:\d\d)$/);
  if (!m) return { not_a_time: s ?? null };
  return { zone: m[2], machine_zone: m[2] === machine, utc: m[2] === "Z", now: Math.abs(Date.parse(s.replace(/(\.\d{3})\d+/, "$1")) - Date.now()) < 120000,
    fraction: m[1] === undefined ? "none" : m[1].endsWith("0") ? "trailing zero" : "ok" };
};
const send = (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));

const out = { machine_is_utc: minutes === 0 };
try {
  await h.register(["owner", "root"]);
  const id = (u) => users[u].id;
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Main','${id("owner")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
     ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11) | (1 << 5)},1,0,0), ('owner1','s1','Owner','#FF0000',9,512,0,1,1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'), ('${id("owner")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0)`);

  // ---- a message edit
  const created = await send("POST", "/api/servers/s1/channels/t1/messages", { content: "first" }, "owner");
  const mid = created.json?.data?.id;
  out.create = { status: created.status, created_at: time(created.json?.data?.created_at), edited_at: created.json?.data?.edited_at ?? null };
  const edited = await send("PATCH", `/api/servers/s1/messages/${mid}`, { content: "second" }, "owner");
  out.edit = { status: edited.status, edited_at: time(edited.json?.data?.edited_at), created_at: time(edited.json?.data?.created_at) };
  // The same instant, as stored: the answer's time and the row agree to the
  // microsecond, and the list prints the row in UTC.
  const stored = q(`SELECT to_char(edited_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US') FROM messages WHERE id='${mid}'`);
  const answered = edited.json?.data?.edited_at ?? "";
  const micros = (s) => { const m = s.match(/^(.*T\d\d:\d\d:\d\d)(?:\.(\d+))?(Z|[+-]\d\d:\d\d)$/); return m ? Date.parse(`${m[1]}${m[3]}`) * 1000 + Number((m[2] ?? "").padEnd(9, "0").slice(0, 6)) : null; };
  out.editStoredSameInstant = micros(answered) === micros(`${stored}Z`);
  const list = await send("GET", "/api/servers/s1/channels/t1/messages", undefined, "owner");
  const listed = (list.json?.data?.messages ?? list.json?.data ?? []).find?.((m) => m.id === mid);
  out.list = { status: list.status, edited_at: time(listed?.edited_at), created_at: time(listed?.created_at) };
  const again = await send("PATCH", `/api/servers/s1/messages/${mid}`, { content: "third" }, "owner");
  out.editAgain = { status: again.status, edited_at: time(again.json?.data?.edited_at) };

  // ---- the cleanup status (the first pass ran at start)
  await sleep(1500);
  const health = await call("GET", "/api/health");
  const cleanup = health.json?.checks?.account_asset_cleanup ?? health.json?.data?.checks?.account_asset_cleanup ?? null;
  out.cleanup = cleanup === null ? health.text.slice(0, 300) : { ...cleanup, last_checked_at: time(cleanup.last_checked_at), last_success_at: time(cleanup.last_success_at) };

  // ---- an emoji's created_at
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url) VALUES ('e1','s1','wave','Wave',0,'/api/uploads/e1.png')`);
  const emojis = await send("GET", "/api/servers/s1/emojis", undefined, "owner");
  const emoji = (emojis.json?.data?.emojis ?? emojis.json?.data ?? []).find?.((e) => e.id === "e1");
  out.emoji = { status: emojis.status, created_at: time(emoji?.created_at) };

  // ---- the metrics history cutoff: one row every hour around a day ago
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed) VALUES ('lk1','ws://127.0.0.1:1','k','s',1)`);
  q(`INSERT INTO livekit_metrics_history(instance_id,room_count,collected_at)
     SELECT 'lk1', k, now() - make_interval(hours => k) + interval '30 minutes' FROM generate_series(1, 40) k`);
  q(`INSERT INTO livekit_metrics_history(instance_id,room_count,collected_at)
     SELECT 'lk1', 0, now() - make_interval(hours => 24 * 7 + k) + interval '30 minutes' FROM generate_series(-12, 12) k`);
  for (const period of ["24h", "7d"]) {
    const r = await send("GET", `/api/admin/livekit-instances/lk1/metrics/history?period=${period}`, undefined, "root");
    // The summary counts the rows after the cutoff; its peak_rooms is the
    // oldest of them (room_count is the row's age in hours): 24 hours back
    // less the zone's offset.
    const d = r.json?.data ?? {};
    out[`history_${period}`] = { status: r.status, sample_count: d.sample_count ?? null, peak_rooms: d.peak_rooms ?? null, text: d.sample_count === undefined ? r.text.slice(0, 200) : undefined };
  }
  const bad = await send("GET", `/api/admin/livekit-instances/lk1/metrics/history?period=${encodeURIComponent("1\u0378y\u00ad")}`, undefined, "root");
  out.history_bad_period = [bad.status, bad.json?.error ?? bad.text];
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
