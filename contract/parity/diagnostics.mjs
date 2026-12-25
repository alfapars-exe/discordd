// The diagnostics report upload, with a fake Resend API on this machine:
// the multipart checks, the description from the query or the form (cut to
// 4000 bytes), the file cut to UPLOAD_MAX_SIZE, the mail to DIAG_REPORT_TO
// with its attachment, a failing provider and the four-send backpressure,
// each leaving its app_logs row. Run once per server and diff.
// Usage: node contract/parity/diagnostics.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { createServer } from "node:http";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const seen = [];
const fake = createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", async () => {
    seen.push(body);
    if (body.includes("slowslow")) await sleep(3000);
    const fail = body.includes("failfail");
    res.writeHead(fail ? 422 : 200, { "Content-Type": "application/json" });
    res.end(fail ? `{"statusCode":422,"name":"validation_error","message":"bad"}` : `{"id":"re_${seen.length}"}`);
  });
});
await new Promise((r) => fake.listen(0, "127.0.0.1", r));
Object.assign(process.env, {
  RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test",
  RESEND_BASE_URL: `http://127.0.0.1:${fake.address().port}/`, UPLOAD_MAX_SIZE: "65536",
});

const h = await open(exe, port);
const { q, call, anon, as } = h;
const take = () => seen.splice(0).map((b) => {
  let j = null; try { j = JSON.parse(b); } catch { return anon(b); }
  for (const a of j.attachments ?? []) a.content = `${Buffer.from(a.content, "base64").length}:${Buffer.from(a.content, "base64").toString("latin1").slice(0, 40)}`;
  return JSON.parse(anon(JSON.stringify(j)));
}).sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
const rows = () => {
  const r = anon(q(`SELECT level, category, user_id IS NOT NULL, message, metadata, request_id <> '' FROM app_logs WHERE message LIKE 'diagnostics%' ORDER BY message, level, metadata`));
  q(`DELETE FROM app_logs WHERE message LIKE 'diagnostics%'`);
  return r;
};
const post = async (u, parts, query = "") => {
  const fd = new FormData();
  for (const [name, data, filename] of parts) {
    if (filename === undefined) fd.append(name, data);
    else fd.append(name, new Blob([data]), filename);
  }
  const r = await fetch(`http://127.0.0.1:${port}/api/diagnostics-report${query}`, { method: "POST", headers: u ? as(u) : {}, body: fd });
  const text = await r.text();
  return [r.status, r.headers.get("content-type"), anon(text)];
};

const out = {};
try {
  await h.register(["alice"]);
  out.anon = await post(null, [["file", "x", "a.log"]]);
  out.notMultipart = await call("POST", "/api/diagnostics-report", "{}", as("alice")).then((r) => [r.status, r.text]);
  // No DIAG_REPORT_TO: accepted, nothing sent.
  out.noTarget = await post("alice", [["description", "d"], ["file", "log", "a.log"]]);
  await sleep(500);
  out.noTargetMails = take();

  await h.restart({ DIAG_REPORT_TO: "ops@x.io" });
  out.noFile = await post("alice", [["description", "d"]]);
  out.fileAsValue = await post("alice", [["file", "plain"]]);
  out.ok = await post("alice", [["description", "Form <desc> & \"quotes\"\nline2"], ["file", "log line 1\nlog line 2\n", "client.log"]]);
  out.query = await post("alice", [["description", "form wins?"], ["file", "q", "x.txt"]], "?description=query%20desc");
  out.emptyQuery = await post("alice", [["description", "form value"], ["file", "e", "x.txt"]], "?description=");
  out.longDesc = await post("alice", [["description", "é".repeat(2500)], ["file", "l", "x.txt"]]);
  out.badUtf8 = await post("alice", [["description", new Blob([Buffer.from([0x61, 0xff, 0xfe, 0x62])])], ["file", "b", "x.txt"]]);
  out.bigFile = await post("alice", [["file", "z".repeat(70000), "big.log"]]);
  out.twoFiles = await post("alice", [["file", "first", "1.log"], ["file", "second", "2.log"]]);
  await sleep(2000);
  out.mails = take();
  out.okRows = rows();

  out.fail = await post("alice", [["description", "failfail"], ["file", "f", "x.txt"]]);
  await sleep(1500);
  take();
  out.failRows = rows();

  const many = await Promise.all(Array.from({ length: 6 }, (_, i) => post("alice", [["description", `slowslow ${i}`], ["file", "s".repeat(i + 1), "x.txt"]])));
  out.many = many;
  await sleep(4500);
  out.manyMails = take().length;
  // Which four of the six win the semaphore is a race: keep the counts.
  out.manyRows = q(`SELECT level, message, count(*), sum((metadata::json->>'bytes')::int) > 0, bool_and(request_id <> '') FROM app_logs WHERE message LIKE 'diagnostics%' GROUP BY level, message ORDER BY message`);
  out.tables = h.tables();
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
