// Server emojis and stickers on a fresh database: list, create (the
// multipart rules, the request rules, the caps, the image pipeline's
// accepted inputs and outputs), update (the JSON body and the licence
// rules), delete and the files it removes, and cloning between servers.
// Stored images are compared by format, size, frames, delays and loop
// count, not bytes (uploads-images.mjs).
// Usage: node contract/parity/uploads-expressions.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { existsSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { open } from "./harness.mjs";
import { gif, png, pngHeader, probe } from "./uploads-images.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users, as } = h;
const base = `http://127.0.0.1:${port}`;
const dir = join(h.runDir, "data", "uploads");

const iso = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?Z$/;
const shape = (d) => {
  if (d === null || typeof d !== "object") return typeof d === "string" ? h.anon(d) : d;
  if (Array.isArray(d)) return d.map(shape);
  const o = {};
  for (const [k, v] of Object.entries(d)) o[k] = k === "created_at" && typeof v === "string" && iso.test(v) ? "time" : shape(v);
  return o;
};
const raw = (t) => h.anon(t.replace(/"created_at":"[^"]*"/g, '"created_at":"T"'));
const send = async (method, path, user, body, headers = {}) => {
  const r = await fetch(base + path, { method, headers: { ...(user ? as(user) : {}), ...headers }, body });
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch {}
  return { status: r.status, json, text, retry: r.headers.get("retry-after") };
};
const sum = (r) => [r.status, r.retry, r.json === null ? r.text : shape(r.json), raw(r.text)];
const form = (fields, file) => {
  const f = new FormData();
  for (const [k, v] of Object.entries(fields)) f.append(k, v);
  if (file) f.append("file", new Blob([file.data]), file.name ?? "x.png");
  return f;
};
// Each user may upload 20 times a minute; spread the generic calls.
const actors = ["act1", "act2", "act3", "act4", "act5", "act6", "act7", "act8"];
let turn = 0;
const next = () => actors[turn++ % actors.length];
const stored = (url) => {
  if (typeof url !== "string") return null;
  const p = join(dir, ...url.replace("/api/uploads/", "").split("/"));
  return existsSync(p) ? probe(readFileSync(p)) : "missing";
};
const files = (d) => d && typeof d === "object" && !Array.isArray(d) ? { url: stored(d.url), animated: stored(d.animated_url) } : null;

const out = {};
try {
  await h.register(["alice", "bob", "carol", ...actors]);
  const id = (u) => users[u].id;
  const everyone = ["alice", "bob", "carol", ...actors];
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','S1','${id("alice")}'), ('s2','S2','${id("carol")}'), ('s3','S3','${id("carol")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${everyone.map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("carol")}'), ('s2','${id("alice")}'), ('s3','${id("carol")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions) VALUES ('r1','s1','mods','#000000',1,${1 << 20}), ('r2','s2','mods','#000000',1,${1 << 20}), ('r3','s3','mods','#000000',1,${1 << 20})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ${["alice", "carol", ...actors].map((u) => `('${id(u)}','r1','s1')`).join(",")}, ('${id("carol")}','r2','s2'), ('${id("alice")}','r2','s2'), ('${id("carol")}','r3','s3')`);

  const E = "/api/servers/s1/emojis", S = "/api/servers/s1/stickers";
  out.listEmpty = sum(await send("GET", E, "bob"));
  out.mineEmpty = sum(await send("GET", "/api/users/me/emojis", "bob"));
  out.stickersEmpty = sum(await send("GET", S, "bob"));
  out.noPerm = sum(await send("POST", E, "bob", form({ display_name: "x" }, { data: png(4, 4) })));

  // ---- create: the request
  const small = { data: png(8, 8) };
  const cases = {
    json: [JSON.stringify({ display_name: "x" }), { "Content-Type": "application/json" }],
    noFile: [form({ display_name: "Party" })],
    big: [form({ display_name: "Party" }, { data: Buffer.alloc((512 << 10) + 1, 1) })],
    exactly: [form({ display_name: "Party" }, { data: Buffer.alloc(512 << 10, 1) })],
    copyableBad: [form({ display_name: "Party", copyable: "yes" }, small)],
    displayEmpty: [form({ display_name: "  " }, small)],
    displayLong: [form({ display_name: "x".repeat(33) }, small)],
    displaySteer: [form({ display_name: "a\u202eb" }, small)],
    nameBad: [form({ display_name: "Party", name: "Bad Name" }, small)],
    nameShort: [form({ display_name: "Party", name: "a" }, small)],
    slugFail: [form({ display_name: "!!" }, small)],
    garbage: [form({ display_name: "Garbage" }, { data: Buffer.from("not an image at all") })],
    huge: [form({ display_name: "Huge" }, { data: pngHeader(3000, 3000) })],
    zero: [form({ display_name: "Zero" }, { data: pngHeader(0, 5) })],
    animWebp: [form({ display_name: "Webp" }, { data: Buffer.from("RIFF\x10\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00", "latin1") })],
    badGif: [form({ display_name: "Bad gif" }, { data: Buffer.from("GIF89a\x01\x00\x01\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b", "latin1") })],
    queryBad: [form({ display_name: "Party" }, small), {}, "?a=%zz"],
  };
  for (const [k, [body, headers = {}, query = ""]] of Object.entries(cases)) out[`create ${k}`] = sum(await send("POST", E + query, next(), body, headers));

  // ---- create: images and what is stored
  const made = {};
  const create = async (key, path, user, fields, file) => {
    const r = await send("POST", path, user, form(fields, file));
    out[`create ${key}`] = sum(r);
    out[`files ${key}`] = files(r.json?.data);
    made[key] = r.json?.data;
    return r;
  };
  await create("png", E, "alice", { display_name: "  Çılgın Kedi ", copyable: "true" }, { data: png(300, 150, (x, y) => [x % 256, y % 256, 90, 255]) });
  await create("tiny", E, next(), { display_name: "Tiny", name: " tiny_one " }, { data: png(20, 10) });
  await create("alpha", E, next(), { display_name: "Alpha" }, { data: png(200, 400, (x) => [10, 20, 30, x % 255]) });
  const frames = [0, 1, 2].map((i) => ({ x: i * 10, y: 0, w: 60, h: 50, delay: 5 + i * 3, disposal: i === 1 ? 2 : 1, index: (x, y) => (x + y + i) % 4 }));
  await create("gif", E, next(), { display_name: "Dance" }, { data: gif(200, 100, frames, 3) });
  await create("gifNoLoop", E, next(), { display_name: "Dance two" }, { data: gif(90, 90, frames.slice(0, 2), null) });
  await create("gifOne", E, next(), { display_name: "Still gif" }, { data: gif(40, 30, frames.slice(0, 1).map((f) => ({ ...f, x: 0 }))) });
  out["create taken"] = sum(await send("POST", E, next(), form({ display_name: "Tiny", name: "tiny_one" }, small)));
  out["create takenSlug"] = sum(await send("POST", E, next(), form({ display_name: "cilgin kedi" }, small)));
  out.list = sum(await send("GET", E, "bob"));
  out.mine = sum(await send("GET", "/api/users/me/emojis", "alice"));

  // ---- the caps: 100 static and 50 animated
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url) SELECT 'fill'||g,'s1','f'||g,'F',0,'/api/uploads/x'||g FROM generate_series(1,96) g`);
  out["create capStaticOk"] = sum(await send("POST", E, next(), form({ display_name: "Last one" }, small)));
  out["create capStatic"] = sum(await send("POST", E, next(), form({ display_name: "One more" }, small)));
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,animated,file_url) SELECT 'afill'||g,'s1','af'||g,'F',1,'/api/uploads/ax'||g FROM generate_series(1,48) g`);
  out["create capBoth"] = sum(await send("POST", E, next(), form({ display_name: "Over" }, small)));
  q(`DELETE FROM server_emojis WHERE id LIKE 'fill%' OR id LIKE 'afill%'`);

  // ---- update
  const em = (k) => `${E}/${made[k]?.id}`;
  const patch = (path, user, body) => send("PATCH", path, user, typeof body === "string" ? body : JSON.stringify(body), { "Content-Type": "application/json" });
  const updates = {
    empty: "", nullBody: "null", array: "[]", noFields: {}, badJson: "{", nameBad: { name: "No" }, nameTrim: { name: " renamed " },
    display: { DISPLAY_NAME: " New name " }, displayBad: { display_name: "" }, wrongType: { name: 5 }, nullName: { name: null },
    taken: { name: "tiny_one" }, trailing: '{"display_name":"Trail"} garbage', big: `{"display_name":"B${" ".repeat(5000)}"}`,
  };
  for (const [k, body] of Object.entries(updates)) out[`update ${k}`] = sum(await patch(em("png"), "alice", body));
  out["update notFound"] = sum(await patch(`${E}/0000000000000000`, "alice", { name: "zz" }));
  out["update copyableCreator"] = sum(await patch(em("png"), "alice", { copyable: false }));
  out["update copyableOther"] = sum(await patch(em("png"), "act1", { copyable: true }));
  out["update copyableSame"] = sum(await patch(em("png"), "act1", { copyable: false, display_name: "Same" }));
  q(`UPDATE server_emojis SET created_by=NULL WHERE id='${made.tiny?.id}'`);
  out["update orphanOn"] = sum(await patch(em("tiny"), "act2", { copyable: true }));
  q(`UPDATE server_emojis SET copyable=1 WHERE id='${made.tiny?.id}'`);
  out["update orphanOff"] = sum(await patch(em("tiny"), "act2", { copyable: false }));
  q(`UPDATE server_emojis SET cloned_from='abc' WHERE id='${made.alpha?.id}'`);
  out["update locked"] = sum(await patch(em("alpha"), "alice", { copyable: true }));
  q(`UPDATE server_emojis SET copyable=2 WHERE id='${made.gifOne?.id}'`);
  out["update badBool"] = sum(await patch(em("gifOne"), "alice", { name: "zz" }));
  out.listBadBool = sum(await send("GET", E, "bob"));
  q(`UPDATE server_emojis SET copyable=0 WHERE id='${made.gifOne?.id}'`);

  // ---- stickers
  await create("sticker", S, "alice", { display_name: "Wave", description: "  hello there ", tags: "Hi, hi ,wave,,  ", copyable: "true" }, { data: png(640, 640) });
  await create("stickerGif", S, next(), { display_name: "Spin", tags: "a,b,c,d,e" }, { data: gif(400, 200, frames, 0) });
  out["create stickerTags"] = sum(await send("POST", S, next(), form({ display_name: "T", tags: "a,b,c,d,e,f" }, small)));
  out["create stickerTagLong"] = sum(await send("POST", S, next(), form({ display_name: "T", tags: "x".repeat(21) }, small)));
  out["create stickerDesc"] = sum(await send("POST", S, next(), form({ display_name: "T", description: "a\nb" }, small)));
  out["create stickerBig"] = sum(await send("POST", S, next(), form({ display_name: "T" }, { data: Buffer.alloc((512 << 10) + 1, 1) })));
  const st = (k) => `${S}/${made[k]?.id}`;
  out["update stickerTags"] = sum(await patch(st("sticker"), "alice", { tags: ["<b>", " x ", "X", null] }));
  out["update stickerTagsBad"] = sum(await patch(st("sticker"), "alice", { tags: ["a,b"] }));
  out["update stickerTagsType"] = sum(await patch(st("sticker"), "alice", { tags: [1] }));
  out["update stickerDesc"] = sum(await patch(st("sticker"), "alice", { description: " new & <desc> " }));
  out["update stickerNone"] = sum(await patch(st("sticker"), "alice", { tags: null }));
  out["update stickerLocked"] = sum(await patch(st("sticker"), "act3", { copyable: false }));
  q(`UPDATE server_stickers SET tags='not json' WHERE id='${made.stickerGif?.id}'`);
  out.stickers = sum(await send("GET", S, "bob"));
  out.stickersMine = sum(await send("GET", "/api/users/me/stickers", "carol"));
  q(`INSERT INTO server_stickers(id,server_id,name,display_name,file_url) SELECT 'sfill'||g,'s1','sf'||g,'F','/api/uploads/sx'||g FROM generate_series(1,28) g`);
  out["create stickerCap"] = sum(await send("POST", S, next(), form({ display_name: "Cap" }, small)));
  q(`DELETE FROM server_stickers WHERE id LIKE 'sfill%'`);

  // ---- clone
  const C = "/api/servers/s2/emojis/clone", CS = "/api/servers/s2/stickers/clone";
  const clone = (path, user, body) => send("POST", path, user, typeof body === "string" ? body : JSON.stringify(body), { "Content-Type": "application/json" });
  out["clone badBody"] = sum(await clone(C, "alice", "{"));
  out["clone badId"] = sum(await clone(C, "alice", { source_id: "XYZ" }));
  out["clone unknown"] = sum(await clone(C, "alice", { source_id: "0123456789abcdef" }));
  out["clone badName"] = sum(await clone(C, "alice", { source_id: made.png?.id, name: "Bad!" }));
  out["clone notCopyable"] = sum(await clone(C, "alice", { source_id: made.tiny?.id }));
  q(`UPDATE server_emojis SET copyable=1 WHERE id='${made.png?.id}'`);
  out["clone sameServer"] = sum(await clone("/api/servers/s1/emojis/clone", "alice", { source_id: made.png?.id }));
  out["clone notMember"] = sum(await clone("/api/servers/s3/emojis/clone", "carol", { source_id: made.png?.id }));
  let r = await clone(C, "alice", { source_id: made.png?.id, name: "  " });
  out["clone ok"] = sum(r); out["files clone ok"] = files(r.json?.data);
  out["clone again"] = sum(await clone(C, "alice", { source_id: made.png?.id }));
  r = await clone(C, "alice", { source_id: made.png?.id, NAME: "other_name" });
  out["clone renamed"] = sum(r);
  out["clone ofClone"] = sum(await clone("/api/servers/s3/emojis/clone", "carol", { source_id: r.json?.data?.id }));
  q(`UPDATE server_emojis SET copyable=1, cloned_from=NULL WHERE id='${made.gif?.id}'`);
  r = await clone(C, "alice", { source_id: made.gif?.id });
  out["clone gif"] = sum(r); out["files clone gif"] = files(r.json?.data);
  q(`UPDATE server_emojis SET copyable=1 WHERE id='${made.gifNoLoop?.id}'`);
  rmSync(join(dir, "emojis", `${made.gifNoLoop?.id}.gif`), { force: true });
  out["clone missingFile"] = sum(await clone(C, "alice", { source_id: made.gifNoLoop?.id }));
  r = await clone(CS, "alice", { source_id: made.sticker?.id });
  out["clone sticker"] = sum(r); out["files clone sticker"] = files(r.json?.data);
  out["clone stickerAsEmoji"] = sum(await clone(C, "alice", { source_id: made.sticker?.id }));

  // ---- delete
  out["delete ok"] = sum(await send("DELETE", em("gif"), "alice"));
  out["files deleted"] = { url: stored(made.gif?.url), animated: stored(made.gif?.animated_url) };
  out["delete again"] = sum(await send("DELETE", em("gif"), "alice"));
  out["delete sticker"] = sum(await send("DELETE", st("stickerGif"), "alice"));
  out["delete wrongServer"] = sum(await send("DELETE", `/api/servers/s2/emojis/${made.png?.id}`, "alice"));

  // ---- the shared upload limiter: 20 a minute
  const burst = [];
  for (let i = 0; i < 22; i++) burst.push((await send("POST", E, "carol", form({ display_name: "x" }))).status);
  out.burst = burst;
  out.burstLast = sum(await send("POST", "/api/servers/s2/emojis/clone", "carol", "{}", { "Content-Type": "application/json" }));
  out.tables = h.tables();
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
