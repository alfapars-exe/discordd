// The WebSocket frames the REST domains outside messaging, DMs and groups
// publish, and the sockets they close: friend requests (create, accept with
// a pending DM and both inbox settles, decline, remove), blocks, the inbox
// acknowledgements, preferences and the profile audience, profile updates
// (member_update, the audience and the friends' inbox rows), platform badges,
// server emojis, stickers and icon, the upcoming-event worker, and the
// session revocations (one session, other sessions, logout, logout-all,
// password change and reset, disable, delete with group_dm_refresh, platform
// ban). Run once per server and diff.
// Frames are compared per client and per step as a sorted set; ids, seq and
// times are masked by shape. A revoked socket must be closed within 2 s of
// the call (the 30 s ping revalidation would also close it, later).
// Usage: node contract/parity/hub-rest.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import http from "node:http";
import { createHash, randomBytes } from "node:crypto";
import { open } from "./harness.mjs";
import { png } from "./uploads-images.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const base = `http://127.0.0.1:${port}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- a minimal RFC 6455 client (as in ws.mjs)
function frameOut(opcode, payload) {
  const data = Buffer.from(payload);
  const m = randomBytes(4);
  let head;
  if (data.length < 126) head = Buffer.from([0x80 | opcode, 0x80 | data.length]);
  else { head = Buffer.alloc(4); head[0] = 0x80 | opcode; head[1] = 0x80 | 126; head.writeUInt16BE(data.length, 2); }
  const body = Buffer.alloc(data.length);
  for (let i = 0; i < data.length; i++) body[i] = data[i] ^ m[i % 4];
  return Buffer.concat([head, m, body]);
}

function connect(path) {
  const key = randomBytes(16).toString("base64");
  const headers = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": key };
  return new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, path, headers, agent: false });
    req.on("error", reject);
    req.on("response", (res) => resolve({ status: res.statusCode, frames: [], take: () => [], end: () => {} }));
    req.on("upgrade", (res, socket, head) => {
      const c = { status: res.statusCode, accept: res.headers["sec-websocket-accept"] === createHash("sha1").update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64"), frames: [], closed: null, ended: false };
      let buf = head;
      const parse = () => {
        for (;;) {
          if (buf.length < 2) return;
          const op = buf[0] & 0x0f;
          let len = buf[1] & 0x7f, off = 2;
          if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
          else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
          if (buf.length < off + len) return;
          const p = buf.subarray(off, off + len);
          buf = buf.subarray(off + len);
          if (op === 1) c.frames.push(JSON.parse(p.toString("utf8")));
          else if (op === 8) c.closed = { code: p.length >= 2 ? p.readUInt16BE(0) : null, reason: p.subarray(2).toString() };
          else if (op === 9) socket.write(frameOut(10, p));
        }
      };
      socket.on("data", (d) => { buf = Buffer.concat([buf, d]); parse(); });
      socket.on("close", () => { c.ended = true; });
      socket.on("error", () => {});
      parse();
      c.take = () => c.frames.splice(0);
      c.end = () => { try { socket.write(frameOut(8, Buffer.from([0x03, 0xe8]))); socket.end(); } catch {} };
      resolve(c);
    });
    req.end();
  });
}

