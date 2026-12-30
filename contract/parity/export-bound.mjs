// A data export step that runs out of its five seconds while it waits for
// the database: replacing an export marks the replaced one's archive as
// abandoned (cleanupSupersededArchive), under a five-second bound of its
// own, and that step begins by touching the one row of
// data_export_archive_budget. Another session keeps that row locked here.
//
// The request that replaces the export answers 201 all the same, about five
// seconds late. What is compared is what the server leaves behind in the
// database when the bound has passed: Go's driver cancels the waiting
// statement and closes its connection, so no session of the server is still
// waiting for the lock, and the replaced archive's reservation is not
// touched once the other session lets go. A server that only stops waiting
// leaves the statement queued for the lock, with its connection, until the
// other session is done.
//
// The archive worker has the same kind of step. While some archive is being
// built and nothing is pending it looks for expired leases every thirty
// seconds, five seconds at most each time, and that look begins with the
// same row. The second half holds the row across one such look.
//
// Takes about a minute a server.
//
// Usage: node contract/parity/export-bound.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Sessions of this database waiting for a lock, and what they are running.
const waiting = () => q(`SELECT count(*)||' '||coalesce(string_agg(DISTINCT left(a.query, 60), ' / '), '') FROM pg_stat_activity a
  WHERE a.datname=current_database() AND a.pid<>pg_backend_pid() AND a.wait_event_type='Lock'`);
const reservations = () => q(`SELECT coalesce(string_agg(job_id||' '||state||' lease='||(lease_until IS NOT NULL), ',' ORDER BY job_id), '') FROM data_export_archive_reservations`)
  .replace(/[0-9a-f]{48}/g, (id) => names.get(id) ?? "other")
  // In the names' order: the ids are random, so their own order is not the
  // same from one run to the next.
  .split(",").sort().join(",");
const names = new Map();
const band = (ms) => (ms < 1500 ? "at once" : ms < 4000 ? "early" : ms < 9000 ? "about 5 s" : "late");

// Another session that locks the budget row until `release` is called.
const hold = async () => {
  const db = q("SELECT current_database()");
  const child = spawn("docker", ["exec", "-i", process.env.HICHAT_E2E_PG_CONTAINER, "psql", "-U", "hichat_e2e", "-d", db, "-At", "-v", "ON_ERROR_STOP=1"], { stdio: ["pipe", "pipe", "ignore"] });
  holders.push(child);
  const locked = new Promise((resolve) => child.stdout.on("data", (d) => { if (String(d).includes("budget-row")) resolve(true); }));
  const ended = new Promise((resolve) => child.on("exit", resolve));
  child.stdin.write("BEGIN;\nSELECT 'budget-row' FROM data_export_archive_budget WHERE id=1 FOR UPDATE;\n");
  return {
    locked: await Promise.race([locked, sleep(15000).then(() => false)]),
    release: async () => {
      child.stdin.end("COMMIT;\n\\q\n");
      return (await Promise.race([ended, sleep(15000).then(() => "still running")])) === 0;
    },
  };
};
const holders = [];

const out = {};
try {
  await h.register(["alice", "bob"]);
  const create = async () => {
    const begun = Date.now();
    const r = await call("POST", "/api/users/me/data-exports", undefined, as("alice"));
    return { r, took: Date.now() - begun };
  };
  const first = await create();
  const firstId = first.r.json?.data?.id ?? "missing";
  names.set(firstId, "first");
  out.first = [first.r.status, band(first.took)];
  // The replaced export has an archive that is ready, as after a download
  // with attachments: the row the abandoned step would mark.
  q(`INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,lease_owner,lease_until,expires_at)
     VALUES ('${firstId}','${h.users.alice.id}',1,'ready','gen',NULL,CURRENT_TIMESTAMP + interval '1 day')`);
  q("UPDATE data_export_archive_budget SET reserved_bytes=1 WHERE id=1");
  out.before = { waiting: waiting(), reservations: reservations() };

  const held = await hold();
  out.locked = held.locked;

  // Replace the export while the budget row is held.
  const pending = create();
  await sleep(2500);
  out.during = { waiting: waiting(), reservations: reservations() };
  const second = await pending;
  names.set(second.r.json?.data?.id ?? "missing", "second");
  out.second = [second.r.status, band(second.took), second.r.json?.data?.status ?? null];
  // Past the bound: is anything of the server still queued for the lock?
  await sleep(1500);
  out.afterBound = { waiting: waiting(), reservations: reservations() };
  // The server answers other requests meanwhile.
  const get = await call("GET", `/api/users/me/data-exports/${second.r.json?.data?.id}`, undefined, as("alice"));
  out.getWhileHeld = [get.status, get.json?.data?.status ?? null];

  out.holderEnded = await held.release();
  await sleep(2500);
  out.afterRelease = { waiting: waiting(), reservations: reservations() };

  // With the row free the same step finishes inside its bound.
  const third = await create();
  names.set(third.r.json?.data?.id ?? "missing", "third");
  out.third = [third.r.status, band(third.took)];
  out.end = { waiting: waiting(), reservations: reservations(), exports: q("SELECT count(*) FROM data_exports") };

  // ---- The worker's look for expired leases. An archive of bob's is being
  // built by some other process, its lease good for an hour, so the worker
  // started with the server finds nothing to claim, sees a building archive
  // and comes back every thirty seconds.
  const building = "b".repeat(48);
  names.set(building, "building");
  q(`INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,attachment_payload)
     VALUES ('${building}','${h.users.bob.id}','ready','{}',now() + interval '1 hour','building','[]')`);
  q(`INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until)
     VALUES ('${building}','${h.users.bob.id}',500,'building',now() + interval '1 hour','${"c".repeat(48)}',now() + interval '1 hour')`);
  q("UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes+500 WHERE id=1");
  await h.restart();
  await sleep(1500);
  out.workerStart = { waiting: waiting(), reservations: reservations() };
  const heldAgain = await hold();
  out.workerLocked = heldAgain.locked;
  // The look comes thirty seconds after the worker began.
  let seen = 0;
  for (let i = 0; i < 90 && seen === 0; i++) {
    if (waiting().startsWith("0")) await sleep(500);
    else seen = Date.now();
  }
  out.workerReachedTheLock = { reached: seen !== 0, waiting: waiting() };
  // Past its five seconds, and well before the next look.
  await sleep(Math.max(0, seen + 8000 - Date.now()));
  out.workerAfterBound = { waiting: waiting(), reservations: reservations() };
  out.workerHolderEnded = await heldAgain.release();
  await sleep(2000);
  const bob = q(`SELECT attachment_status||' '||coalesce(attachment_error,'-') FROM data_exports WHERE id='${building}'`);
  out.workerAfterRelease = { waiting: waiting(), reservations: reservations(), bob, budget: q("SELECT reserved_bytes FROM data_export_archive_budget") };
} catch (e) {
  out.crash = String(e.stack);
}
for (const child of holders) if (child.exitCode === null) child.kill();
h.done(out);
