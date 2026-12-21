// Owner-confirmed handovers on a fresh database: removing one's own
// application (the strict body, the account/application echoes, the
// confirmation, the password and MFA proofs, foreign and missing bots,
// bots that still own servers or child applications, the anonymized row)
// and transferring a server (members only, banned and bot targets, the
// owner role moved, the audit row, the server_update event, a server
// without an owner role). Run once per server and diff.
// Usage: node contract/parity/ownership.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createHmac } from "node:crypto";
import { open } from "./harness.mjs";
import { listen, ops } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const live = (s) => s.replace(/\b(?!2025-03-04)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, "<live>");
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json?.correlation_id ? "cid" : null, r.retry ?? null, r.cache ?? null,
  r.json === null ? anon(r.text) : (r.json?.data === undefined ? "<no data>" : JSON.parse(live(anon(JSON.stringify(r.json.data))))), r.text.endsWith("\n")];

function b32decode(s) {
  const alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"; let bits = 0, value = 0; const out = [];
  for (const ch of s) { value = (value << 5) | alpha.indexOf(ch); bits += 5; if (bits >= 8) { out.push((value >>> (bits - 8)) & 255); bits -= 8; } }
  return Buffer.from(out);
}
function totp(secret, step) {
  const counter = Buffer.alloc(8); counter.writeBigUInt64BE(BigInt(step));
  const s = createHmac("sha1", b32decode(secret)).update(counter).digest();
  const off = s[s.length - 1] & 15;
  return String((s.readUInt32BE(off) & 0x7fffffff) % 1000000).padStart(6, "0");
}