// ---- masking
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
const normFrame = (f) => {
  const g = structuredClone(f);
  if (typeof g.seq === "number") g.seq = "N";
  return mask(anon(JSON.stringify(g))).replace(/\b[0-9a-f]{16}\b/g, "HEX16").replace(/\b[0-9a-f]{32}\b/g, "HEX32").replace(/uploads\/[0-9a-f]{16}_/g, "uploads/HEX16_");
};
// The durable DM outbox events (dm_sequence set: the trigger-written
// dm_channel_status_change and the dm_request notification_create) belong
// to the DM delivery worker, whose hub publication is the dms domain's own
// HUB TODO; they are left out here.
const durableDM = (f) => f.dm_sequence !== undefined;
const step = async (clients, wait = 700) => {
  await sleep(wait);
  const r = {};
  for (const [name, c] of Object.entries(clients)) r[name] = c.take().filter((f) => !durableDM(f)).map(normFrame).sort();
  return r;
};
const sum = (r) => [r.status, r.json === null ? r.text : mask(anon(JSON.stringify(r.json))).replace(/uploads\/[0-9a-f]{16}_/g, "uploads/HEX16_")];
const J = (method, path, body, u) => call(method, path, body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body), typeof u === "string" ? as(u) : u);
// The state of a socket a short while after a revocation.
// Presence frames are left out here: the offline transitions follow the
// hub's debounce, not the call; their final set is compared at the end.
const noPresence = (frames) => frames.filter((f) => f.op !== "presence_update").map(normFrame).sort();
const closedSoon = async (c, ms = 1500) => { await sleep(ms); return { closed: c.closed, ended: c.ended, frames: noPresence(c.take()) }; };
const presence = [];
const stepNoPresence = async (clients) => {
  const r = {};
  for (const [n, c] of Object.entries(clients)) {
    const frames = c.take();
    for (const f of frames) if (f.op === "presence_update") presence.push(n + " " + normFrame(f));
    r[n] = noPresence(frames);
  }
  return r;
};

