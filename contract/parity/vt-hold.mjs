import { open } from "./harness.mjs";
const [exe, port, nArg, poolArg] = process.argv.slice(2);
const N = +nArg; const h = await open(exe, port); const { q, users, as } = h; const out = {};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
try {
  await h.register(["alice", "bob"]);
  const a = users.alice.id, b = users.bob.id;
  q(`INSERT INTO users SELECT (jsonb_populate_record(u, jsonb_build_object('id','ux'||g,'username','ux'||g,'email',null))).* FROM users u, generate_series(1,${N}) g WHERE u.id='${a}';
   INSERT INTO dm_channels(id,user1_id,user2_id,status,initiated_by) SELECT 'd'||g, LEAST('ux'||g,'${b}'), GREATEST('ux'||g,'${b}'),'pending','ux'||g FROM generate_series(1,${N}) g;
   INSERT INTO notifications(id,user_id,kind,dm_channel_id,actor_id) SELECT 'n'||g,'${b}','dm_request','d'||g,'ux'||g FROM generate_series(1,${N}) g;`);
  await h.restart(poolArg ? { POSTGRES_MAX_OPEN_CONNS: poolArg } : {});
  const base = `http://127.0.0.1:${port}`; const t0 = Date.now();
  const one = (m, p, u) => fetch(base + p, { method: m, headers: { ...as(u), "Content-Type": "application/json" } }).then((r) => r.status, () => "no answer").then((s) => [s, Math.round((Date.now() - t0) / 1000)]);
  const all = Array.from({ length: N }, (_, i) => one("POST", `/api/dms/channels/d${i + 1}/accept`, "bob"));
  await sleep(1500);
  const read = one("GET", "/api/servers", "alice");
  const t = {}; for (const r of await Promise.all(all)) t[r] = (t[r] ?? 0) + 1;
  out.accepts = t; out.read = await read;
  out.after = await one("GET", "/api/servers", "alice");
  out.accepted = q("SELECT count(*) FROM dm_channels WHERE status='accepted'");
} catch (e) { out.error = String(e.stack || e); }
h.done(out);
