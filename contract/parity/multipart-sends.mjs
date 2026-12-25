// Multipart (file) sends on a fresh database, with the hub frames every
// participant's socket receives: channel Message.Create (sniffed types,
// attachment slots, 207 partial failures, the request hash and its replay),
// the legacy DM send (files added after the message) and the idempotent one
// (dmstage_ files committed with the message, replay and refusals), and the
// group DM send (claimed types, file key indexes, the send operation and
// its completion). Also: the form limits (file count, the per-file cap of
// UPLOAD_MAX_SIZE) and the DM message limiter that 1:1 and group sends
// share. Run once per server and diff.
// Usage: node contract/parity/multipart-sends.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { mkdirSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "./harness.mjs";
import { wsClients, multipart, PNG_1x1, diskNames } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const area = join(tmpdir(), `hichat-parity-multipart-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
mkdirSync(uploads, { recursive: true });
process.env.UPLOAD_DIR = uploads;
process.env.UPLOAD_MAX_SIZE = "1048576";
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Random 16-hex prefixes (ids, disk names) are labelled by harness.anon;
// live times keep only their zone and whether the fraction is Go-shaped.
const mask = (s) => s.replace(/(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (m, _, frac = "", zone) =>
  (m.startsWith("2025-") ? m : `TS[${zone},${/^(\.\d{0,8}[1-9])?$/.test(frac) ? "ok" : `frac${frac}`}]`));
// A DM channel's user1/user2 follow the random ids: put them in label order.
const pairs = (v) => {
  if (Array.isArray(v)) return v.map(pairs);
  if (v === null || typeof v !== "object") return v;
  const o = Object.fromEntries(Object.entries(v).map(([k, x]) => [k, pairs(x)]));
  if (typeof o.user1_id === "string" && typeof o.user2_id === "string" && o.user1_id > o.user2_id) [o.user1_id, o.user2_id] = [o.user2_id, o.user1_id];
  // Members joined in one transaction tie on joined_at, then go by their
  // random ids: list them by name.
  if (Array.isArray(o.members)) o.members.sort((a, b) => String(a.username ?? nameOf(a.id ?? a.user_id)).localeCompare(String(b.username ?? nameOf(b.id ?? b.user_id))));
  return o;
};
const nameOf = (uid) => Object.keys(users).find((u) => users[u].id === uid) ?? String(uid);
const norm = (v) => (v === undefined ? null : pairs(JSON.parse(mask(anon(diskNames(h, JSON.stringify(v)))))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.retry ?? null, r.cache ?? null,
  r.json === null ? anon(r.text) : norm(r.json?.data)];
const rows = (sql) => mask(anon(diskNames(h, q(sql))));
// The upload directory: names with their random prefix labelled, sorted.
const disk = () => readdirSync(uploads).map((n) => anon(diskNames(h, n))).sort();

const big = Buffer.alloc(1048577, 7);
const text = Buffer.from("hello <file> & co\n");

const out = {};
try {
  const names = ["owner", "alice", "bob", "dave", "erin", "gown", "gali", "gbob", "lim"];
  await h.register(names);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, ATTACH = 1 << 15;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob"].map((u) => `('s1','${id(u)}')`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND | ATTACH},1,0,0,${T}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T})`);
  const friends = [["dave", "erin"], ["gown", "gali"], ["gown", "gbob"], ["lim", "gown"], ["lim", "gali"]];
  q(`INSERT INTO friendships(id,user_id,friend_id,status) VALUES ${friends.map(([a, b], i) => `('f${i}','${id(a)}','${id(b)}','accepted')`).join(",")}`);
  q(`INSERT INTO user_devices(user_id,device_id,identity_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id) VALUES
     ('${id("gown")}','gd','ik','sp',1,'sig',1), ('${id("lim")}','ld','ik','sp',1,'sig',1), ('${id("dave")}','dd','ik','sp',1,'sig',1)`);

  const mp = async (path, u, fields, files, headers = {}) => {
    const { body, type } = multipart(fields, files);
    return sum(await call("POST", path, body, { ...as(u), "Content-Type": type, ...headers }));
  };
  const json = async (method, path, body, u) => sum(await call(method, path, body === null ? null : JSON.stringify(body), as(u)));

  const ws = wsClients(h, port, { fix: pairs });
  const c = {};
  for (const u of ["alice", "bob", "dave", "erin", "gown", "gali", "gbob"]) c[u] = await ws.open(u);
  await ws.drain(c);
  // Each step waits for the outboxes to publish, then takes every frame.
  const step = async () => {
    for (let i = 0; i < 60; i++) {
      const left = q(`SELECT (SELECT count(*) FROM channel_delivery_outbox WHERE published_at IS NULL AND ready) + (SELECT count(*) FROM dm_delivery_outbox WHERE published_at IS NULL AND ready)`);
      if (left === "0") break;
      await sleep(100);
    }
    return ws.step(c, 600);
  };

  // ---- channel sends (alice)
  const C = "/api/servers/s1/channels/t1/messages";
  out.chSend = await mp(C, "alice", [["content", "with files <b>"]],
    [["files", "pic.png", "text/plain", PNG_1x1], ["files", "notes.txt", null, text], ["files", "a/../evil name.bin", "application/x-thing; q=1", Buffer.from([0, 1, 2, 3])]]);
  out.chSendFrames = await step();
  out.chOnlyFiles = await mp(C, "alice", [], [["files", "only.png", "image/png", PNG_1x1]]);
  out.chPartial = await mp(C, "alice", [["content", "partial"]], [["files", "ok.txt", "text/plain", text], ["files", "big.bin", "application/octet-stream", big]]);
  out.chPartialFrames = await step();
  out.chTooMany = await mp(C, "alice", [["content", "x"]], Array.from({ length: 11 }, (_, i) => ["files", `f${i}.txt`, "text/plain", text]));
  out.chTooManyMixed = await mp(C, "alice", [["content", "x"]], Array.from({ length: 11 }, (_, i) => [i % 2 ? "files" : "other", `f${i}.txt`, "text/plain", text]));
  await sleep(5200);
  out.chSmuggle = await mp(C, "alice", [["content", "x"], ["ciphertext", "abc"]], []);
  out.chE2eeHalf = await mp(C, "alice", [["encryption_version", "1"], ["ciphertext", "abc"]], []);
  out.chE2ee = await mp(C, "alice", [["encryption_version", "1"], ["ciphertext", "Y2k="], ["sender_device_id", "dev"], ["e2ee_metadata", "{\"k\":1}"], ["content", "dropped?"]],
    [["files", "blob.bin", "image/png; x=y", Buffer.from("not really a png")]]);
  out.chEmpty = await mp(C, "alice", [["content", "  "]], []);
  out.chBadForm = sum(await call("POST", C, "--x--", { ...as("alice"), "Content-Type": "multipart/form-data; boundary=x" }));
  out.chNoBoundary = sum(await call("POST", C, "x", { ...as("alice"), "Content-Type": "multipart/form-data" }));
  await sleep(5200);
  const key = "k".repeat(20);
  const keyed = [["files", "same.txt", "text/plain", text]];
  out.chKeyed = await mp(C, "alice", [["content", "keyed"], ["client_message_id", key]], keyed);
  out.chKeyedReplay = await mp(C, "alice", [["content", "keyed"], ["client_message_id", key]], keyed);
  out.chKeyedOtherFile = await mp(C, "alice", [["content", "keyed"], ["client_message_id", key]], [["files", "same.txt", "text/plain", Buffer.from("other")]]);
  out.chKeyedOtherName = await mp(C, "alice", [["content", "keyed"], ["client_message_id", key]], [["files", "renamed.txt", "text/plain", text]]);
  out.chNotMember = await mp(C, "dave", [["content", "x"]], [["files", "a.txt", "text/plain", text]]);
  out.chKeyedFrames = await step();
  out.chHistory = await json("GET", `${C}?limit=20`, null, "bob");
  out.chRows = {
    attachments: rows(`SELECT string_agg(concat_ws(' ', message_id, filename, file_url, coalesce(file_size::text,'-'), coalesce(mime_type,'-'), coalesce(channel_file_index::text,'-')), E'\n' ORDER BY (SELECT source_sequence FROM messages WHERE id=message_id), channel_file_index) FROM attachments`),
    jobs: rows(`SELECT string_agg(concat_ws(' ', message_id, file_index, filename, status, coalesce(error,'-'), attachment_id IS NOT NULL), E'\n' ORDER BY (SELECT source_sequence FROM messages WHERE id=message_id), file_index) FROM channel_attachment_jobs`),
    outbox: rows(`SELECT string_agg(concat_ws(' ', message_id, op, ready, published_at IS NOT NULL), E'\n' ORDER BY (SELECT source_sequence FROM messages WHERE id=message_id), op) FROM channel_delivery_outbox`),
    sends: rows(`SELECT string_agg(concat_ws(' ', client_message_id, message_id), E'\n') FROM channel_send_operations`),
  };
  out.diskAfterChannel = disk();

  // ---- DM sends (dave -> erin)
  const dm = (await call("POST", "/api/dms", JSON.stringify({ user_id: id("erin") }), as("dave"))).json?.data?.id;
  await step();
  const D = `/api/dms/${dm}/messages`;
  out.dmSend = await mp(D, "dave", [["content", "dm files"], ["client_message_id", "ignored-key-123456"], ["reply_to_id", ""]],
    [["files", "pic.png", "text/plain", PNG_1x1], ["files", "notes.txt", null, text]]);
  out.dmSendFrames = await step();
  out.dmPartial = await mp(D, "dave", [], [["files", "big.bin", null, big], ["files", "ok.txt", "text/plain", text]]);
  out.dmPartialFrames = await step();
  out.dmNoContent = await mp(D, "dave", [], []);
  out.dmSmuggle = await mp(D, "dave", [["content", "plain"], ["ciphertext", "ignored"]], []);
  out.dmE2eeHalf = await mp(D, "dave", [["encryption_version", "1"], ["ciphertext", "abc"]], []);
  out.dmTooMany = await mp(D, "dave", [["content", "x"]], Array.from({ length: 11 }, (_, i) => ["files", `f${i}.txt`, "text/plain", text]));
  await sleep(5200);
  const I = `${D}/idempotent`;
  const dkey = "dm-key-0123456789";
  const dfiles = [["files", "a.png", "image/png", PNG_1x1], ["files", "b.txt", "text/plain", text]];
  out.dmIdem = await mp(I, "dave", [["content", "idem"], ["client_message_id", dkey]], dfiles);
  out.dmIdemFrames = await step();
  out.dmIdemReplay = await mp(I, "dave", [["content", "idem"], ["client_message_id", dkey]], dfiles);
  out.dmIdemOther = await mp(I, "dave", [["content", "idem"], ["client_message_id", dkey]], [["files", "a.png", "image/png", PNG_1x1]]);
  out.dmIdemNoKey = await mp(I, "dave", [["content", "x"]], dfiles);
  out.dmIdemBadKey = await mp(I, "dave", [["content", "x"], ["client_message_id", "short"]], dfiles);
  await sleep(5200);
  out.dmIdemField = await mp(I, "dave", [["content", "x"], ["client_message_id", "dm-key-field-000001"]], [["other", "x.txt", "text/plain", text]]);
  out.dmIdemBig = await mp(I, "dave", [["content", "x"], ["client_message_id", "dm-key-big-0000001"]], [["files", "ok.txt", "text/plain", text], ["files", "big.bin", null, big]]);
  out.dmIdemNotMember = await mp(I, "alice", [["content", "x"], ["client_message_id", "dm-key-other-00001"]], dfiles);
  out.dmIdemTextOnly = await mp(I, "dave", [["content", "text only"], ["client_message_id", "dm-key-text-000001"]], []);
  out.dmIdemE2ee = await mp(I, "dave", [["encryption_version", "1"], ["ciphertext", "Y2k="], ["sender_device_id", "dd"], ["client_message_id", "dm-key-e2ee-000001"]],
    [["files", "enc.bin", "image/png; a=b", Buffer.from("opaque")]]);
  out.dmIdemFrames2 = await step();
  out.dmHistory = await json("GET", `${D}?limit=20`, null, "erin");
  out.dmRows = {
    attachments: rows(`SELECT string_agg(concat_ws(' ', dm_message_id, filename, file_url, coalesce(file_size::text,'-'), coalesce(mime_type,'-'), coalesce(upload_index::text,'-')), E'\n' ORDER BY (SELECT created_at FROM dm_messages WHERE id=dm_message_id), filename) FROM dm_attachments`),
    receipts: rows(`SELECT string_agg(concat_ws(' ', request_id, message_id), E'\n' ORDER BY request_id) FROM dm_send_receipts`),
  };
  out.diskAfterDM = disk();

  // ---- group sends (gown with gali, gbob)
  const G = "/api/group-dms";
  const g = (await call("POST", G, JSON.stringify({ name: "files", user_ids: [id("gali"), id("gbob")] }), as("gown"))).json?.data?.id;
  out.groupFrames = norm(await step());
  const epoch = String(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${g}'`));
  const GM = `${G}/${g}/messages`;
  const gfields = (extra = []) => [["ciphertext", "c<1>"], ["sender_device_id", "gd"], ["e2ee_metadata", "{\"k\":1}"], ["key_epoch", epoch], ...extra];
  out.gSend = await mp(GM, "gown", gfields(), [["files", "pic.png", "text/plain", PNG_1x1], ["files", "notes.txt", null, text]]);
  out.gSendFrames = await step();
  out.gPartial = await mp(GM, "gown", gfields(), [["files", "big.bin", "application/x", big], ["files", "ok.txt", "text/plain", text]]);
  out.gPartialFrames = await step();
  out.gNoMeta = await mp(GM, "gown", [["ciphertext", "c"], ["sender_device_id", "gd"], ["key_epoch", epoch]], []);
  out.gBadEpoch = await mp(GM, "gown", [["ciphertext", "c"], ["sender_device_id", "gd"], ["e2ee_metadata", "{}"], ["key_epoch", "x"]], []);
  out.gHugeEpoch = await mp(GM, "gown", [["ciphertext", "c"], ["sender_device_id", "gd"], ["e2ee_metadata", "{}"], ["key_epoch", "99999999999999999999"]], []);
  await sleep(5200);
  const gkey = "group-key-00000001";
  const gfiles = [["files", "a.png", "image/png", PNG_1x1], ["files", "b.txt", "text/plain", text]];
  out.gIdem = await mp(GM, "gown", gfields([["client_request_id", gkey]]), gfiles);
  out.gIdemFrames = await step();
  out.gIdemReplay = await mp(GM, "gown", gfields([["client_request_id", gkey]]), gfiles);
  out.gIdemOther = await mp(GM, "gown", gfields([["client_request_id", gkey]]), [["files", "a.png", "image/png", PNG_1x1]]);
  out.gIdemBig = await mp(GM, "gown", gfields([["client_request_id", "group-key-big-0001"]]), [["files", "big.bin", null, big]]);
  out.gIdemBadPayload = await mp(GM, "gown", [["client_request_id", "group-key-bad-0001"], ["ciphertext", " "]], gfiles);
  out.gIdemPartialKey = "group-key-part-001";
  await sleep(5200);
  out.gTooMany = await mp(GM, "gown", gfields(), Array.from({ length: 11 }, (_, i) => ["files", `f${i}.txt`, "text/plain", text]));
  out.gNotMember = await mp(GM, "dave", gfields(), gfiles);
  out.gHistory = await json("GET", `${GM}?limit=20`, null, "gali");
  out.gRows = {
    attachments: rows(`SELECT string_agg(concat_ws(' ', group_message_id, filename, file_url, coalesce(file_size::text,'-'), coalesce(mime_type,'-'), coalesce(file_key_index::text,'-')), E'\n' ORDER BY (SELECT source_sequence FROM group_dm_messages WHERE id=group_message_id), file_key_index) FROM group_dm_attachments`),
    ops: rows(`SELECT string_agg(concat_ws(' ', request_id, file_count, phase, failed_indices), E'\n' ORDER BY request_id) FROM group_dm_send_operations`),
  };
  out.diskAfterGroup = disk();

  // ---- the shared DM message limiter: ten 1:1 sends, then a group send.
  await sleep(5200);
  const lg = (await call("POST", G, JSON.stringify({ name: "lim", user_ids: [id("gown"), id("gali")] }), as("lim"))).json?.data?.id;
  const lgEpoch = Number(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${lg}'`));
  const ldm = (await call("POST", "/api/dms", JSON.stringify({ user_id: id("gown") }), as("lim"))).json?.data?.id;
  await sleep(5200);
  const limited = [];
  for (let i = 0; i < 10; i++) limited.push((await call("POST", `/api/dms/${ldm}/messages`, JSON.stringify({ content: `m${i}` }), as("lim"))).status);
  out.limiterDMs = limited;
  out.limiterGroup = await json("POST", `${G}/${lg}/messages`, { ciphertext: "c", sender_device_id: "ld", e2ee_metadata: "{}", key_epoch: lgEpoch }, "lim");
  out.limiterGroupEdit = await json("PATCH", `${G}/${lg}/messages/nope`, { ciphertext: "c", sender_device_id: "ld", key_epoch: lgEpoch }, "lim");
  await sleep(5200);
  const lgSends = [];
  for (let i = 0; i < 10; i++) lgSends.push((await call("POST", `${G}/${lg}/messages`, JSON.stringify({ ciphertext: "c", sender_device_id: "ld", e2ee_metadata: "{}", key_epoch: lgEpoch }), as("lim"))).status);
  out.limiterGroups = lgSends;
  out.limiterDMAfterGroups = await json("POST", `/api/dms/${ldm}/messages`, { content: "late" }, "lim");
  await step();

  ws.closeAll();
  out.tables = h.tables().replace(/runtime_telemetry=\d+/, "runtime_telemetry=*");
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
