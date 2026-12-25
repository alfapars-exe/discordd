// GET /api/uploads/... on a fresh database: the path rules, who may read
// what (channel, group DM, DM, report and feedback attachments, the public
// asset columns, the soundboard/ and badges/ prefixes), the Bearer header
// and the hichat_media cookie, bot tokens (hb_...) in the header, the
// sniffed type and the inline/attachment
// split, and http.ServeContent: Last-Modified, the conditional headers,
// single and multipart ranges, 416s and HEAD.
// Usage: node contract/parity/uploads-serve.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, users, as } = h;
const base = `http://127.0.0.1:${port}`;
const dir = join(h.runDir, "data", "uploads");
const MTIME = new Date("2025-12-21T10:00:00.250Z");

const put = (name, bytes) => {
  const p = join(dir, ...name.split("/"));
  mkdirSync(join(p, ".."), { recursive: true });
  writeFileSync(p, bytes);
  utimesSync(p, MTIME, MTIME);
};
const HEADERS = ["content-type", "content-disposition", "cache-control", "x-content-type-options", "content-security-policy",
  "accept-ranges", "content-range", "last-modified", "content-length", "content-encoding", "etag"];
const get = async (path, headers = {}, method = "GET") => {
  const r = await fetch(base + path, { method, headers });
  const buf = Buffer.from(await r.arrayBuffer());
  const hs = {};
  let boundary = null;
  for (const k of HEADERS) {
    let v = r.headers.get(k);
    if (k === "content-type" && v?.startsWith("multipart/byteranges; boundary=")) {
      boundary = v.slice(31);
      v = "multipart/byteranges; boundary=B";
    }
    if (k === "content-security-policy" && v && v !== "sandbox") v = "csp";
    hs[k] = v;
  }
  let body = buf.toString("latin1");
  if (boundary) body = body.split(boundary).join("B");
  if (body.length > 300) body = `${buf.length} bytes sha256 ${createHash("sha256").update(buf).digest("hex").slice(0, 16)}`;
  return [r.status, hs, h.anon(body)];
};

