// E2EE key backup and Sender Key envelopes on a fresh database: the backup
// upsert (validation, defaults, the server HMAC stored next to the blob, the
// same ENCRYPTION_KEY on both servers so the MACs compare exactly), reads
// (none, a legacy row without a MAC, a tampered row refused), delete; the
// group-session routes (device_id, channel scope, read/send permissions,
// device ownership, the legacy session_data refusal, validation order,
// recipients outside the readers, the upsert, the three-generation prune,
// reads per recipient device) and the sender-key roster without one-time
// prekeys; the 20-per-minute upload limiter. Run once per server and diff.
// Usage: node contract/parity/e2ee.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHmac, hkdfSync } from "node:crypto";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const live = (s) => s.replace(/\b(?!2025-03-04)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (_, f, z) => `<live ${z}>`);
const mask = (v) => (v === undefined ? "<no data>" : JSON.parse(live(anon(JSON.stringify(v)))));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry ?? null,
  r.json === null ? anon(r.text) : mask(r.json?.data), r.text.endsWith("\n")];
// The HMAC covers the (per-run) user id: recompute it as Go's pkg/crypto does.
const macKey = Buffer.from(hkdfSync("sha256", Buffer.from("0123456789abcdef".repeat(4), "hex"), Buffer.alloc(0), "hichat-e2ee-backup-hmac-v1", 32));
const field = (s) => { const b = Buffer.from(s); const n = Buffer.alloc(8); n.writeBigUInt64BE(BigInt(b.length)); return Buffer.concat([n, b]); };
const backupMac = (user, version, ...rest) => {
  const v = Buffer.alloc(8); v.writeBigUInt64BE(BigInt(Math.max(0, version)));
  return createHmac("sha256", macKey).update(Buffer.concat([field(user), v, ...rest.map(field)])).digest("base64");
};
// A refusal's Retry-After is 30 s plus a clock tick: Go's Windows monotonic
// clock is coarse enough to see the full 30 s (31), Rust's sees 29.99 (30).
const tick = (r) => (r[0] === 429 ? [r[0], r[1].replace(/\d+ second/, "~30 second"), r[2], r[3], [29, 30, 31].includes(Number(r[4])) ? "~30" : r[4], ...r.slice(5)] : r);
const byKey = (a) => (Array.isArray(a) ? [...a].sort((x, y) => (JSON.stringify(x) < JSON.stringify(y) ? -1 : 1)) : a);

