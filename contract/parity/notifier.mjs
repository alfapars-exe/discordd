// The online-friend notifier and the notification frames that are built in
// memory, on a fresh database. Run once per server and diff.
//
// 1. The notifier: which presence transitions fire it (a first connection,
//    a second tab, a reconnect inside the 8 s offline grace, a connection
//    after the offline status was persisted, manual online/idle/dnd, going
//    invisible and coming back, an invisible connection), who is notified
//    (accepted friends who opted in; not a blocked pair, a banned
//    recipient, a pending request, an actor who opted out), the one-per-
//    epoch rule (a refused or failed recipient is tried again, a recipient
//    who had opted out is not), a recipient who is offline, the row, the
//    frame, the unread counts, the inbox list, and the app_logs record of
//    a failed run (bad recipient preferences; a lock that cannot be taken,
//    checked to be held while the run goes; a NULL updated_at on the
//    actor's preferences row; a run whose 5 s run out while its insert
//    waits on a lock, so one recipient fails with the statement's text and
//    the next finds the deadline passed, and the cut statement is
//    cancelled on the server: its SHARE locks are gone before the lock it
//    waited behind is). The process log's closing line of each first
//    connect ("user connected with status from pref_status") is read too:
//    it comes after the run, and also when a reconnect skips the run.
// 2. Each notification_create frame as sent, with nothing hidden but ids
//    and the digits of times: a time keeps its layout ("T" or a space, the
//    zone as written) and its precision (none, up to microseconds, finer).
//    Kinds: friend_online, profile_update, friend_request, a channel
//    reaction, a group reaction and a group message.
// 3. Group notifications go out before the delivery transaction commits: a
//    commit that fails (a deferred trigger refuses it) still delivers the
//    frames, and the failure is logged.
// 4. An inbox insert the database refuses, for friend_request and
//    profile_update: the logged error carries notificationRepo.Create's
//    "failed to create notification: " prefix.
// 5. The server is stopped (CTRL_BREAK through tools/ctrlrun.rs) while a
//    run's insert waits behind a lock: Stop cancels the run's context and
//    pgx cancels the statement on the server, so the run's SHARE locks go
//    away soon after the signal, long before the lock it waited behind or
//    the run's own 5 s; a statement left running keeps them until the
//    holder commits. pgx's cancel is asynchronous (asyncClose), and an idle
//    Go server exits about 0.2 s after the signal, before it lands; so a
//    request whose body is still arriving keeps the stop in its HTTP drain
//    meanwhile, as on any server with work in flight
//    (parity-notes/w9-notifier.md, "Wave 13b").
// Usage: node contract/parity/notifier.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { spawn } from "node:child_process";
import net from "node:net";
import { ctrlrun } from "./ctrlrun.mjs";
import { open } from "./harness.mjs";
import { diskNames, wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
// Under the console launcher, for the stop of section 5.
const h = await open(exe, port, { wrap: ctrlrun() });
const { q, call, anon, label, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// A fraction is "us" up to six digits and "ns" beyond; one that ends in 0
// is not what Go prints and is shown as it is.
const precision = (frac) => !frac ? "s" : /0$/.test(frac) ? `frac${frac}` : frac.length <= 7 ? "us" : "ns";
const times = (s) => s
  .replace(/\b(\d{4}-\d\d-\d\d)T\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d(?::?\d\d)?)/g, (m, d, frac, zone) => (d.startsWith("2025-") ? m : `<T ${precision(frac)} ${zone}>`))
  .replace(/\b(\d{4}-\d\d-\d\d) \d\d:\d\d:\d\d(\.\d+)?([+-]\d\d(?::?\d\d)?)?/g, (m, d, frac, zone = "no zone") => (d.startsWith("2025-") ? m : `<space ${precision(frac)} ${zone}>`));
const ids = (s) => diskNames(h, s).replace(/(group-message|reaction)-[0-9a-f]{64}/g, (m) => label(m));
const mask = (v) => JSON.parse(times(anon(ids(JSON.stringify(v)))));
// A REST body may carry a time the server took from its own clock, whose
// last digit is random: there only the layout and zone are kept.
const sum = (r) => JSON.parse(JSON.stringify(mask([r.status, r.json === null ? r.text : r.json])).replace(/<(T|space) (?:us|ns) /g, "<$1 frac "));
const J = (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));

