import { open } from "./harness.mjs";
const [exe, port, nArg] = process.argv.slice(2);
const N = +nArg; const h = await open(exe, port); const { q, call, users, as } = h; const out = {};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const J = (m, p, b, u) => call(m, p, b === undefined ? undefined : JSON.stringify(b), as(u));
try {
  const names = ["alice", "bob", "carol", "dave", "erin", "gina", "hal", "ian", "joe", "kim"].slice(0, 10);
  await h.register(names); const id = (u) => users[u].id;
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${names.slice(1).map((u, i) => `('f${i}','${id("alice")}','${id(u)}','accepted')`).join(",")}`);
  const g = await J("POST", "/api/group-dms", { name: "g", user_ids: names.slice(1).map(id) }, "alice");
  out.group = g.status; if (g.status >= 300) out.text = g.text; const gid = g.json?.data?.id;
  const sent = await J("POST", `/api/group-dms/${gid}/messages`, { content: "hello" }, "alice"); out.sent = sent.status; if (sent.status > 299) out.st = sent.text;
  const mid = sent.json?.data?.id ?? sent.json?.data?.message?.id;
  const t0 = Date.now();
  const one = (m, p, b, u) => fetch(`http://127.0.0.1:${port}${p}`, { method: m, body: b && JSON.stringify(b), signal: AbortSignal.timeout(40000), headers: { ...as(u), "Content-Type": "application/json" } }).then((r) => r.status, () => "no answer").then((s) => [s, Math.round((Date.now() - t0) / 1000)]);
  const t = {}; for (const r of await Promise.all(Array.from({ length: N }, (_, i) => one("POST", `/api/group-dms/${gid}/read`, { message_id: mid }, names[i % names.length])))) t[r] = (t[r] ?? 0) + 1;
  out.reads = t; await sleep(20000);
  out.after = await one("GET", "/api/servers", undefined, "alice");
  out.ready = (await one("GET", "/api/ready", undefined, "alice"))[0];
} catch (e) { out.error = String(e.stack || e); }
h.done(out);
