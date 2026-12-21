// Account avatars, banners and wallpapers, and server icons, on a fresh
// database: the multipart rules, the image pipeline's outputs (format,
// size, frames, delays and loop count, not bytes), the profile rows and
// notifications, and which files are left in the upload directory.
// Usage: node contract/parity/uploads-avatar.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";
import { gif, png, pngHeader, probe } from "./uploads-images.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users, as } = h;
const base = `http://127.0.0.1:${port}`;
const dir = join(h.runDir, "data", "uploads");

const iso = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$/;
const hex = (t) => t.replace(/[0-9a-f]{16}_/g, "H_");
const shape = (d) => {
  if (d === null || typeof d !== "object") return typeof d === "string" ? (iso.test(d) ? "time" : hex(h.anon(d))) : d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) o[k] = shape(v);
  return o;
};
const raw = (t) => hex(h.anon(t.replace(/"\d{4}-\d\d-\d\dT[^"]*Z"/g, '"T"')));
const send = async (method, path, user, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { ...(user ? as(user) : {}), ...headers }, body });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, text, retry: r.headers.get("retry-after"), type: r.headers.get("content-type") };
};
const sum = (r) => [r.status, r.retry, r.type, r.json === null ? r.text : shape(r.json), raw(r.text)];
const form = (file, extra = {}) => {
  const f = new FormData();
  for (const [k, v] of Object.entries(extra)) f.append(k, v);
  if (file) f.append("file", new Blob([file.data]), file.name ?? "x.png");
  return f;
};
const stored = (url) => {
  if (typeof url !== "string" || url === "") return url ?? null;
  const name = url.replace("/api/uploads/", "");
  const p = join(dir, name);
  return { name: name.replace(/^[0-9a-f]{16}_/, "H_"), file: existsSync(p) ? probe(readFileSync(p)) : "missing" };
};
const listing = () => (existsSync(dir) ? readdirSync(dir).filter((n) => !n.includes("/")).map((n) => n.replace(/^[0-9a-f]{16}_/, "H_")).sort() : []);
const row = (u) => JSON.parse(q(`SELECT row_to_json(x) FROM (SELECT avatar_url, avatar_animated_url, banner_url, banner_animated_url, wallpaper_url FROM users WHERE id='${users[u].id}') x`));
const files = (u) => Object.fromEntries(Object.entries(row(u)).map(([k, v]) => [k, stored(v)]));

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "erin", "frank"]);
  const id = (u) => users[u].id;
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ('fr1','${id("alice")}','${id("bob")}','accepted'), ('fr2','${id("carol")}','${id("alice")}','accepted')`);
  q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id("carol")}','{"notifications":{"profileUpdateNotifications":false}}')`);
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S1','${id("alice")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'), ('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions) VALUES ('r1','s1','admins','#000000',1,512)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','r1','s1')`);

  const A = "/api/users/me/avatar", B = "/api/users/me/banner", W = "/api/users/me/wallpaper", I = "/api/servers/s1/icon";
  const photo = { data: png(600, 300, (x, y) => [x % 256, y % 256, 120, 255]), name: "me.png" };
  const frames = [0, 1, 2].map((i) => ({ x: i * 20, y: 10, w: 200, h: 120, delay: 4 + i * 2, disposal: i === 1 ? 2 : 1, index: (x, y) => (x + y + i) % 4 }));

  // ---- request rules (spread over users: 20 uploads a minute each)
  out.noFile = sum(await send("POST", A, "dave", form(null, { other: "x" })));
  out.json = sum(await send("POST", A, "dave", "{}", { "Content-Type": "application/json" }));
  out.garbage = sum(await send("POST", A, "dave", form({ data: Buffer.from("plain text, no image") })));
  out.huge = sum(await send("POST", A, "dave", form({ data: pngHeader(6000, 6000) })));
  out.tooBig = sum(await send("POST", A, "dave", form({ data: Buffer.alloc((8 << 20) + 1, 7) })));
  out.webpAnim = sum(await send("POST", A, "dave", form({ data: Buffer.from("RIFF\x10\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00", "latin1") })));
  out.mismatch = sum(await send("POST", A + "?expected_user_id=someone", "dave", form(photo)));
  out.mismatchBanner = sum(await send("DELETE", B + "?expected_user_id=someone", "dave"));
  out.matchOk = sum(await send("POST", A + `?expected_user_id=${id("dave")}`, "dave", form({ data: png(10, 10) })));
  // A small body: the Rust auth gate resets the connection on a larger
  // unauthenticated upload (parity-notes/uploads.md).
  out.noAuth = sum(await send("POST", A, null, form({ data: png(4, 4) })));

  // ---- avatar
  out.avatar = sum(await send("POST", A, "alice", form(photo)));
  out.avatarFiles = files("alice");
  out.avatarJpegNoAlpha = sum(await send("POST", A, "alice", form({ data: png(100, 400) })));
  out.avatarFiles2 = files("alice");
  out.avatarAlpha = sum(await send("POST", A, "alice", form({ data: png(300, 300, (x) => [1, 2, 3, x % 256]) })));
  out.avatarFiles3 = files("alice");
  out.avatarGif = sum(await send("POST", A, "alice", form({ data: gif(260, 200, frames, 2), name: "dance.gif" })));
  out.avatarFilesGif = files("alice");
  out.avatarStill = sum(await send("POST", A, "alice", form({ data: png(64, 64) })));
  out.avatarFilesStill = files("alice");
  out.notifications = q(`SELECT string_agg(user_id||':'||kind||':'||payload, ',' ORDER BY user_id) FROM notifications`).split(",").map(h.anon).sort();

  // ---- banner
  out.banner = sum(await send("POST", B, "alice", form({ data: png(1500, 900) })));
  out.bannerFiles = files("alice");
  out.bannerSmall = sum(await send("POST", B, "alice", form({ data: png(300, 300, (x) => [9, 9, 9, x % 256]) })));
  out.bannerFiles2 = files("alice");
  out.bannerGif = sum(await send("POST", B, "alice", form({ data: gif(900, 200, frames, 0) })));
  out.bannerFilesGif = files("alice");
  out.bannerDelete = sum(await send("DELETE", B, "alice"));
  out.bannerFilesDeleted = files("alice");
  out.bannerDeleteAgain = sum(await send("DELETE", B, "alice"));

  // ---- wallpaper
  out.wallpaper = sum(await send("POST", W, "bob", form({ data: png(2000, 1000), name: "../My Wall.paper.PNG" })));
  out.wallpaperFiles = files("bob");
  out.wallpaperNoName = sum(await send("POST", W, "bob", form({ data: png(50, 80, (x) => [0, 0, 0, x]), name: "noext" })));
  out.wallpaperFiles2 = files("bob");
  out.wallpaperGif = sum(await send("POST", W, "bob", form({ data: gif(260, 200, frames, 2), name: "w.gif" })));
  out.wallpaperFiles3 = files("bob");
  out.wallpaperDelete = sum(await send("DELETE", W, "bob"));
  out.wallpaperFilesDeleted = files("bob");
  out.wallpaperDeleteNone = sum(await send("DELETE", W, "erin"));

  // ---- server icon
  out.iconNoPerm = sum(await send("POST", I, "bob", form(photo)));
  out.icon = sum(await send("POST", I, "alice", form({ data: png(512, 256), name: "logo.webp" })));
  out.iconRow = stored(q(`SELECT icon_url FROM servers WHERE id='s1'`));
  out.icon2 = sum(await send("POST", I, "alice", form({ data: png(64, 64, (x) => [0, 0, 0, x]), name: "" })));
  out.iconRow2 = stored(q(`SELECT icon_url FROM servers WHERE id='s1'`));
  out.iconBad = sum(await send("POST", I, "alice", form({ data: Buffer.from("nope") })));

  // ---- the old file named by the row is removed by its base name only
  writeFileSync(join(dir, "keep_me.png"), "x");
  q(`UPDATE users SET avatar_url='/elsewhere/keep_me.png' WHERE id='${id("frank")}'`);
  out.avatarOldBase = sum(await send("POST", A, "frank", form({ data: png(20, 20) })));
  out.keepMe = existsSync(join(dir, "keep_me.png"));

  // ---- the shared limiter
  const burst = [];
  for (let i = 0; i < 21; i++) burst.push((await send("POST", A, "erin", form(null))).status);
  out.burst = burst;
  out.burstBanner = sum(await send("DELETE", B, "erin"));
  out.burstWallpaperDelete = sum(await send("DELETE", W, "erin"));
  out.burstWallpaper = sum(await send("POST", W, "erin", form(null)));

  out.listing = listing();
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
  out.crashLog = String(h.log()).slice(-3000);
}
h.done(out);