let ipN = 0;
const login = async (u, password = "password123", ua = "UA") => {
  const r = await call("POST", "/api/auth/login", JSON.stringify({ username: u, password }), { "X-Forwarded-For": `198.51.100.${++ipN}`, "User-Agent": `${ua} ${ipN}`, "X-HiChat-Client": "web" });
  return r.json?.data?.access_token;
};
const bearer = (t) => ({ Authorization: `Bearer ${t}` });
const ticketFor = async (hdr) => (await call("POST", "/api/auth/ws-ticket", "", hdr)).json?.data?.ticket;
const socket = async (hdr) => connect(`/ws?ticket=${await ticketFor(hdr)}`);

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "admin", "dave", "erin", "frank", "gina", "hank", "ivan", "jack"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("admin")}'`);
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${["owner", "alice", "bob", "carol"].map((u) => `('s1','${id(u)}',1)`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11)},1,0,0,${T}), ('own','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','own','s1')`);

  const owner = await socket(as("owner"));
  const alice = await socket(as("alice"));
  const bob = await socket(as("bob"));
  const carol = await socket(as("carol"));
  const admin = await socket(as("admin"));
  const all = { owner, alice, bob, carol, admin };
  out.upgraded = Object.values(all).map((c) => c.status);
  await step(all, 1200); // ready, voice_states_sync and the presence joins

  // ---- friend requests
  out.request = sum(await J("POST", "/api/friends/requests", { username: "bob" }, "alice"));
  out.requestFrames = await step(all);
  const reqId = (from, to) => q(`SELECT id FROM friendships WHERE user_id='${id(from)}' AND friend_id='${id(to)}'`);
  const [u1, u2] = [id("alice"), id("bob")].sort();
  q(`INSERT INTO dm_channels(id,user1_id,user2_id,status,initiated_by) VALUES ('dm1','${u1}','${u2}','pending','${id("alice")}')`);
  q(`INSERT INTO notifications(id,user_id,kind,actor_id,dm_channel_id,payload) VALUES ('ndm','${id("bob")}','dm_request','${id("alice")}','dm1','{}')`);
  q(`INSERT INTO notifications(id,user_id,kind,payload) VALUES ('nother','${id("bob")}','system','{"x":1}')`);
  out.accept = sum(await J("POST", `/api/friends/requests/${reqId("alice", "bob")}/accept`, undefined, "bob"));
  out.acceptFrames = await step(all);

  out.carolRequest = sum(await J("POST", "/api/friends/requests", { username: "alice" }, "carol"));
  await step(all);
  out.decline = sum(await J("DELETE", `/api/friends/requests/${reqId("carol", "alice")}`, undefined, "alice"));
  out.declineFrames = await step(all);
  out.carolAgain = sum(await J("POST", "/api/friends/requests", { username: "alice" }, "carol"));
  await step(all);
  out.cancel = sum(await J("DELETE", `/api/friends/requests/${reqId("carol", "alice")}`, undefined, "carol"));
  out.cancelFrames = await step(all);

  out.remove = sum(await J("DELETE", `/api/friends/${id("bob")}`, undefined, "alice"));
  out.removeFrames = await step(all);

  // ---- blocks
  out.carolThird = sum(await J("POST", "/api/friends/requests", { username: "alice" }, "carol"));
  out.aliceAccepts = sum(await J("POST", `/api/friends/requests/${reqId("carol", "alice")}/accept`, undefined, "alice"));
  await step(all);
  out.block = sum(await J("POST", `/api/users/${id("carol")}/block`, undefined, "alice"));
  out.blockFrames = await step(all);
  out.blockStranger = sum(await J("POST", `/api/users/${id("owner")}/block`, undefined, "bob"));
  out.blockStrangerFrames = await step(all);
  out.unblock = sum(await J("DELETE", `/api/users/${id("carol")}/block`, undefined, "alice"));
  out.unblockFrames = await step(all);
  out.unblock2 = sum(await J("DELETE", `/api/users/${id("owner")}/block`, undefined, "bob"));
  await step(all);

  // ---- inbox acknowledgements
  q(`INSERT INTO notifications(id,user_id,kind,payload) VALUES ('na1','${id("alice")}','system','{}'), ('na2','${id("alice")}','mention','{}')`);
  out.readOne = sum(await J("POST", "/api/users/me/notifications/na1/read", undefined, "alice"));
  out.readOneFrames = await step(all);
  out.readOneAgain = sum(await J("POST", "/api/users/me/notifications/na1/read", undefined, "alice"));
  out.readOneAgainFrames = await step(all);
  out.readMissing = sum(await J("POST", "/api/users/me/notifications/nope/read", undefined, "alice"));
  out.readAll = sum(await J("POST", "/api/users/me/notifications/read-all", undefined, "alice"));
  out.readAllFrames = await step(all);
  out.readAllEmpty = sum(await J("POST", "/api/users/me/notifications/read-all", undefined, "carol"));
  out.readAllEmptyFrames = await step(all);

  // ---- preferences and the profile audience
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('fab','${id("alice")}','${id("bob")}','accepted',${T},${T})`);
  out.prefPlain = sum(await J("PATCH", "/api/users/me/preferences", { data: { notifications: { profileUpdateNotifications: true } } }, "alice"));
  out.prefPlainFrames = await step(all);
  out.prefFriendsOnly = sum(await J("PATCH", "/api/users/me/preferences", { data: { privacy: { profileAudience: "friends_only" } } }, "alice"));
  out.prefFriendsOnlyFrames = await step(all);
  out.prefSmall = sum(await J("PATCH", "/api/users/me/preferences", { data: { privacy: { profileAudience: "small_servers" } } }, "alice"));
  out.prefSmallFrames = await step(all);
  out.prefAll = sum(await J("PATCH", "/api/users/me/preferences", { data: { privacy: { profileAudience: "all_servers" } } }, "alice"));
  out.prefAllFrames = await step(all);

  // ---- profile update
  q(`INSERT INTO user_preferences(user_id,data) VALUES('${id("carol")}','{"notifications":{"profileUpdateNotifications":false}}') ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('fac','${id("carol")}','${id("alice")}','accepted',${T},${T})`);
  out.profile = sum(await J("PATCH", "/api/users/me/profile", { display_name: "Alice <&>", bio: "hi" }, "alice"));
  out.profileFrames = await step(all);
  out.profileNoShare = sum(await J("PATCH", "/api/users/me/profile", {}, "alice"));
  out.profileNoShareFrames = await step(all);
  q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('fbo','${id("owner")}','${id("bob")}','blocked',${T},${T})`);
  out.profileBob = sum(await J("PATCH", "/api/users/me/profile", { pronouns: "they" }, "bob"));
  out.profileBobFrames = await step(all);

  // ---- badges
  const badge = await J("POST", "/api/badges", { name: "Star", icon: "star", icon_type: "builtin", color1: "#f00" }, "admin");
  await step(all);
  const bid = badge.json?.data?.id;
  out.assign = sum(await J("POST", `/api/badges/${bid}/assign`, { user_id: id("bob") }, "admin"));
  out.assignFrames = await step(all);
  out.unassign = sum(await J("DELETE", `/api/badges/${bid}/assign/${id("bob")}`, undefined, "admin"));
  out.unassignFrames = await step(all);
  out.unassignAgain = sum(await J("DELETE", `/api/badges/${bid}/assign/${id("bob")}`, undefined, "admin"));
  out.unassignAgainFrames = await step(all);

  // ---- emojis, stickers, icon
  const form = (fields, file) => {
    const f = new FormData();
    for (const [k, v] of Object.entries(fields)) f.append(k, v);
    if (file) f.append("file", new Blob([file]), "x.png");
    return f;
  };
  const up = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: as("owner"), body });
    const text = await r.text();
    let json = null; try { json = JSON.parse(text); } catch {}
    return { status: r.status, json, text };
  };
  for (const kind of ["emojis", "stickers"]) {
    const created = await up("POST", `/api/servers/s1/${kind}`, form({ display_name: "Party", name: "party", ...(kind === "stickers" ? { description: "d", tags: "a,b" } : {}) }, png(32, 32)));
    out[`${kind}Create`] = sum(created);
    out[`${kind}CreateFrames`] = await step(all, 1000);
    const eid = created.json?.data?.id;
    out[`${kind}Update`] = sum(await J("PATCH", `/api/servers/s1/${kind}/${eid}`, { display_name: "Party2" }, "owner"));
    out[`${kind}UpdateFrames`] = await step(all);
    out[`${kind}Delete`] = sum(await J("DELETE", `/api/servers/s1/${kind}/${eid}`, undefined, "owner"));
    out[`${kind}DeleteFrames`] = await step(all);
  }
  out.icon = sum(await up("POST", "/api/servers/s1/icon", form({}, png(64, 64))));
  out.iconFrames = await step(all, 1000);

  // ---- the upcoming-event worker (every 15 s)
  q(`INSERT INTO server_events(id,server_id,creator_id,name,starts_at,status,version) VALUES ('ev1','s1','${id("owner")}','Soon <&>',now() + interval '5 minutes','scheduled',1)`);
  q(`INSERT INTO server_event_rsvps(event_id,user_id) VALUES ('ev1','${id("alice")}'), ('ev1','${id("bob")}')`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES('${id("bob")}','{"notifications":{"upcomingEventNotifications":false}}') ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
  out.eventFrames = await step(all, 17000);
  out.eventRows = anon(q(`SELECT user_id, notification_id IS NOT NULL FROM server_event_deliveries`)).split("\n").sort();

  // ---- session revocation
  out.beforeRevocation = await step(all, 0);
  // One session of dave revoked by another: only that session's sockets close.
  const d1 = await login("dave"), d2 = await login("dave"), d3 = await login("dave");
  const sd1 = await socket(bearer(d1)), sd2 = await socket(bearer(d2)), sd3 = await socket(bearer(d3));
  await sleep(800); sd1.take(); sd2.take(); sd3.take();
  const sessions = (await J("GET", `/api/users/me/sessions?expected_user_id=${id("dave")}`, undefined, bearer(d1))).json?.data;
  const others = sessions.sessions.filter((s) => s.id !== sessions.current_session_id);
  const s2id = (await J("GET", `/api/users/me/sessions?expected_user_id=${id("dave")}`, undefined, bearer(d2))).json?.data?.current_session_id;
  out.revokeOne = sum(await J("POST", `/api/users/me/sessions/${s2id}/revoke`, { expected_user_id: id("dave"), password: "password123" }, bearer(d1)));
  out.revokeOneSockets = { d1: await closedSoon(sd1), d2: await closedSoon(sd2, 0), d3: await closedSoon(sd3, 0) };
  out.otherCount = others.length;
  out.revokeOthers = sum(await J("POST", "/api/users/me/sessions/others/revoke", { expected_user_id: id("dave"), password: "password123" }, bearer(d1)));
  out.revokeOthersSockets = { d1: await closedSoon(sd1), d3: await closedSoon(sd3, 0) };
  out.logout = sum(await J("POST", "/api/auth/logout", {}, bearer(d1)));
  out.logoutSockets = { d1: await closedSoon(sd1) };

  const d4 = await login("dave"), d5 = await login("dave");
  const sd4 = await socket(bearer(d4)), sd5 = await socket(bearer(d5));
  await sleep(800); sd4.take(); sd5.take();
  out.logoutAll = sum(await J("POST", "/api/auth/logout-all", { expected_user_id: id("dave"), password: "password123" }, bearer(d4)));
  out.logoutAllSockets = { d4: await closedSoon(sd4), d5: await closedSoon(sd5, 0) };

  const sf = await socket(as("frank"));
  await sleep(800); sf.take();
  out.password = sum(await J("POST", "/api/users/me/password", { current_password: "password123", new_password: "password456" }, "frank"));
  out.passwordSocket = await closedSoon(sf);

  const si = await socket(as("ivan"));
  await sleep(800); si.take();
  const hash = createHash("sha256").update("reset-tok").digest("hex");
  q(`INSERT INTO password_reset_tokens(user_id, token_hash, expires_at) VALUES ('${id("ivan")}', '${hash}', now() + interval '1 hour')`);
  out.reset = sum(await call("POST", "/api/auth/reset-password", JSON.stringify({ token: "reset-tok", new_password: "password789" }), { "X-Forwarded-For": "192.0.2.77" }));
  out.resetSocket = await closedSoon(si);

  const sh = await socket(as("hank"));
  await sleep(800); sh.take();
  out.disable = sum(await J("POST", "/api/users/me/disable", { expected_user_id: id("hank"), password: "password123", confirm: true }, "hank"));
  out.disableSocket = await closedSoon(sh);

  // Refresh-token reuse after the 5 s grace: RevokeAll, then DisconnectUser.
  const lj = await fetch(base + "/api/auth/login", { method: "POST", headers: { "Content-Type": "application/json", "X-Forwarded-For": "198.51.100.200" }, body: JSON.stringify({ username: "jack", password: "password123" }) });
  const rtJ = lj.headers.getSetCookie().find((x) => x.startsWith("hichat_refresh=")).split(";")[0].split("=")[1];
  const atJ = (await lj.json()).data.access_token;
  const rotJ = await call("POST", "/api/auth/refresh", JSON.stringify({ refresh_token: rtJ }));
  out.reuseRotate = rotJ.status;
  const sj = await socket(bearer(rotJ.json?.data?.access_token ?? atJ));
  await sleep(6000); sj.take();
  out.reuse = sum(await call("POST", "/api/auth/refresh", JSON.stringify({ refresh_token: rtJ })));
  out.reuseSocket = await closedSoon(sj);

  const sg = await socket(as("gina"));
  await sleep(800); sg.take(); out.stray = [...(out.stray ?? []), await stepNoPresence(all)];
  out.delete = sum(await J("POST", "/api/users/me/delete", { expected_user_id: id("gina"), password: "password123", confirm: true, confirm_text: "DELETE" }, "gina"));
  out.deleteSocket = await closedSoon(sg);
  out.deleteFrames = await stepNoPresence(all);

  const se = await socket(as("erin"));
  await sleep(800); se.take(); out.stray = [...(out.stray ?? []), await stepNoPresence(all)];
  out.ban = sum(await J("POST", `/api/admin/users/${id("erin")}/ban`, { reason: "spam" }, "admin"));
  out.banSocket = await closedSoon(se);
  out.banFrames = await stepNoPresence(all);
  // Every presence change the revocations caused, once the debounce passed.
  await sleep(9500);
  out.stray = [...(out.stray ?? []), await stepNoPresence(all)];
  out.presence = presence.sort();

  for (const c of Object.values(all)) c.end();
} catch (e) {
  out.error = String(e?.stack ?? e);
}
h.done(out);