const ws = wsClients(h, port);
const out = {};
try {
  const names = ["alice", "bob", "carol", "dave", "erin", "frank", "hank", "ivan", "judy", "kim"];
  await h.register(names);
  const id = (u) => users[u].id;
  const nameOf = (uid) => names.find((u) => users[u].id === uid) ?? uid;
  const T = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  const friend = (a, b, status = "accepted") => q(`INSERT INTO friendships(id,user_id,friend_id,status,created_at,updated_at) VALUES ('f_${a}_${b}','${id(a)}','${id(b)}','${status}',${T},${T})`);
  const prefs = (u, data) => q(`INSERT INTO user_preferences(user_id,data) VALUES ('${id(u)}','${data}') ON CONFLICT(user_id) DO UPDATE SET data=excluded.data`);
  const ON = `{"notifications":{"onlineFriendNotifications":true}}`;
  // Both directions of the friendship edge, a blocked pair that still has
  // its accepted row, and a request that was never accepted.
  friend("alice", "bob"); friend("carol", "alice"); friend("alice", "dave"); friend("dave", "alice", "blocked");
  friend("erin", "alice"); friend("alice", "frank"); friend("alice", "hank", "pending");
  prefs("bob", `{"notifications":{"onlineFriendNotifications":true,"reactionMode":"all"}}`);
  prefs("dave", ON); prefs("erin", ON); prefs("hank", ON);
  prefs("frank", `{"notifications":{"onlineFriendNotifications":"yes"}}`);
  q(`UPDATE users SET is_platform_banned=1 WHERE id='${id("erin")}'`);
  // ivan's two friends, both opted in: whichever comes first, the run
  // reads the same.
  friend("ivan", "judy"); friend("kim", "ivan");
  const BOTH = `{"notifications":{"onlineFriendNotifications":true,"profileUpdateNotifications":true}}`;
  prefs("judy", BOTH); prefs("kim", BOTH);

  // ---- observation
  const listeners = {};
  for (const u of ["bob", "carol", "dave", "frank", "hank"]) listeners[u] = await ws.open(u);
  await ws.drain(listeners, 1500);
  const since = q(`SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`);
  // What each listener got since the last look: every notification frame,
  // and alice's presence as the others see it, in the order received.
  const seen = async (wait = 1200) => {
    await sleep(wait);
    const r = {};
    for (const [name, c] of Object.entries(listeners)) {
      const frames = c.take().filter((f) => f.op.startsWith("notification_") || (f.op === "presence_update" && f.d?.user_id === id("alice")));
      if (frames.length) r[name] = frames.map((f) => { const g = structuredClone(f); if (typeof g.seq === "number") g.seq = "N"; return JSON.stringify(mask(g)); });
    }
    return r;
  };
  let known = new Set();
  // The inbox rows written since the last look, by recipient.
  const rows = () => {
    const all = JSON.parse(q(`SELECT coalesce(json_agg(json_build_object('id',id,'to',user_id,'kind',kind,'actor',actor_id,'server',server_id,'channel',channel_id,
      'message',message_id,'dm',dm_channel_id,'group',group_dm_channel_id,'payload',payload,'read',read_at IS NOT NULL)),'[]') FROM notifications`));
    const fresh = all.filter((n) => !known.has(n.id));
    for (const n of fresh) known.add(n.id);
    return fresh.map((n) => JSON.stringify(mask({ ...n, id: "ID", to: nameOf(n.to), actor: n.actor && nameOf(n.actor) }))).sort();
  };
  const look = async (wait) => ({ frames: await seen(wait), rows: rows() });
  const inbox = async (u) => ({ count: sum(await J("GET", "/api/users/me/notifications/count", undefined, u)), list: sum(await J("GET", "/api/users/me/notifications", undefined, u)) });
  const logs = () => JSON.parse(times(anon(ids(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata), '[]') FROM (
    SELECT level, category, user_id, message, metadata, event_code, component, error_kind, occurrence_count FROM app_logs
    WHERE created_at > '${since}'::timestamptz AND (message LIKE 'online friend%' OR message LIKE 'committed group inbox%')) t`) || "[]"))
    .replace(/\\"duration_ms\\":\\"\d+\\"/g, '\\"duration_ms\\":\\"N\\"')))
    // The rows' order once masked: the database's order follows the raw
    // ids and durations, which differ from run to run.
    .map((r) => [JSON.stringify([r.message, r.metadata]), r]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)).map((p) => p[1]);
  // The process log of alice's first connects since the last look, in order:
  // a failed run's record, and the closing line with its status. The
  // closing line comes after the run, also when the run is skipped.
  let lineMark = h.log().length;
  const connectLines = () => {
    const text = h.log().slice(lineMark);
    lineMark += text.length;
    return text.split(/\r?\n/).filter((l) => l.includes(id("alice"))).flatMap((l) => {
      if (l.includes("online friend notification failed")) return ["run failed"];
      if (l.includes("user connected as invisible")) return ["connected as invisible"];
      if (l.includes("user connected with status from pref_status")) return [`connected ${/ status=(\S+)/.exec(l)?.[1]}`];
      return [];
    });
  };
  const say = (c, status, extra = {}) => c.send({ op: "presence_update", d: { status, ...extra } });

  // ---- 1. the notifier
  const n = (out.notifier = {});
  // A first connection: bob is told; carol did not opt in, dave is blocked,
  // erin is banned, hank never accepted, and frank's preferences do not
  // decode (the run is logged as failed, the others are still served).
  let a1 = await ws.open("alice");
  n.firstConnect = await look();
  n.firstConnectInbox = await inbox("bob");
  n.firstConnectLogs = logs();
  n.firstConnectLines = connectLines();
  prefs("frank", "{}");

  // The same epoch: other visible statuses and an automatic idle tell
  // nobody again, and neither does a second tab.
  say(a1, "dnd");
  n.manualDnd = await look();
  say(a1, "idle");
  say(a1, "idle", { is_auto: true });
  n.manualIdle = await look();
  const a2 = await ws.open("alice");
  n.secondTab = await look();
  a2.end();
  n.secondTabClosed = await look();

  // The display name is what the body shows (HTML-escaped in the frame).
  // The profile change itself notifies every friend (profile_update, no
  // actor in the frame).
  n.rename = sum(await J("PATCH", "/api/users/me/profile", { display_name: "Alice <&>" }, "alice"));
  n.renameSeen = await look();

  // Going invisible by hand ends the epoch; coming back starts a new one.
  say(a1, "offline");
  n.invisible = await look();
  say(a1, "online");
  n.visibleAgain = await look();

  // A reconnect inside the offline grace tells nobody, also not erin, who
  // became eligible meanwhile; the next manual change does tell her.
  q(`UPDATE users SET is_platform_banned=0 WHERE id='${id("erin")}'`);
  listeners.erin = await ws.open("erin");
  await ws.drain({ erin: listeners.erin }, 800);
  a1.end();
  await sleep(1500);
  a1 = await ws.open("alice");
  n.reconnectInGrace = await look();
  n.reconnectInGraceLines = connectLines();
  say(a1, "dnd");
  n.afterReconnectDnd = await look();

  // Offline for longer than the grace: the status is persisted, the epoch
  // ends, and the next connection (preferred status dnd) tells both.
  a1.end();
  await sleep(9500);
  n.wentOffline = await look(200);
  a1 = await ws.open("alice");
  n.connectAsDnd = await look();
  n.connectAsDndLines = connectLines();

  // An invisible connection tells nobody; becoming visible does.
  say(a1, "offline");
  await sleep(600);
  a1.end();
  await sleep(9500);
  await look(200);
  a1 = await ws.open("alice");
  n.connectInvisible = await look();
  n.connectInvisibleLines = connectLines();
  say(a1, "online");
  n.invisibleToOnline = await look();

  // The actor opts out of sharing: a new epoch tells nobody.
  n.optOut = sum(await J("PATCH", "/api/users/me/preferences", { data: { privacy: { shareOnlineUpdates: false } } }, "alice"));
  say(a1, "offline");
  await sleep(600);
  say(a1, "online");
  n.actorOptedOut = await look();
  // A stored null reads as "share" before the write and as "do not" inside
  // it: nothing is written and nobody is marked, so the same epoch still
  // delivers once the value is gone.
  prefs("alice", `{"privacy":{"shareOnlineUpdates":null}}`);
  say(a1, "offline");
  await sleep(600);
  say(a1, "online");
  n.actorNull = await look();
  prefs("alice", "{}");
  say(a1, "idle");
  n.actorSharesAgain = await look();

  // A recipient who is opted out when the epoch reaches him stays out for
  // that epoch, also after opting in again.
  prefs("bob", `{"notifications":{"reactionMode":"all"}}`);
  say(a1, "offline");
  await sleep(600);
  say(a1, "online");
  n.recipientOptedOut = await look();
  prefs("bob", `{"notifications":{"onlineFriendNotifications":true,"reactionMode":"all"}}`);
  say(a1, "dnd");
  n.recipientOptedInSameEpoch = await look();

  // A recipient without a socket still gets the row.
  listeners.bob.end();
  delete listeners.bob;
  say(a1, "offline");
  await sleep(600);
  say(a1, "online");
  n.recipientOffline = await look();
  listeners.bob = await ws.open("bob");
  await ws.drain({ bob: listeners.bob }, 800);

  // The guarded write takes its table locks with NOWAIT: while another
  // transaction writes to friendships, the run fails for every recipient,
  // is logged, and marks nobody; the same epoch delivers afterwards.
  const container = process.env.HICHAT_E2E_PG_CONTAINER;
  const dbName = q("SELECT current_database()");
  const holder = spawn("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-c",
    "BEGIN; LOCK TABLE friendships IN ROW EXCLUSIVE MODE; SELECT pg_sleep(6); COMMIT;"], { stdio: "ignore" });
  const released = new Promise((r) => holder.on("exit", r));
  const held = (table, mode) => q(`SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE c.relname='${table}' AND l.mode='${mode}' AND l.granted`) !== "0";
  const waitHeld = async (table, mode) => {
    for (let i = 0; i < 100; i++) {
      if (held(table, mode)) return true;
      await sleep(50);
    }
    throw new Error(`the ${mode} on ${table} was never taken`);
  };
  n.lockSeen = await waitHeld("friendships", "RowExclusiveLock");
  say(a1, "offline");
  await sleep(500);
  say(a1, "online");
  n.lockHeld = await look(1500);
  // Still held after the run: the failure above is the lock's.
  n.lockStillHeldAfterRun = held("friendships", "RowExclusiveLock");
  if (!n.lockStillHeldAfterRun) throw new Error("the friendships lock ended before the run was seen");
  const code = await released;
  if (code !== 0) throw new Error(`the friendships lock holder exited ${code}`);
  say(a1, "idle");
  n.lockReleased = await look();

  // ivan: a first connection tells judy and kim.
  const iv = await ws.open("ivan");
  n.ivanFirst = await look();
  // A NULL updated_at on the actor's own preferences row: prefs.Get cannot
  // scan it, so the run fails before anyone is tried.
  prefs("ivan", "{}");
  q(`UPDATE user_preferences SET updated_at=NULL WHERE user_id='${id("ivan")}'`);
  say(iv, "offline");
  await sleep(600);
  say(iv, "online");
  n.actorNullUpdatedAt = await look();
  q(`UPDATE user_preferences SET updated_at=${T} WHERE user_id='${id("ivan")}'`);
  // The run's 5 s run out while its insert waits behind a lock on the
  // inbox table: the recipient tried counts as failed with the statement's
  // text, and the next one meets the passed deadline, which is joined
  // under it.
  const holder2 = spawn("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-c",
    "BEGIN; LOCK TABLE notifications IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(10); COMMIT;"], { stdio: "ignore" });
  const released2 = new Promise((r) => holder2.on("exit", r));
  n.deadlineLockSeen = await waitHeld("notifications", "AccessExclusiveLock");
  say(iv, "offline");
  await sleep(600);
  say(iv, "online");
  // While the insert waits, its transaction holds the SHARE locks of the
  // guarded write. At the deadline pgx cancels the statement on the server
  // (pgconn asyncClose), so they go away then, well before the holder
  // commits; a statement left running would keep them until it does.
  const guardLocks = () => q(`SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid=l.relation
    WHERE l.pid<>pg_backend_pid() AND ((c.relname IN ('account_lifecycle','friendships','user_preferences') AND l.mode='ShareLock')
    OR (c.relname='notifications' AND NOT l.granted))`);
  const started = Date.now();
  let taken = false, gone = false;
  while (Date.now() - started < 6000) {
    const now = guardLocks() !== "0";
    if (now) taken = true;
    else if (taken) gone = true;
    if (gone) break;
    await sleep(100);
  }
  n.deadlineGuardLocksTaken = taken;
  n.deadlineGuardLocksGoneBeforeHolderEnds = gone;
  while (Date.now() - started < 6000) await sleep(100);
  n.deadlineLockHeldPastRun = held("notifications", "AccessExclusiveLock");
  if (!n.deadlineLockHeldPastRun) throw new Error("the notifications lock ended before the run's deadline");
  const code2 = await released2;
  if (code2 !== 0) throw new Error(`the notifications lock holder exited ${code2}`);
  n.deadline = await look();
  iv.end();
  await sleep(300);

  // The counts and the list after all of it, and the acknowledgement.
  n.finalInbox = await inbox("bob");
  n.readAll = sum(await J("POST", "/api/users/me/notifications/read-all", undefined, "bob"));
  n.readAllSeen = await look();
  n.afterReadInbox = (await inbox("bob")).count;
  await sleep(1500);
  n.logs = logs();

  // ---- 2. the other frames built in memory
  const f = (out.frames = {});
  f.friendRequest = sum(await J("POST", "/api/friends/requests", { username: "carol" }, "frank"));
  f.friendRequestSeen = await look();

  const VIEW = 1 << 12, READ = 1 << 11, SEND = 1 << 5, REACT = 1 << 6;
  q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("alice")}',${T})`);
  q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'),('s1','${id("bob")}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES
     ('every','s1','@everyone','#99AAB5',0,${VIEW | READ | SEND | REACT},1,0,0,${T}), ('own','s1','Owner','#FF0000',9,512,0,1,1,${T})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','own','s1'),('${id("alice")}','every','s1'),('${id("bob")}','every','s1')`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('t1','s1','general','text',0,${T})`);
  const posted = await J("POST", "/api/servers/s1/channels/t1/messages", { content: "react to me" }, "bob");
  f.channelMessage = posted.status;
  await look();
  f.channelReaction = sum(await J("POST", `/api/servers/s1/messages/${posted.json?.data?.id}/reactions`, { emoji: "a<&>b" }, "alice"));
  f.channelReactionSeen = await look();

  q(`INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,last_seen_at,created_at) VALUES
    ('0000000000000001','${id("alice")}','aa',NULL,'ik1','sk','sp',1,'sig',7,${T},${T})`);
  listeners.alice = a1;
  const made = await J("POST", "/api/group-dms", { name: "Pair", user_ids: [id("bob")] }, "alice");
  const g = made.json?.data?.id;
  f.groupCreate = made.status;
  await look();
  const epoch = Number(q(`SELECT key_epoch FROM group_dm_channels WHERE id='${g}'`));
  const gsend = (text) => J("POST", `/api/group-dms/${g}/messages`, { ciphertext: text, sender_device_id: "aa", e2ee_metadata: "{}", key_epoch: epoch }, "alice");
  const gm = await gsend("one");
  f.groupMessage = gm.status;
  f.groupMessageSeen = await look();
  f.groupReaction = sum(await J("POST", `/api/group-dms/${g}/messages/${gm.json?.data?.id}/reactions`, { emoji: "👍" }, "bob"));
  f.groupReactionSeen = await look();

  // ---- 3. group notifications are pushed before the delivery commits
  const c = (out.commitOrder = {});
  // The delivery transaction only locks the group row and reads. This
  // deferred trigger refuses the commit of a transaction that updated a
  // group without inserting one of its messages, which is that one and not
  // the send itself.
  q(`CREATE FUNCTION parity_refuse_commit() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN
       IF NOT EXISTS (SELECT 1 FROM group_dm_messages m WHERE m.group_id = NEW.id AND m.xmin::text = (txid_current() % 4294967296)::text) THEN
         RAISE EXCEPTION 'parity: commit refused';
       END IF;
       RETURN NULL;
     END $$;
     CREATE CONSTRAINT TRIGGER parity_refuse_commit AFTER UPDATE ON group_dm_channels DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION parity_refuse_commit();`);
  c.send = (await gsend("two")).status;
  c.seen = await look();
  q(`DROP TRIGGER parity_refuse_commit ON group_dm_channels; DROP FUNCTION parity_refuse_commit();`);
  c.sendAfter = (await gsend("three")).status;
  c.seenAfter = await look();
  await sleep(1500);
  c.logs = logs().filter((r) => r.message.startsWith("committed group inbox"));

  // ---- 4. an inbox insert the database refuses
  const r4 = (out.refusedInsert = {});
  q(`CREATE FUNCTION parity_refuse_insert() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN RAISE EXCEPTION 'parity: insert refused'; END $$;
     CREATE TRIGGER parity_refuse_insert BEFORE INSERT ON notifications FOR EACH ROW
       WHEN (NEW.kind = 'friend_request' OR NEW.payload::text LIKE '%profile_update%') EXECUTE FUNCTION parity_refuse_insert();`);
  r4.request = sum(await J("POST", "/api/friends/requests", { username: "carol" }, "judy"));
  r4.rename = sum(await J("PATCH", "/api/users/me/profile", { display_name: "Ivan" }, "ivan"));
  r4.seen = await look();
  q(`DROP TRIGGER parity_refuse_insert ON notifications; DROP FUNCTION parity_refuse_insert();`);
  await sleep(1500);
  r4.logs = JSON.parse(times(anon(ids(q(`SELECT coalesce(json_agg(t ORDER BY t.message, t.metadata), '[]') FROM (
    SELECT level, category, user_id, message, metadata, event_code, component, error_kind FROM app_logs
    WHERE created_at > '${since}'::timestamptz AND message IN ('failed to write friend_request notification', 'failed to notify profile update')) t`) || "[]"))));
  if (r4.logs.length < 2) throw new Error("the refused inserts were not logged");

  // runtime_telemetry belongs to the runtime stats logger.
  out.tables = h.tables().replace(/runtime_telemetry=\d+,/, "");

  // ---- 5. a stop while a run waits on a lock
  const s5 = (out.stopDuringRun = {});
  // A request whose body never completes: the stop waits in its HTTP drain
  // (up to five seconds) until the socket goes below.
  const slow = net.connect(Number(port), "127.0.0.1");
  slow.on("error", () => {});
  await new Promise((r) => slow.on("connect", r));
  slow.write(`POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{"a":`);
  await sleep(300);
  // bob is opted in; a new epoch of alice's tries him first or after
  // others, and his insert waits behind the inbox table's lock.
  const holder3 = spawn("docker", ["exec", "-i", container, "psql", "-U", "hichat_e2e", "-d", dbName, "-At", "-c",
    "BEGIN; LOCK TABLE notifications IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(15); COMMIT;"], { stdio: "ignore" });
  let holder3Ended = false;
  const released3 = new Promise((r) => holder3.on("exit", (c) => { holder3Ended = true; r(c); }));
  s5.lockSeen = await waitHeld("notifications", "AccessExclusiveLock");
  say(a1, "offline");
  await sleep(600);
  say(a1, "online");
  const runAt = Date.now();
  let taken3 = false;
  while (Date.now() - runAt < 3000 && !(taken3 = guardLocks() !== "0")) await sleep(50);
  s5.guardLocksTaken = taken3;
  if (!taken3) throw new Error("the run never waited on the inbox lock");
  // The signal, well inside the run's 5 s.
  const proc = h.proc();
  let exitedAt = null, exitCode = null;
  const exited = new Promise((r) => proc.once("exit", (c) => { exitedAt = Date.now(); exitCode = c; r(); }));
  const signalAt = Date.now();
  proc.stdin.write("break\n");
  let goneAt = null;
  while (Date.now() - signalAt < 9000 && !holder3Ended) {
    if (guardLocks() === "0") { goneAt = Date.now(); break; }
    await sleep(100);
  }
  s5.guardLocksGoneBeforeHolderEnds = goneAt !== null;
  // Before the run's own deadline could have cut the statement.
  s5.guardLocksGoneBeforeRunDeadline = goneAt !== null && goneAt - runAt < 4500;
  s5.lockHeldWhenSeen = held("notifications", "AccessExclusiveLock");
  slow.destroy();
  await Promise.race([exited, sleep(30000)]);
  s5.exitCode = exitCode;
  s5.exitedBeforeHolderEnds = exitedAt !== null && !holder3Ended;
  const code3 = await released3;
  if (code3 !== 0) throw new Error(`the notifications lock holder exited ${code3}`);
} finally {
  ws.closeAll();
}
h.done(out);