const out = {};
try {
  await h.register(["alice", "bob", "carol", "dave", "eve", "mfa", "bot1", "bot2", "bot3", "bot4", "bot5"]);
  const id = (u) => users[u].id;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12+00'`;
  const own = (bot, owner) => q(`UPDATE users SET is_bot=1, owner_user_id='${id(owner)}' WHERE id='${id(bot)}'`);
  own("bot1", "alice"); own("bot2", "bob"); own("bot3", "alice"); own("bot4", "alice"); own("bot5", "bot4");
  q(`UPDATE users SET is_bot=1 WHERE id='${id("dave")}'`);
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("alice")}',${T}), ('s2','No role','${id("alice")}',${T}),
     ('s3','MFA','${id("mfa")}',${T}), ('sb','Bot owned','${id("bot3")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ${["alice", "bob", "carol", "dave", "mfa"].map((u) => `('s1','${id(u)}')`).join(",")},
     ('s2','${id("alice")}'),('s2','${id("bob")}'),('s3','${id("mfa")}'),('s3','${id("bob")}'),('sb','${id("bot3")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${T}), ('every1','s1','@everyone','#99AAB5',0,0,1,0,0,${T}), ('owner3','s3','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','owner1','s1'),('${id("mfa")}','owner3','s3')`);
  q(`INSERT INTO bans(server_id,user_id,username,reason,banned_by) VALUES ('s1','${id("carol")}','carol','x','${id("alice")}')`);

  // MFA for "mfa", through the API.
  const mfaAuth = as("mfa");
  const setup = await call("POST", "/api/users/me/mfa/setup", JSON.stringify({ expected_user_id: id("mfa"), password: "password123" }), mfaAuth);
  const secret = setup.json?.data?.secret;
  const step = Math.floor(Date.now() / 1000 / 30);
  const confirm = await call("POST", "/api/users/me/mfa/confirm", JSON.stringify({ expected_user_id: id("mfa"), setup_id: setup.json?.data?.setup_id, code: totp(secret, step) }), mfaAuth);
  out.mfaEnabled = confirm.status;
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");

  // ---------------------------------------------------------------- remove application
  const rm = async (bot, body, u = "alice") => sum(await call("POST", `/api/bots/${bot}/remove`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const okBody = (bot, extra = {}) => ({ expected_user_id: id("alice"), expected_application_id: bot, password: "password123", confirm: true, confirm_text: "REMOVE", ...extra });
  for (const [name, body] of Object.entries({
    empty: "", syntax: "{", nul: "null", arr: "[]",
    unknown: { ...okBody(id("bot1")), x: 1 },
    trailing: `${JSON.stringify(okBody(id("bot1")))} {}`,
    big: { ...okBody(id("bot1")), code: "1".repeat(9000) },
    typeConfirm: { ...okBody(id("bot1")), confirm: "true" },
    accountMismatch: okBody(id("bot1"), { expected_user_id: id("bob") }),
    appMismatch: okBody(id("bot2")),
    noConfirm: okBody(id("bot1"), { confirm: false }),
    lowerText: okBody(id("bot1"), { confirm_text: "remove" }),
    noPassword: okBody(id("bot1"), { password: "" }),
    wrongPassword: okBody(id("bot1"), { password: "wrong-password" }),
    folded: `{"Expected_User_ID":"${id("alice")}","EXPECTED_APPLICATION_ID":"${id("bot1")}","password":"wrong","confirm":true,"confirm_text":"REMOVE"}`,
  })) out[`remove_${name}`] = await rm(id("bot1"), body);
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.removeSelf = await rm(id("alice"), okBody(id("alice")));
  out.removeForeign = await rm(id("bot2"), okBody(id("bot2")));
  out.removeMissing = await rm("nobot", okBody("nobot"));
  out.removeHuman = await rm(id("bob"), okBody(id("bob")));
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.removeOwnsServer = await rm(id("bot3"), okBody(id("bot3")));
  out.removeOwnsChild = await rm(id("bot4"), okBody(id("bot4")));
  out.removeChildOfBot = await rm(id("bot5"), okBody(id("bot5")));
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.removeOk = await rm(id("bot1"), okBody(id("bot1")));
  out.removedRow = anon(q(`SELECT is_bot, deleted_at IS NOT NULL, username = 'bot1', email IS NULL, password_hash = '' FROM users WHERE id='${id("bot1")}'`));
  out.removeAgain = await rm(id("bot1"), okBody(id("bot1")));
  out.removeBotToken = sum(await call("GET", "/api/users/me", undefined, as("bot1")));
  // MFA: no code, a wrong code.
  own("bot2", "mfa");
  const mfaBody = { expected_user_id: id("mfa"), expected_application_id: id("bot2"), password: "password123", confirm: true, confirm_text: "REMOVE" };
  out.removeMfaMissing = await rm(id("bot2"), mfaBody, "mfa");
  out.removeMfaWrong = await rm(id("bot2"), { ...mfaBody, code: "000000" === totp(secret, step + 1) ? "111111" : "000000" }, "mfa");
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");

  // ---------------------------------------------------------------- transfer
  const ticket = async (u) => (await call("POST", "/api/auth/ws-ticket", "", as(u))).json?.data?.ticket;
  const wsBob = await listen(port, await ticket("bob"));
  await sleep(300);
  const tr = async (server, body, u = "alice") => sum(await call("POST", `/api/servers/${server}/transfer-ownership`, typeof body === "string" ? body : JSON.stringify(body), as(u)));
  const tBody = (server, target, extra = {}) => ({ expected_user_id: id("alice"), expected_server_id: server, target_user_id: target, password: "password123", confirm: true, confirm_text: "TRANSFER", ...extra });
  for (const [name, body] of Object.entries({
    empty: "", unknown: { ...tBody("s1", id("bob")), x: 1 }, trailing: `${JSON.stringify(tBody("s1", id("bob")))} 1`,
    accountMismatch: tBody("s1", id("bob"), { expected_user_id: id("bob") }),
    serverMismatch: tBody("s2", id("bob")),
    noConfirm: tBody("s1", id("bob"), { confirm: false }),
    text: tBody("s1", id("bob"), { confirm_text: "transfer" }),
    noPassword: tBody("s1", id("bob"), { password: "" }),
    noTarget: tBody("s1", ""),
    selfTarget: tBody("s1", id("alice")),
    wrongPassword: tBody("s1", id("bob"), { password: "nope-nope" }),
    reset: null,
    notMember: tBody("s1", id("eve")),
    banned: tBody("s1", id("carol")),
    bot: tBody("s1", id("dave")),
    missingUser: tBody("s1", "nobody"),
  })) { if (body === null) { q("UPDATE account_mfa SET attempt_count=0, attempt_window=0"); continue; } out[`transfer_${name}`] = await tr("s1", body); }
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  out.transferNotMemberServer = await tr("s3", tBody("s3", id("bob")));
  out.transferNotOwner = sum(await call("POST", "/api/servers/s1/transfer-ownership", JSON.stringify({ ...tBody("s1", id("mfa")), expected_user_id: id("bob") }), as("bob")));
  out.transferNoOwnerRole = await tr("s2", tBody("s2", id("bob")));
  out.s2Owner = anon(q(`SELECT owner_id FROM servers WHERE id='s2'`));
  wsBob.take();
  out.transferOk = await tr("s1", tBody("s1", id("bob")));
  await sleep(500);
  out.transferEvents = ops(wsBob.take(), ["server_update"]).map((f) => JSON.parse(live(anon(JSON.stringify(f)))));
  out.afterTransfer = anon(q(`SELECT owner_id FROM servers WHERE id='s1'`)) + " " + anon(q(`SELECT string_agg(user_id || ':' || role_id, ',' ORDER BY user_id) FROM user_roles WHERE server_id='s1'`));
  out.audit = anon(q(`SELECT actor_user_id, target_user_id, event_type, metadata, actor_snapshot, target_snapshot FROM audit_logs WHERE server_id='s1'`));
  out.transferAgain = await tr("s1", tBody("s1", id("bob")));
  // MFA owner.
  const mBody = { expected_user_id: id("mfa"), expected_server_id: "s3", target_user_id: id("bob"), password: "password123", confirm: true, confirm_text: "TRANSFER" };
  out.transferMfaMissing = await tr("s3", mBody, "mfa");
  out.transferMfaWrong = await tr("s3", { ...mBody, code: "000000" === totp(secret, step + 1) ? "111111" : "000000" }, "mfa");
  q("UPDATE account_mfa SET attempt_count=0, attempt_window=0");
  wsBob.end();
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
