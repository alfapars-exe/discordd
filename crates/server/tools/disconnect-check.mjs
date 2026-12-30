// A client that goes away in the middle of a request, on a fresh database:
// attachment uploads and moderator deletes whose connection
// is closed a few milliseconds after the request was sent, at several
// delays, so the close lands before, inside and after the handler's steps.
//
// This is a check, not a parity script: its output is not the same twice on
// Go. A Go handler keeps running when its client is gone, but its request
// context is cancelled, so it stops at its next database call; how far it
// got is timing, and now and then it leaves a deleted message without its
// audit row or an attachment file without a row. The Rust server before
// web::detached stopped at any await and left the same kinds of leftovers;
// with it every abandoned request runs to its end and the counts below are
// all zero (crates/server/parity-notes/w6-conn.md has the numbers).
//
// Reported: files in the upload directory that no row refers to, temp files
// left behind, and deleted messages without a message_delete audit row.
// PARITY_DEBUG=1 also prints how many of the abandoned requests completed.
// Usage: node crates/server/tools/disconnect-check.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import net from "node:net";
import { mkdirSync, readdirSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { open } from "../../../contract/parity/harness.mjs";
import { multipart } from "../../../contract/parity/wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const area = join(tmpdir(), `hichat-parity-disconnect-${process.pid}`);
const uploads = join(area, "uploads");
rmSync(area, { recursive: true, force: true });
mkdirSync(uploads, { recursive: true });
process.env.UPLOAD_DIR = uploads;
process.env.UPLOAD_MAX_SIZE = String(64 << 20);
process.on("exit", () => rmSync(area, { recursive: true, force: true }));
const h = await open(exe, port);
const { q, call, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Sends one whole request and closes the socket `delay` ms after its last
// byte left, without reading an answer.
const abandon = (method, path, user, body, type, delay) => new Promise((resolve) => {
  const sock = net.connect({ host: "127.0.0.1", port });
  const head = [`${method} ${path} HTTP/1.1`, "Host: parity", `Authorization: Bearer ${users[user].token}`,
    ...(body ? [`Content-Type: ${type}`, `Content-Length: ${body.length}`] : [])].join("\r\n") + "\r\n\r\n";
  sock.on("error", () => {});
  sock.on("close", resolve);
  sock.on("connect", () => {
    sock.write(head);
    sock.write(body ?? "", () => setTimeout(() => sock.destroy(), delay));
  });
});

// Every regular file under the upload directory, as its URL.
const disk = () => {
  const out = [];
  const walk = (dir, prefix) => {
    for (const name of readdirSync(dir)) {
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p, `${prefix}${name}/`);
      else out.push(`/api/uploads/${prefix}${name}`);
    }
  };
  walk(uploads, "");
  return out.sort();
};
const referenced = () => q(`SELECT file_url FROM attachments
  UNION SELECT avatar_url FROM users WHERE avatar_url IS NOT NULL
  UNION SELECT avatar_animated_url FROM users WHERE avatar_animated_url IS NOT NULL`).split("\n").filter(Boolean);
// Waits until the disk and the rows have stopped changing.
const settle = async (sql) => {
  let last = "";
  for (let same = 0, i = 0; same < 8 && i < 120; i++) {
    const now = `${disk().join()}|${q(sql)}`;
    same = now === last ? same + 1 : 0;
    last = now;
    await sleep(250);
  }
};
const check = () => {
  const files = disk(), refs = new Set(referenced());
  const attachments = q("SELECT file_url FROM attachments").split("\n").filter(Boolean);
  if (process.env.PARITY_DEBUG) console.error("attachment rows without file", attachments.filter((u) => !files.includes(u)).length);
  return {
    filesWithoutRow: files.filter((f) => !refs.has(f)).length,
    tempFiles: files.filter((f) => /\.upload-|\.tmp/.test(f)).length,
  };
};

// Timing, so not part of the output.
const debug = (label, sql) => { if (process.env.PARITY_DEBUG) console.error(label, q(sql)); };

const out = {};
try {
  const DELAYS = [0, 2, 4, 7, 11, 16, 24, 36, 60, 100, 160];
  // One user per request: the upload limiter gives a user one upload per
  // cooldown, and the message limiter a few sends.
  const names = (kind) => DELAYS.map((_, i) => `${kind}${i}`);
  const members = [...names("up"), ...names("del")];
  await h.register(["owner", ...members]);
  const id = (u) => users[u].id;
  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, ATTACH = 1 << 15;
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Main','${id("owner")}')`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("owner")}'),${members.map((u) => `('s1','${id(u)}')`).join(",")}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND | ATTACH},1,0,0), ('owner1','s1','Owner','#FF0000',9,512,0,1,1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','owner1','s1'),${members.map((u) => `('${id(u)}','every','s1')`).join(",")}`);
  q(`INSERT INTO channels(id,server_id,name,type,position) VALUES ('t1','s1','general','text',0)`);
  const C = "/api/servers/s1/channels/t1/messages";

  // ---- attachment uploads: the file write is the long step.
  const big = Buffer.alloc(16 << 20, 0x61);
  for (const [i, delay] of DELAYS.entries()) {
    const { body, type } = multipart([["content", `upload ${i}`]], [["files", `big${i}.bin`, "application/octet-stream", big]]);
    await abandon("POST", C, `up${i}`, body, type, delay);
  }
  await settle("SELECT count(*) FROM attachments");
  out.uploads = { abandoned: DELAYS.length, ...check() };
  debug("uploads: messages/attachments", "SELECT (SELECT count(*) FROM messages) || '/' || (SELECT count(*) FROM attachments)");

  // ---- moderator deletes: commit, file removal, then the audit row.
  const small = Buffer.alloc(64 << 10, 0x62);
  const ids = [];
  for (const [i] of DELAYS.entries()) {
    const { body, type } = multipart([["content", `to delete ${i}`]], [["files", `d${i}a.bin`, null, small], ["files", `d${i}b.bin`, null, small]]);
    const r = await call("POST", C, body, { ...as(`del${i}`), "Content-Type": type });
    ids.push(r.json?.data?.id ?? `send failed ${r.status} ${r.text}`);
    if (process.env.PARITY_DEBUG) console.error("send", r.status, r.text.slice(0, 200));
  }
  out.sent = ids.filter((x) => !x.startsWith("send failed")).length;
  for (const [i, delay] of DELAYS.entries()) await abandon("DELETE", `/api/servers/s1/messages/${ids[i]}`, "owner", null, null, delay);
  await settle(`SELECT (SELECT count(*) FROM messages) || '/' || (SELECT count(*) FROM audit_logs)`);
  const left = Number(q(`SELECT count(*) FROM messages WHERE id IN (${ids.map((x) => `'${x}'`).join(",")})`));
  const audited = Number(q(`SELECT count(*) FROM audit_logs WHERE event_type='message_delete'`));
  debug("deletes: messages left/audit rows", `SELECT ${left} || '/' || ${audited}`);
  out.deletes = { abandoned: DELAYS.length, deletedWithoutAuditRow: ids.length - left - audited, ...check() };
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
