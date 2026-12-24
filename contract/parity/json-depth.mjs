// JSON nested as deep as encoding/json follows (10000 open containers) and
// deeper, wherever a client or the database can put it: the server answers
// each as Go does and is the same live process afterwards. Every depth is
// the depth of the whole body, its own objects counted.
//
// - without a session: login, register (the 8 MiB JSON class, up to a body
//   that fills it) and verify-email (4 KiB);
// - with one: preferences (64 KiB + 1 KiB), showcase (64 KiB), the music
//   play body (64 KiB), client-log (16 KiB), logout-all (8 KiB);
// - access tokens with a deep header or claims, wrongly and rightly signed,
//   and LiveKit's webhook with either deep or a deep body, rightly signed;
// - text frames to the hub (32 KiB), as `d` of a heartbeat and of p2p_signal;
// - a stored preferences document, read back, merged into and read by the
//   profile of another user, and a stored notification payload: no request
//   can store either (Validate knows every key), so SQL does;
// - 300 of these requests at once.
//
// Run once per server and diff.
// Usage: node contract/parity/json-depth.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
// JSON_DEPTH_SAMPLE: a command run with the pid around the parallel part, for
// memory figures (stderr, not compared).
import { spawnSync } from "node:child_process";
import { createHash, createHmac } from "node:crypto";
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
// A LiveKit that nothing listens for: only its key and secret are used.
const LK_KEY = "APIdepth", LK_SECRET = "depth-secret-0123456789abcdef0123456789";
const h = await open(exe, port, { env: { LIVEKIT_URL: "ws://127.0.0.1:9", LIVEKIT_API_KEY: LK_KEY, LIVEKIT_API_SECRET: LK_SECRET } });
const { q, users, as } = h;
const pid = h.proc().pid;
// Whether the server is the process it was. When it is not: how it ended and
// what it said last, once, on stderr.
let told = false;
const alive = () => {
  const p = h.proc();
  const same = p.pid === pid && p.exitCode === null && p.signalCode === null;
  if (!same && !told) {
    told = true;
    process.stderr.write(`THE SERVER IS GONE at ${new Date().toISOString()}: pid ${pid}, exit code ${p.exitCode}, signal ${p.signalCode}. The end of its log:\n${h.log().split("\n").slice(-60).join("\n")}\n`);
  }
  return same;
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = {};
let dead = false;

const DEPTHS = [1, 3000, 6000, 9998, 9999, 10000, 10001, 100000];
// `n` containers in each other.
const shapes = {
  arrays: (n) => "[".repeat(n) + "]".repeat(n),
  objects: (n) => '{"a":'.repeat(n) + "1" + "}".repeat(n),
  mixed: (n) => '[0,{"b":"]","a":'.repeat(n >> 1) + (n % 2 ? "[]" : "null") + "}]".repeat(n >> 1),
  escapes: (n) => '{"\\u005b\\"[":["\\\\\\"]}",'.repeat(n >> 1) + (n % 2 ? '["\\ud83d\\ude00"]' : '"\\n{"') + "]}".repeat(n >> 1),
};
// The answer without its random parts: the text itself, or for a long one
// its size and hash.
const show = (text) => {
  const t = h.anon(text).replace(/\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(Z|\+00)/g, "TS")
    // Go's coarse clock on Windows can call a fresh 30 s cooldown 31 (PARITY.md).
    .replace(/wait 31 second/, "wait 30 second").replace(/"correlation_id":"[^"]*"/, '"correlation_id":"C"');
  return t.length <= 300 ? t : `${t.slice(0, 80)} ... ${t.length} bytes ${createHash("sha256").update(t).digest("hex").slice(0, 16)}`;
};
let n = 0;
const send = async (method, path, body, headers = {}) => {
  // An address of its own for every request: the limiters count them.
  const from = `198.51.${100 + (++n >> 8)}.${n & 255}`;
  let r;
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, { method, headers: { "content-type": "application/json", "X-Forwarded-For": from, ...headers }, body });
    r = [res.status, show(await res.text())];
  } catch (e) {
    r = ["no answer", String(e.cause?.code ?? e.message)];
    await sleep(500); // the exit is reported after the connection's end
  }
  if (!alive() && !dead) { dead = true; r.push("THE SERVER IS GONE"); }
  return r;
};