const out = {};
try {
  await h.register(["owner", "alice", "bob", "carol", "dave", "eve"]);
  const id = (u) => users[u].id;
  const send = async (method, path, body, u = "alice") =>
    sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));

  // ---------------------------------------------------------------- key backup
  out.backupNone = await send("GET", "/api/e2ee/key-backup");
  for (const [name, body] of Object.entries({
    empty: "", syntax: "{", arr: "[]", nul: "null", obj: "{}",
    noNonce: { encrypted_data: "d" }, noSalt: { encrypted_data: "d", nonce: "n" },
    blank: { encrypted_data: " \t", nonce: "n", salt: "s" },
    typeErr: `{"version":"1","encrypted_data":"d","nonce":"n","salt":"s"}`,
    float: `{"version":1.5,"encrypted_data":"d","nonce":"n","salt":"s"}`,
  })) out[`backup_${name}`] = await send("PUT", "/api/e2ee/key-backup", body);
  out.backupPut = await send("PUT", "/api/e2ee/key-backup", `{"VERSION":3,"encrypted_data":"<blob & more>","nonce":"n1","salt":"s1"} trailing`);
  out.backupGet = await send("GET", "/api/e2ee/key-backup");
  out.backupPut2 = await send("PUT", "/api/e2ee/key-backup", { version: -2, algorithm: "xchacha", encrypted_data: "d2", nonce: "n2", salt: "s2" });
  out.backupGet2 = await send("GET", "/api/e2ee/key-backup");
  out.backupRows = anon(q(`SELECT user_id, version, algorithm, encrypted_data, nonce, salt, created_at <= updated_at FROM e2ee_key_backups ORDER BY user_id`));
  out.backupMacOk = q(`SELECT backup_hmac FROM e2ee_key_backups WHERE user_id='${id("alice")}'`) === backupMac(id("alice"), -2, "xchacha", "d2", "n2", "s2");
  q(`UPDATE e2ee_key_backups SET salt='tampered' WHERE user_id='${id("alice")}'`);
  out.backupTampered = await send("GET", "/api/e2ee/key-backup");
  q(`UPDATE e2ee_key_backups SET backup_hmac='not base64!' WHERE user_id='${id("alice")}'`);
  out.backupBadMac = await send("GET", "/api/e2ee/key-backup");
  q(`INSERT INTO e2ee_key_backups(id,user_id,version,algorithm,encrypted_data,nonce,salt,backup_hmac,created_at,updated_at)
     VALUES ('legacy01','${id("bob")}',1,'aes-256-gcm','old','on','os',NULL,TIMESTAMPTZ '2025-03-04 10:11:12.5+00',TIMESTAMPTZ '2025-03-04 10:11:13+00')`);
  out.backupLegacy = await send("GET", "/api/e2ee/key-backup", undefined, "bob");
  out.backupDelete = await send("DELETE", "/api/e2ee/key-backup");
  out.backupDeleteAgain = await send("DELETE", "/api/e2ee/key-backup");
  out.backupAfterDelete = await send("GET", "/api/e2ee/key-backup");
  out.backupBig = await send("PUT", "/api/e2ee/key-backup", JSON.stringify({ encrypted_data: "x".repeat(4 << 20), nonce: "n", salt: "s" }));

  // ---------------------------------------------------------------- group sessions
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12+00'`;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("owner")}',${T}), ('s2','Other','${id("owner")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["owner", "alice", "bob", "carol", "dave"].map((u) => `('s1','${id(u)}')`).join(",")}, ('s2','${id("owner")}'), ('s2','${id("alice")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND},1,0,0,${T}),
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('owner2','s2','Owner','#FF0000',9,512,0,1,1,${T}),
     ('mute','s1','Mute','#000000',3,${VIEW | READ},0,0,1,${T}), ('blind','s1','Blind','#000000',2,${VIEW},0,0,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),('${id("owner")}','owner2','s2'),
     ('${id("alice")}','every','s1'),('${id("bob")}','every','s1'),('${id("carol")}','blind','s1'),('${id("dave")}','mute','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T}), ('t2','s1','hidden','text',1,${T}), ('tx','s2','other','text',0,${T})`);
  q(`INSERT INTO channel_permissions(channel_id,role_id,allow,deny) VALUES ('t2','every',0,${VIEW})`);
  const dev = (u, d, n, sk = "NULL") => `('${u}${d}','${id(u)}','${d}','D ${d}','ik-${d}',${sk},'sp-${d}',${n},'sig-${d}',${n * 10},${T},TIMESTAMPTZ '2025-03-04 10:11:${10 + n}+00')`;
  q(`INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,last_seen_at,created_at) VALUES
     ${[dev("alice", "a1", 1), dev("alice", "a2", 2, "'sk-a2'"), dev("bob", "b1", 3, "''"), dev("carol", "c1", 4), dev("dave", "d1", 5), dev("owner", "o1", 6), dev("eve", "e1", 7)].join(",")}`);
  q(`INSERT INTO device_one_time_prekeys(id,device_id,user_id,prekey_id,public_key,created_at) VALUES ('k1','b1','${id("bob")}',1,'otp',${T})`);

  const gs = (ch, dev, srv = "s1") => `/api/servers/${srv}/channels/${ch}/group-sessions${dev === null ? "" : `?device_id=${dev}`}`;
  const rc = (ch, dev, srv = "s1") => `/api/servers/${srv}/channels/${ch}/sender-key-recipients${dev === null ? "" : `?device_id=${dev}`}`;
  out.rosterNoDevice = await send("GET", rc("t1", null));
  out.rosterEmptyDevice = await send("GET", rc("t1", ""));
  out.rosterNotMember = await send("GET", rc("t1", "e1"), undefined, "eve");
  out.rosterOtherServer = await send("GET", rc("tx", "a1"));
  out.rosterUnknownChannel = await send("GET", rc("nope", "a1"));
  out.rosterNoRead = await send("GET", rc("t1", "c1"), undefined, "carol");
  out.rosterNoSend = await send("GET", rc("t1", "d1"), undefined, "dave");
  out.rosterHidden = await send("GET", rc("t2", "a1"));
  out.rosterNotOwnDevice = await send("GET", rc("t1", "b1"));
  const roster = await send("GET", rc("t1", "a1"));
  roster[5] = byKey(roster[5]);
  out.roster = roster;
  const rosterOwner = await send("GET", rc("t2", "o1"), undefined, "owner");
  rosterOwner[5] = byKey(rosterOwner[5]);
  out.rosterOwnerHidden = rosterOwner;
  out.otpKept = q(`SELECT count(*) FROM device_one_time_prekeys`);

  out.readsNoRead = await send("GET", gs("t1", "c1"), undefined, "carol");
  out.readsNoSendOk = await send("GET", gs("t1", "d1"), undefined, "dave");
  out.readsNotOwn = await send("GET", gs("t1", "a1"), undefined, "bob");

  const env = (u, d, extra = {}) => ({ recipient_user_id: id(u), recipient_device_id: d, message_type: 3, ciphertext: `ct-${d}`, ...extra });
  const dist = (sid, envelopes, extra = {}) => ({ session_id: sid, version: 2, envelopes, ...extra });
  // The limiter counts per user: validation runs as bob, the rest as alice
  // and the owner, so only the last block reaches the limit.
  const posts = {};
  const post = async (body, u = "alice", dev = "a1", ch = "t1") => { posts[u] = (posts[u] ?? 0) + 1; return tick(await send("POST", gs(ch, dev), body, u)); };
  for (const [name, body] of Object.entries({
    legacy: { session_id: "s", session_data: "plain" },
    legacyNull: `{"session_data":null}`,
    legacyFolded: { session_id: "x", version: 2, envelopes: [env("bob", "b1")], SESSION_DATA: "x" },
    empty: "", syntax: "{", arr: "[]", trailing: `${JSON.stringify(dist("t", [env("bob", "b1")]))} x`,
    nul: "null", obj: "{}",
    v1: dist("s", [env("bob", "b1")], { version: 1 }),
    noEnv: dist("s", []),
    typeErr: `{"session_id":"s","version":"2","envelopes":[]}`,
    elemType: `{"session_id":"s","version":2,"envelopes":[{"message_type":"3"}]}`,
    blankUser: dist("s", [env("bob", "b1", { recipient_user_id: " " })]),
    blankDevice: dist("s", [env("bob", "b1", { recipient_device_id: "" })]),
    blankCt: dist("s", [env("bob", "b1", { ciphertext: "\n" })]),
    bigCt: dist("s", [env("bob", "b1"), env("bob", "b1", { ciphertext: "x".repeat(16385) })]),
    tooMany: dist("s", Array.from({ length: 513 }, () => env("bob", "b1"))),
    noReadRecipient: dist("s", [env("bob", "b1"), env("carol", "c1")]),
    outsider: dist("s", [env("eve", "e1")]),
  })) out[`create_${name}`] = await post(typeof body === "string" ? body : JSON.stringify(body), "bob", "b1");
  out.bobPosts = posts.bob;
  out.createNoSend = await post(JSON.stringify(dist("s", [env("bob", "b1")])), "dave", "d1");
  out.createNotOwnDevice = await post(JSON.stringify(dist("s", [env("bob", "b1")])), "owner", "a1");
  out.createForeignChannel = await post(JSON.stringify(dist("s", [env("bob", "b1")])), "alice", "a1", "tx");
  out.createOtherServer = sum(await call("POST", gs("tx", "a1", "s2"), JSON.stringify(dist("s", [env("owner", "o1")])), as("alice")));
  posts.alice++;
  out.createBigBody = await post(JSON.stringify({ ...dist("s", [env("bob", "b1")]), pad: "x".repeat(1 << 20) }), "owner", "o1");

  out.createOk = await post(JSON.stringify(dist("gen1", [env("bob", "b1"), env("alice", "a2"), env("dave", "d1"), env("bob", "b-unknown")])));
  out.rowsAfterOk = anon(q(`SELECT channel_id, sender_user_id, sender_device_id, recipient_user_id, recipient_device_id, session_id, envelope_version, message_type, ciphertext, length(id) FROM channel_sender_key_envelopes ORDER BY recipient_user_id, recipient_device_id, session_id`));
  out.createSameAgain = await post(JSON.stringify(dist("gen1", [env("bob", "b1", { ciphertext: "ct-b1-v2", message_type: 1 })])));
  for (const g of ["gen2", "gen3", "gen4"]) {
    await new Promise((r) => setTimeout(r, 30));
    out[`create_${g}`] = await post(JSON.stringify(dist(g, [env("bob", "b1")])));
  }
  out.rowsAfterPrune = anon(q(`SELECT recipient_device_id, session_id, ciphertext FROM channel_sender_key_envelopes ORDER BY recipient_device_id, session_id`));
  out.bobReads = await send("GET", gs("t1", "b1"), undefined, "bob");
  out.aliceA2Reads = await send("GET", gs("t1", "a2"));
  out.aliceA1Reads = await send("GET", gs("t1", "a1"));
  out.daveReads = await send("GET", gs("t1", "d1"), undefined, "dave");
  // A second sender device and a sender row timestamp written by hand.
  out.createFromA2 = await post(JSON.stringify(dist("other", [env("bob", "b1")])), "alice", "a2");
  q(`UPDATE channel_sender_key_envelopes SET created_at=TIMESTAMPTZ '2025-03-04 10:11:12.5+00' WHERE sender_device_id='a2'`);
  out.bobReads2 = await send("GET", gs("t1", "b1"), undefined, "bob");

  // The limiter: 20 uploads per minute per user, refusals included.
  const limited = [];
  while (posts.alice < 22) limited.push((await post(JSON.stringify(dist("lim", [env("bob", "b1")]))))[0]);
  out.limited = limited;
  out.limitedRetry = await post(JSON.stringify(dist("lim", [env("bob", "b1")])));
  out.otherUserNotLimited = await post(JSON.stringify(dist("bobgen", [env("alice", "a1")])), "bob", "b1");
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
