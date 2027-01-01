import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";
import { ctrlrun } from "./ctrlrun.mjs";
const [exe, port, kind, nArg, stopArg] = process.argv.slice(2);
const N = +nArg, h = await open(exe, port, stopArg ? { wrap: ctrlrun() } : {}); const { q, users, as } = h; const out = { kind, N };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
try {
  await h.register(["alice", "bob"]);
  const a = users.alice.id, b = users.bob.id; let req;
  if (kind === "upload") {
    const dir = join(h.runDir, "data", "uploads"); mkdirSync(dir, { recursive: true });
    const nm = (i) => String(i).padStart(16, "0") + "_x.png";
    for (let i = 1; i <= N; i++) writeFileSync(join(dir, nm(i)), Buffer.concat([Buffer.from("89504e470d0a1a0a0000000d49484452", "hex"), Buffer.alloc(40, 7)]));
    q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','P','${a}'); INSERT INTO server_members(server_id,user_id) VALUES ('s1','${a}'),('s1','${b}');
     INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES ('every','s1','@everyone','#99AAB5',0,6176,1,0,0);
     INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${a}','every','s1'),('${b}','every','s1');
     INSERT INTO channels(id,server_id,name,type,position) VALUES ('c1','s1','c','text',0); INSERT INTO messages(id,channel_id,user_id,content) VALUES ('m1','c1','${a}','x');
     ${Array.from({ length: N }, (_, i) => `INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type) VALUES ('a${i + 1}','m1','x.png','/api/uploads/${nm(i + 1)}',56,'image/png');`).join("")}`);
    req = (i) => ["GET", `/api/uploads/${nm(i + 1)}`, undefined, "bob"];
  } else if (kind === "prefs") req = (i) => ["PATCH", "/api/users/me/preferences", { expected_user_id: b, data: { privacy: { shareGameActivity: i % 2 === 0 } } }, "bob"];
  else if (kind === "devices") {
    q(`INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id) SELECT 'dev'||g,'${b}','d'||g,'x','ik','sk','sp',1,'sig',5 FROM generate_series(1,${N}) g`);
    req = (i) => ["DELETE", `/api/devices/d${i + 1}`, undefined, "bob"];
  }
  await h.restart({});
  await sleep(1000);
  let c; if (process.env.WSGAME) { c = await wsClients(h, port).open("alice"); await sleep(2500); }
  const t0 = Date.now();
  const one = (m, p, body, u, ms = 40000) => fetch(`http://127.0.0.1:${port}${p}`, { method: m, body: body && JSON.stringify(body), signal: AbortSignal.timeout(ms), headers: { ...as(u), ...(body ? { "Content-Type": "application/json" } : {}) } }).then(async (r) => { await r.arrayBuffer(); return r.status; }, (e) => e.name === "TimeoutError" ? "client gave up" : "closed").then((s) => [s, Math.round((Date.now() - t0) / 1000)]);
  const t = {}; const all = Array.from({ length: N }, (_, i) => one(...req(i)));
  const add = async () => { for (const r of await Promise.all(all)) t[r] = (t[r] ?? 0) + 1; };
  if (c) { await sleep(1500); c.send({ op: "game_activity_update", d: { game: { id: "11111111-1111-4111-8111-111111111111", name: "game1" } } }); }
  if (stopArg) {
    await sleep(3000); out.readyBeforeStop = (await one("GET", "/api/ready", undefined, "alice", 5000))[0];
    const p = h.proc(), s0 = Date.now(), mark = h.log().length;
    const ex = new Promise((r) => p.once("exit", (code) => r({ code, sec: Math.round((Date.now() - s0) / 1000) })));
    p.stdin.write("break\n"); out.stop = await Promise.race([ex, sleep(240000).then(() => "still running after 240 s")]);
    await add(); out.res = t; out.tail = h.log().slice(mark).split("\n").filter((l) => /WARN|ERROR|stopped|shut/.test(l)).map((l) => l.slice(0, 200)).slice(0, 25);
  } else {
    await add(); out.res = t; await sleep(20000);
    out.after = await one("GET", "/api/servers", undefined, "alice", 20000); out.ready = (await one("GET", "/api/ready", undefined, "alice"))[0];
    out.health = (await one("GET", "/api/health", undefined, "alice"))[0];
    out.pg = q("SELECT state,wait_event,left(query,70),count(*) FROM pg_stat_activity WHERE datname=current_database() AND application_name='hichat' GROUP BY 1,2,3 ORDER BY 4 DESC");
  }
} catch (e) { out.error = String(e.stack || e); }
h.done(out);