try {
  await h.register(["alice", "bob"]);
  const id = (u) => users[u].id;
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Main','${id("alice")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'),('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES ('r_every','s1','@everyone','#99AAB5',0,4224,1,0,0),('r_owner','s1','Owner','#FF0000',9,512,0,1,1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','r_owner','s1'),('${id("alice")}','r_every','s1'),('${id("bob")}','r_every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,user_limit,bitrate) VALUES ('v1','s1','Music','voice',0,0,64000)`);

  const play = "/api/servers/s1/channels/v1/music/play";
  // What is sent for `depth` levels in all; `make(k)` is a value of k.
  const routes = {
    login: ["POST", "/api/auth/login", (d, make) => (d < 2 ? "{}" : `{"username":"nobody","zz":${make(d - 1)}}`)],
    "login wrong type": ["POST", "/api/auth/login", (d, make) => `{"username":${make(Math.max(d - 1, 1))},"password":"p"}`],
    "login top": ["POST", "/api/auth/login", (d, make) => make(d)],
    "login within": ["POST", "/api/auth/login", (d, make) => `{"username":"nobody","p":[1],"zz":${make(Math.max(d - 1, 1))},"password":"x","q":{"b":[true]}} trailing`],
    register: ["POST", "/api/auth/register", (d, make) => (d < 2 ? "{}" : `{"username":"x","zz":${make(d - 1)}}`)],
    "verify-email": ["POST", "/api/auth/verify-email", (d, make) => (d < 2 ? "{}" : `{"zz":${make(d - 1)}}`)],
    "preferences unknown": ["PATCH", "/api/users/me/preferences", (d, make) => (d < 3 ? '{"data":{}}' : `{"data":{"zz":${make(d - 2)}}}`), "alice"],
    "preferences known": ["PATCH", "/api/users/me/preferences", (d, make) => (d < 3 ? "{}" : `{"data":{"theme":${make(d - 2)}}}`), "alice"],
    "preferences beside": ["PATCH", "/api/users/me/preferences", (d, make) => `{"zz":${make(Math.max(d - 1, 1))},"data":{"theme":"t${d}"}}`, "alice"],
    showcase: ["PUT", "/api/users/me/profile-showcase", (d, make) => (d < 2 ? "{}" : `{"widgets":${make(d - 1)}}`), "alice"],
    "music play": ["POST", play, (d, make) => (d < 2 ? "{}" : `{"query":"x","zz":${make(d - 1)}}`), "alice"],
    "client-log": ["POST", "/api/client-log", (d, make) => (d < 2 ? "{}" : `{"level":"error","message":"m","metadata":${make(d - 1)}}`), "alice"],
    "logout-all": ["POST", "/api/auth/logout-all", (d, make) => (d < 2 ? "[]" : `{"zz":${make(d - 1)}}`), "bob"],
  };
  for (const [name, [method, path, body, user]] of Object.entries(routes)) {
    for (const [shape, make] of Object.entries(shapes)) {
      for (const depth of DEPTHS) {
        out[`${name} ${shape} ${depth}`] = await send(method, path, body(depth, make), user ? as(user) : {});
      }
    }
    if (name === "logout-all") continue;
    for (const open_ of ["[", '{"a":']) {
      for (const depth of [10000, 10001, 100000]) {
        out[`${name} unclosed ${open_} ${depth}`] = await send(method, path, `{"zz":${open_.repeat(depth - 1)}`, user ? as(user) : {});
      }
    }
  }

  // A token's header and claims, which are read before its signature is.
  const b64 = (t) => Buffer.from(t).toString("base64url");
  for (const depth of [100, 200, 5000]) {
    const deep = shapes.arrays(depth);
    for (const [what, head, claims] of [["header", `{"alg":"HS256","zz":${deep}}`, '{"user_id":"x"}'], ["claims", '{"alg":"HS256"}', `{"iss":"k","zz":${deep}}`]]) {
      const token = `${b64(head)}.${b64(claims)}.${b64("x".repeat(32))}`;
      out[`bearer ${what} ${depth}`] = await send("GET", "/api/users/me", undefined, { authorization: `Bearer ${token}` });
    }
  }

  // The same signed with the key.
  const signed = (head, claims, key) => {
    const input = `${b64(head)}.${b64(claims)}`;
    return `${input}.${createHmac("sha256", key).update(input).digest("base64url")}`;
  };
  const HS256 = '{"alg":"HS256"}', DEEP = [126, 127, 128, 200, 9999, 10000, 10001];
  const mine = Buffer.from(users.alice.token.split(".")[1], "base64url").toString().slice(0, -1);
  const jwtKey = "hichat-playwright-e2e-secret-key-not-for-production-use"; // harness.mjs
  const hookBody = (more = "") => `{"event":"room_started","room":{"name":"s1:v1"}${more}}`;
  const hook = (body, head = HS256, more = "") => {
    const claims = `{"iss":"${LK_KEY}","exp":4000000000,"sha256":"${createHash("sha256").update(body).digest("base64")}"${more}}`;
    return send("POST", "/api/livekit/webhook", body, { authorization: signed(head, claims, LK_SECRET) });
  };
  for (const depth of DEEP) {
    const zz = `,"zz":${shapes.arrays(depth - 1)}`, head = `{"alg":"HS256"${zz}}`;
    out[`signed bearer claims ${depth}`] = await send("GET", "/api/users/me/preferences", undefined, { authorization: `Bearer ${signed(HS256, `${mine}${zz}}`, jwtKey)}` });
    out[`signed bearer header ${depth}`] = await send("GET", "/api/users/me/preferences", undefined, { authorization: `Bearer ${signed(head, `${mine}}`, jwtKey)}` });
    out[`webhook claims ${depth}`] = await hook(hookBody(), HS256, zz);
    out[`webhook header ${depth}`] = await hook(hookBody(), head);
    out[`webhook body ${depth}`] = await hook(hookBody(zz));
  }

  // The largest class filled: many values at the limit side by side, and
  // nothing but brackets.
  const wide = `{"zz":[${Array(Math.floor((8 << 20) / 20000) - 1).fill(shapes.arrays(9998)).join(",")}]}`;
  out["8 MiB of values at the limit"] = await send("POST", "/api/auth/login", wide);
  out["8 MiB of values at the limit, known field"] = await send("POST", "/api/auth/login", wide.replace("zz", "username"));
  out["8 MiB of values at the limit, top"] = await send("POST", "/api/auth/login", wide.slice(6, -1));
  out["8 MiB of small arrays"] = await send("POST", "/api/auth/login", `{"zz":[${"[1],".repeat((8 << 20) / 4 - 10)}[]]}`);
  out["8 MiB of brackets"] = await send("POST", "/api/auth/login", "[".repeat(8 << 20));
  out["over 8 MiB"] = await send("POST", "/api/auth/login", `${wide.slice(0, -2)},"${"x".repeat(200000)}"]}`);

  // The hub. A frame it reads is followed by its answer; one it refuses by
  // nothing, and the next one is answered.
  // A ticket from an address of its own: the limiter counts them too. The
  // close frame of a refused size is a race with the reset that unread bytes
  // cause, so only the end of the connection is compared.
  const ws = wsClients({ ...h, as: (u) => ({ ...as(u), "X-Forwarded-For": `203.0.113.${++n & 255}` }) }, port);
  const gone = (c) => c.closed !== null || c.socket.destroyed || c.socket.readableEnded;
  const acks = async (c, text) => {
    c.take();
    c.sendText(text);
    await sleep(120);
    const got = c.take().filter((f) => f.op !== "presence_update").map((f) => f.op);
    return [got, gone(c), alive()];
  };
  let c = await ws.open("alice");
  for (const [shape, make] of Object.entries(shapes)) {
    for (const depth of DEPTHS) {
      if (gone(c)) c = await ws.open("alice");
      for (const [what, frame] of [["heartbeat", `{"op":"heartbeat","d":${make(Math.max(depth - 1, 1))}}`], ["p2p_signal", `{"op":"p2p_signal","d":{"call_id":"c","type":"ice-candidate","candidate":${make(Math.max(depth - 2, 1))}}}`], ["offer", `{"op":"game_join_offer","d":${make(Math.max(depth - 1, 1))}}`]]) {
        if (gone(c)) c = await ws.open("alice");
        out[`ws ${what} ${shape} ${depth}`] = await acks(c, frame);
      }
    }
    await sleep(1000);
    if (gone(c)) c = await ws.open("alice");
    out[`ws ${shape} after`] = await acks(c, '{"op":"heartbeat"}');
  }
  ws.closeAll();
  await sleep(8000); // offline again, so that the member lists agree

  // What the database holds.
  const doc = (d, make) => (d < 2 ? "{}" : `{"zz":${make(d - 1)},"voice_settings":${d < 4 ? "{}" : `{"inputDevice":"i","keep":${make(d - 2)}}`},"theme":"old"}`);
  for (const [shape, make] of Object.entries(shapes)) {
    for (const depth of DEPTHS) {
      const key = `stored ${shape} ${depth}`;
      q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("alice")}',$json$${doc(depth, make)}$json$) ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
      out[`${key} get`] = await send("GET", "/api/users/me/preferences", undefined, as("alice"));
      out[`${key} profile`] = await send("GET", `/api/users/${id("alice")}/profile-showcase`, undefined, as("bob"));
      out[`${key} members`] = await send("GET", "/api/servers/s1/members", undefined, as("bob"));
      out[`${key} patch`] = await send("PATCH", "/api/users/me/preferences", '{"data":{"theme":"new","privacy":{"profileAudience":"friends_only","ignoredUsers":{"u":true}}}}', as("alice"));
      out[`${key} row`] = show(q(`SELECT length(data), md5(data), left(data, 120) FROM user_preferences WHERE user_id='${id("alice")}'`));
      out[`${key} again`] = await send("GET", "/api/users/me/preferences", undefined, as("alice"));
    }
    for (const depth of [1, 3000, 9996, 9997, 9998, 10000, 10001]) {
      const key = `notification ${shape} ${depth}`;
      q(`DELETE FROM notifications; INSERT INTO notifications(id,user_id,kind,actor_id,payload) VALUES ('n1','${id("alice")}','friend_request','${id("bob")}',$json$${make(depth)}$json$)`);
      out[key] = await send("GET", "/api/users/me/notifications", undefined, as("alice"));
    }
  }
  q(`DELETE FROM notifications; UPDATE user_preferences SET data=$json$${doc(9998, shapes.mixed)}$json$ WHERE user_id='${id("alice")}'`);

  // The keys in the order an update writes them, so that every read below
  // is the same text whenever it runs.
  await send("PATCH", "/api/users/me/preferences", '{"data":{"theme":"old"}}', as("alice"));

  // 300 at once.
  const sample = (when) => {
    if (!process.env.JSON_DEPTH_SAMPLE) return;
    const [cmd, ...args] = process.env.JSON_DEPTH_SAMPLE.split(" ");
    process.stderr.write(`${when}: ${spawnSync(cmd, [...args, String(pid)], { encoding: "utf8" }).stdout.trim()}\n`);
  };
  sample("before the parallel part");
  const kinds = Object.keys(shapes);
  for (let round = 0; round < (process.env.JSON_DEPTH_SAMPLE ? 10 : 1); round++) {
    const got = await Promise.all(Array.from({ length: 300 }, async (_, i) => {
      const make = shapes[kinds[i % 4]], depth = [6000, 9999, 10000, 10001][(i >> 2) % 4];
      switch (i % 5) {
        case 0: return [i, await send("GET", "/api/users/me/preferences", undefined, as("alice"))];
        // Half of them are written over the deep document, more than the
        // pool has connections.
        case 1: return [i, await send("PATCH", "/api/users/me/preferences", i % 2 ? '{"data":{"theme":"old"}}' : routes["preferences known"][2](depth, make), as("alice"))];
        default: return [i, await send("POST", i % 2 ? "/api/auth/login" : "/api/auth/register", `{"zz":${make(depth - 1)}}`)];
      }
    }));
    if (round === 0) out.parallel = got;
  }
  sample("after the parallel part");
  alive();
  await sleep(3000);
  sample("3 s later");
  out.after = await send("POST", "/api/auth/login", '{"username":"nobody"}');
  out.alive = alive();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