const out = {};
try {
  await h.register(["alice", "bob", "carol", "admin"]);
  const id = (u) => users[u].id;
  q(`UPDATE users SET is_platform_admin=1 WHERE username='admin'`);
  // The media cookie of a fresh login.
  const login = await fetch(`${base}/api/auth/login`, { method: "POST", headers: { "Content-Type": "application/json", "X-Forwarded-For": "198.51.100.7" },
    body: JSON.stringify({ username: "bob", password: "password123" }) });
  const media = (login.headers.getSetCookie?.() ?? []).map((c) => c.split(";")[0]).find((c) => c.startsWith("hichat_media=")) ?? "";
  out.mediaCookie = media ? "set" : `missing ${login.status}`;

  // Files on disk.
  const png = Buffer.concat([Buffer.from("89504e470d0a1a0a0000000d49484452", "hex"), Buffer.alloc(40, 7)]);
  put("0123456789abcdef_avatar.png", png);
  put("fedcba9876543210_page.html", "<html><body>hi</body></html>");
  const TXT = "1111111111111111_caf\u00e9 'x';.txt";
  put(TXT, "hello text file body\n");
  put("2222222222222222_clip.ogg", Buffer.concat([Buffer.from("OggS\0"), Buffer.alloc(20, 1)]));
  put("3333333333333333_doc.bin", Buffer.from([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]));
  put("soundboard/aaaaaaaaaaaaaaaa_horn.mp3", Buffer.concat([Buffer.from("ID3"), Buffer.alloc(30, 2)]));
  put("badges/b.png", png);
  put("4444444444444444_chan.png", png);
  put("5555555555555555_dm.png", png);
  put("6666666666666666_report.png", png);
  put("7777777777777777_fb.png", png);
  put("8888888888888888_group.png", png);
  put("9999999999999999_orphan.png", png);
  put("emojis/abababababababab.png", png);
  put("0000000000000000_", "x");
  mkdirSync(join(dir, "adir"), { recursive: true });

  q(`UPDATE users SET avatar_url='/api/uploads/0123456789abcdef_avatar.png', banner_url='/api/uploads/fedcba9876543210_page.html',
       wallpaper_url='/api/uploads/${TXT.replace(/'/g, "''")}' WHERE username='alice'`);
  q(`INSERT INTO servers(id,name,owner_id,icon_url,banner_url) VALUES ('s1','S1','${id("alice")}','/api/uploads/2222222222222222_clip.ogg','/api/uploads/3333333333333333_doc.bin')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'), ('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default) VALUES ('r1','s1','@everyone','#000000',0,${(1 << 11) | (1 << 12)},1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("bob")}','r1','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('c1','s1','general','text',0)`);
  // A thread without a parent: the permission lookup fails.
  q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','thread','thread',1)`);
  q(`INSERT INTO messages(id,channel_id,user_id,content) VALUES ('m1','c1','${id("alice")}','hi'), ('m2','t1','${id("alice")}','hi')`);
  q(`INSERT INTO attachments(id,message_id,filename,file_url) VALUES ('a1','m1','chan.png','/api/uploads/4444444444444444_chan.png'),
       ('a2','m2','orphan.png','/api/uploads/9999999999999999_orphan.png')`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id) VALUES ('dm1','${id("alice")}','${id("bob")}')`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content) VALUES ('dmm1','dm1','${id("alice")}','x')`);
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url) VALUES ('da1','dmm1','dm.png','/api/uploads/5555555555555555_dm.png')`);
  q(`INSERT INTO reports(id,reporter_id,reported_user_id,reason,description) VALUES ('rp1','${id("bob")}','${id("alice")}','spam','d')`);
  q(`INSERT INTO report_attachments(id,report_id,filename,file_url) VALUES ('ra1','rp1','report.png','/api/uploads/6666666666666666_report.png')`);
  q(`INSERT INTO feedback_tickets(id,user_id,type,subject,content) VALUES ('ft1','${id("carol")}','bug','s','c')`);
  q(`INSERT INTO feedback_attachments(id,ticket_id,filename,file_url) VALUES ('fa1','ft1','fb.png','/api/uploads/7777777777777777_fb.png')`);
  q(`INSERT INTO group_dm_channels(id,owner_id,name,call_room_key) VALUES ('g1','${id("carol")}','G','k1')`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('g1','${id("carol")}')`);
  q(`INSERT INTO group_dm_messages(id,group_id,user_id,content,key_epoch) VALUES ('gm1','g1','${id("carol")}','x',1)`);
  q(`INSERT INTO group_dm_attachments(id,group_message_id,filename,file_url) VALUES ('ga1','gm1','group.png','/api/uploads/8888888888888888_group.png')`);
  q(`INSERT INTO server_emojis(id,server_id,name,display_name,file_url) VALUES ('e1','s1','party','Party','/api/uploads/emojis/abababababababab.png')`);

  // ---- path rules
  for (const p of ["", "..", "a/../b", "a\\b", "%5Cx", "a//b", "./x", "x/", "%2e%2e/x", "adir", "missing.png", "0000000000000000_"]) {
    out[`path ${p}`] = await get(`/api/uploads/${p}`);
  }
  // ---- public assets and their types
  const av = "/api/uploads/0123456789abcdef_avatar.png";
  out.avatar = await get(av);
  out.avatarHead = await get(av, {}, "HEAD");
  out.html = await get("/api/uploads/fedcba9876543210_page.html");
  out.text = await get(`/api/uploads/${encodeURIComponent(TXT)}`);
  out.ogg = await get("/api/uploads/2222222222222222_clip.ogg");
  out.bin = await get("/api/uploads/3333333333333333_doc.bin");
  out.sound = await get("/api/uploads/soundboard/aaaaaaaaaaaaaaaa_horn.mp3");
  out.soundMissing = await get("/api/uploads/soundboard/missing.mp3");
  out.badge = await get("/api/uploads/badges/b.png");
  out.emoji = await get("/api/uploads/emojis/abababababababab.png");
  out.post = await get(av, {}, "POST");

  // ---- attachments and who may read them
  const auth = (u) => as(u);
  for (const [k, p] of [["chan", "4444444444444444_chan.png"], ["orphan", "9999999999999999_orphan.png"], ["dm", "5555555555555555_dm.png"],
    ["report", "6666666666666666_report.png"], ["fb", "7777777777777777_fb.png"], ["group", "8888888888888888_group.png"]]) {
    const path = `/api/uploads/${p}`;
    out[`${k} anon`] = await get(path);
    for (const u of ["alice", "bob", "carol", "admin"]) out[`${k} ${u}`] = await get(path, auth(u));
    out[`${k} cookie`] = await get(path, { Cookie: `a=1; ${media}` });
  }
  out.badBearer = await get("/api/uploads/4444444444444444_chan.png", { Authorization: "Bearer nope", Cookie: media });
  out.basicAuth = await get("/api/uploads/4444444444444444_chan.png", { Authorization: "Basic x", Cookie: media });
  out.quotedCookie = await get("/api/uploads/4444444444444444_chan.png", { Cookie: media.replace("=", '="') + '"' });
  out.botCookie = await get("/api/uploads/4444444444444444_chan.png", { Cookie: "hichat_media=hb_abc" });

  // ---- bot tokens (hb_...): accepted in Authorization only, then the same
  // rules as for a person
  const bots = {};
  for (const name of ["bot_member", "bot_outsider", "bot_admin", "bot_revoked", "bot_banned", "bot_deleted", "bot_disabled", "bot_human"]) {
    const r = await h.call("POST", "/api/bots", JSON.stringify({ username: name }), as("alice"));
    bots[name] = { id: r.json?.data?.bot?.id, token: r.json?.data?.token };
    if (!bots[name].token?.startsWith("hb_")) out[`botCreate ${name}`] = [r.status, h.anon(r.text)];
  }
  const bot = (name) => ({ Authorization: `Bearer ${bots[name].token}` });
  const used = () => q(`SELECT b.username, t.last_used_at IS NOT NULL FROM bot_tokens t JOIN users b ON b.id=t.bot_user_id ORDER BY b.username`);
  const member = bots.bot_member.id;
  put("abcdefabcdefabcd_botdm.png", png);
  put("bcdefabcdefabcde_botreport.png", png);
  put("cdefabcdefabcdef_botfb.png", png);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${member}')`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${member}','r1','s1')`);
  q(`INSERT INTO group_dm_members(group_id,user_id) VALUES ('g1','${member}')`);
  q(`INSERT INTO dm_channels(id,user1_id,user2_id) VALUES ('dm2','${id("carol")}','${member}')`);
  q(`INSERT INTO dm_messages(id,dm_channel_id,user_id,content) VALUES ('dmm2','dm2','${id("carol")}','x')`);
  q(`INSERT INTO dm_attachments(id,dm_message_id,filename,file_url) VALUES ('da2','dmm2','botdm.png','/api/uploads/abcdefabcdefabcd_botdm.png')`);
  q(`INSERT INTO reports(id,reporter_id,reported_user_id,reason,description) VALUES ('rp2','${member}','${id("alice")}','spam','d')`);
  q(`INSERT INTO report_attachments(id,report_id,filename,file_url) VALUES ('ra2','rp2','botreport.png','/api/uploads/bcdefabcdefabcde_botreport.png')`);
  q(`INSERT INTO feedback_tickets(id,user_id,type,subject,content) VALUES ('ft2','${member}','bug','s','c')`);
  q(`INSERT INTO feedback_attachments(id,ticket_id,filename,file_url) VALUES ('fa2','ft2','botfb.png','/api/uploads/cdefabcdefabcdef_botfb.png')`);
  // These five are members with the right to read, so that only the state
  // of the token decides.
  for (const name of ["bot_revoked", "bot_banned", "bot_deleted", "bot_disabled", "bot_human"]) {
    q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${bots[name].id}')`);
    q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${bots[name].id}','r1','s1')`);
  }
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${bots.bot_admin.id}'`);
  const revoke = await h.call("POST", `/api/bots/${bots.bot_revoked.id}/revoke`, "", as("alice"));
  out.botRevoke = revoke.status;
  q(`UPDATE users SET is_platform_banned=1 WHERE id='${bots.bot_banned.id}'`);
  q(`UPDATE users SET deleted_at=1766300000 WHERE id='${bots.bot_deleted.id}'`);
  q(`INSERT INTO account_lifecycle(user_id,disabled_at) VALUES ('${bots.bot_disabled.id}',1)`);
  q(`UPDATE users SET is_bot=0 WHERE id='${bots.bot_human.id}'`);
  out.botUnused = used();
  // A public file needs no credentials, whatever is sent with it.
  out.botPublic = await get(av, bot("bot_member"));
  out.botPublicBad = await get(av, { Authorization: "Bearer hb_nope" });
  out.botPublicRevoked = await get(av, bot("bot_revoked"));
  out.botAfterPublic = used();
  const kinds = [["chan", "4444444444444444_chan.png"], ["orphan", "9999999999999999_orphan.png"], ["dm", "5555555555555555_dm.png"],
    ["botdm", "abcdefabcdefabcd_botdm.png"], ["report", "6666666666666666_report.png"], ["botreport", "bcdefabcdefabcde_botreport.png"],
    ["fb", "7777777777777777_fb.png"], ["botfb", "cdefabcdefabcdef_botfb.png"], ["group", "8888888888888888_group.png"]];
  for (const [k, p] of kinds) {
    for (const name of ["bot_member", "bot_outsider", "bot_admin"]) out[`${k} ${name}`] = await get(`/api/uploads/${p}`, bot(name));
  }
  out.botAfterReads = used();
  // The bot's own DM, report and feedback files as its counterpart sees them.
  out.botdmCarol = await get("/api/uploads/abcdefabcdefabcd_botdm.png", auth("carol"));
  out.botdmBob = await get("/api/uploads/abcdefabcdefabcd_botdm.png", auth("bob"));
  out.botreportAdmin = await get("/api/uploads/bcdefabcdefabcde_botreport.png", auth("admin"));
  // Tokens that no longer stand for a bot.
  const chan = "/api/uploads/4444444444444444_chan.png";
  for (const name of ["bot_revoked", "bot_banned", "bot_deleted", "bot_disabled", "bot_human"]) {
    out[`chan ${name}`] = await get(chan, bot(name));
    out[`chanHead ${name}`] = await get(chan, bot(name), "HEAD");
  }
  // How the header has to be written, and where a bot token is not taken.
  const t = bots.bot_member.token;
  const forms = {
    unknown: { Authorization: "Bearer hb_nope" },
    prefixOnly: { Authorization: "Bearer hb_" },
    lowerScheme: { Authorization: `bearer ${t}` },
    upperScheme: { Authorization: `BEARER ${t}` },
    twoSpaces: { Authorization: `Bearer  ${t}` },
    tab: { Authorization: `Bearer\t${t}` },
    noScheme: { Authorization: t },
    basic: { Authorization: `Basic ${t}` },
    upperPrefix: { Authorization: `Bearer HB_${t.slice(3)}` },
    truncated: { Authorization: `Bearer ${t.slice(0, -1)}` },
    longer: { Authorization: `Bearer ${t}x` },
    cookieOnly: { Cookie: `hichat_media=${t}` },
    cookieAccess: { Cookie: `hichat_access=${t}` },
    unknownWithCookie: { Authorization: "Bearer hb_nope", Cookie: media },
    revokedWithCookie: { ...bot("bot_revoked"), Cookie: media },
    botWithCookie: { ...bot("bot_outsider"), Cookie: media },
    personWithBotCookie: { ...auth("carol"), Cookie: `hichat_media=${t}` },
    query: {},
  };
  for (const [k, hs] of Object.entries(forms)) out[`botForm ${k}`] = await get(k === "query" ? `${chan}?token=${t}&access_token=${t}` : chan, hs);
  out.botHead = await get(chan, bot("bot_member"), "HEAD");
  out.botRange = await get(chan, { ...bot("bot_member"), Range: "bytes=0-3" });
  out.botHeadOutsider = await get(chan, bot("bot_outsider"), "HEAD");
  // Leaving the server ends the bot's access at once.
  q(`DELETE FROM server_members WHERE server_id='s1' AND user_id='${member}'`);
  q(`DELETE FROM user_roles WHERE server_id='s1' AND user_id='${member}'`);
  out.botLeft = await get(chan, bot("bot_member"));
  out.botUsedAtEnd = used();

  // ---- conditionals
  const lm = "Sun, 21 Dec 2025 10:00:00 GMT";
  const cond = {
    ims: { "If-Modified-Since": lm },
    imsOld: { "If-Modified-Since": "Sat, 20 Dec 2025 10:00:00 GMT" },
    imsBad: { "If-Modified-Since": "yesterday" },
    imsRfc850: { "If-Modified-Since": "Sunday, 21-Dec-25 10:00:00 GMT" },
    imsAnsi: { "If-Modified-Since": "Sun Dec 21 10:00:00 2025" },
    ius: { "If-Unmodified-Since": "Sat, 20 Dec 2025 10:00:00 GMT" },
    iusOk: { "If-Unmodified-Since": lm },
    ifMatch: { "If-Match": '"abc"' },
    ifMatchStar: { "If-Match": "*" },
    inmStar: { "If-None-Match": "*" },
    inmTag: { "If-None-Match": '"abc", W/"d"', "If-Modified-Since": lm },
    range: { Range: "bytes=0-9" },
    rangeSuffix: { Range: "bytes=-5" },
    rangeOpen: { Range: "bytes=50-" },
    rangeMulti: { Range: "bytes=0-1, 4-6" },
    rangeOverlapBig: { Range: "bytes=0-, 0-" },
    range416: { Range: "bytes=999-" },
    rangeBad: { Range: "bytes=5-2" },
    rangeUnit: { Range: "items=0-1" },
    rangeEmpty: { Range: "bytes=" },
    ifRangeDate: { Range: "bytes=0-3", "If-Range": lm },
    ifRangeOld: { Range: "bytes=0-3", "If-Range": "Sat, 20 Dec 2025 10:00:00 GMT" },
    ifRangeTag: { Range: "bytes=0-3", "If-Range": '"x"' },
  };
  for (const [k, hs] of Object.entries(cond)) out[`cond ${k}`] = await get(av, hs);
  out.headRange = await get(av, { Range: "bytes=0-3" }, "HEAD");
  out.rangeHtml = await get("/api/uploads/fedcba9876543210_page.html", { Range: "bytes=0-5,8-9" });
  out.range416Html = await get("/api/uploads/fedcba9876543210_page.html", { Range: "bytes=500-" });
} catch (e) {
  out.crash = String(e.stack);
}
await new Promise((r) => setTimeout(r, 300));
out.accessLog = h.accessLog(/\/uploads\//);
h.done(out);
