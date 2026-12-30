// Two things the user lookup and Go's %q decide:
// - %q (strconv.Quote) in error texts and in audit metadata escapes what
//   strconv.IsPrint rejects: controls, separators, format characters,
//   private use and code points Unicode has not assigned; and a byte that
//   is not UTF-8, which only a query value can carry that far (a JSON body
//   has it replaced when it is decoded), is written as \xhh;
// - a user row Go cannot scan (a NULL platform_ban_reason or
//   platform_banned_by, an infinite platform_banned_at) cannot sign in or
//   pass the auth gate, and leaves the audit snapshot of that user empty.
// Usage: node contract/parity/quote-snapshot.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sum = (r) => [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, r.json === null ? anon(r.text) : null];
const send = async (method, path, body, u) => call(method, path, body === undefined ? undefined : JSON.stringify(body), as(u));
// Names by what they hold, so the summary stays readable.
const odd = {
  plain: "nobody",
  quote_backslash: 'q"u\\o',
  controls: "a\tb\nc\u0001d\u007f",
  latin1_space_hyphen: "a\u00a0b\u00adc",
  separators: "a\u2028b\u2029c\u3000d",
  format: "a\u200bb\ufeffc\u2066d",
  unassigned_bmp: "a\u0378b\u0530c",
  unassigned_astral: "a\u{e0080}b\u{1fb00}c\u{2fa1e}d",
  private_use: "a\ue000b\u{f0000}c",
  noncharacter: "a\ufffeb\u{10ffff}c",
  printable_astral: "a\u{1f600}b\u{20000}c\u{e0100}d",
  tag: "a\u{e0001}b",
};
// Query values that are not UTF-8 once unescaped, sent as written here.
const notUtf8 = {
  one_byte: "%ff",
  between_ascii: "a%ffb",
  cut_short: "%e2%82",
  surrogate: "%ed%a0%80",
  overlong: "%c0%af",
  past_max: "%f4%90%80%80",
  after_replacement_char: "%ef%bf%bd%ff",
  after_a_valid_period: "24h%ff",
  with_escapes: "%ff%22%5c%0a%fe",
  between_letters: "%c3%a7%c3x",
};
const settle = async (sql) => {
  let last = "", stable = 0;
  for (let i = 0; i < 40 && stable < 3; i++) {
    await sleep(250);
    const n = q(sql);
    stable = n === last ? stable + 1 : 0;
    last = n;
  }
};

const out = {};
try {
  const names = ["owner", "mod", "plain", "inf", "nullreason", "nullby", "banned", "target"];
  await h.register([...names, "root"]);
  const id = (u) => users[u].id;
  const VIEW = 4096, READ = 2048, KICK = 4, BAN = 8, TIMEOUT = 1 << 18, ROLES = 1 << 1, CHANNELS = 1 << 0, ALL = (1 << 24) - 1;
  q(`INSERT INTO servers(id,name,owner_id) VALUES ('s1','Main','${id("owner")}')`);
  for (const u of names) q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id(u)}')`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable) VALUES
     ('r_every','s1','@everyone','#99AAB5',0,${VIEW | READ},1,0,0), ('r_owner','s1','Owner','#FF0000',9,${ALL},0,1,1),
     ('r_mod','s1','Mod','#00FF00',5,${VIEW | READ | KICK | BAN | TIMEOUT | ROLES | CHANNELS},0,0,1), ('r_low','s1','Low','#0000FF',1,${VIEW | READ},0,0,1)`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("owner")}','r_owner','s1'), ('${id("mod")}','r_mod','s1'),
     ${names.map((u) => `('${id(u)}','r_every','s1')`).join(",")}`);

  // ---- %q in "user ... not found"
  out.friend = {};
  for (const [k, name] of Object.entries(odd)) out.friend[k] = sum(await send("POST", "/api/friends/requests", { username: name }, "owner"));
  // ---- %q in an error that echoes a query value
  q(`UPDATE users SET is_platform_admin=1 WHERE id='${id("root")}'`);
  q(`INSERT INTO livekit_instances(id,url,api_key,api_secret,is_platform_managed) VALUES ('lk1','ws://127.0.0.1:1','k','s',1)`);
  out.period = {};
  for (const [k, name] of Object.entries(odd)) out.period[k] = sum(await send("GET", `/api/admin/livekit-instances/lk1/metrics/history?period=${encodeURIComponent(name)}`, undefined, "root"));
  // Both history routes; the body is kept as bytes so that \xff written out
  // and U+FFFD cannot be taken for each other (the request's own id apart).
  out.periodBytes = {};
  for (const [k, escaped] of Object.entries(notUtf8)) {
    out.periodBytes[k] = [];
    for (const route of ["metrics/history", "metrics/timeseries"]) {
      const r = await send("GET", `/api/admin/livekit-instances/lk1/${route}?period=${escaped}`, undefined, "root");
      const body = r.text.replace(/"correlation_id":"[0-9a-f-]{36}"/, '"correlation_id":"ID"');
      out.periodBytes[k].push([r.status, r.json?.error ?? null, Buffer.from(body, "utf8").toString("hex")]);
    }
  }
  // ---- %q in audit metadata: role and channel names
  out.role = {};
  out.channel = {};
  for (const [k, name] of Object.entries(odd)) {
    const r = await send("POST", "/api/servers/s1/roles", { name: `r ${name}`, color: "#112233", permissions: 0 }, "owner");
    out.role[k] = [r.status, anon(r.json?.error ?? null), r.json?.data?.name ?? null];
    const c = await send("POST", "/api/servers/s1/channels", { name: `c ${name}`, type: "text" }, "owner");
    out.channel[k] = [c.status, anon(c.json?.error ?? null), c.json?.data?.name ?? null];
  }
  await settle("SELECT count(*) FROM audit_logs");
  // The metadata as stored, byte for byte (hex keeps every escape visible).
  out.metadata = q(`SELECT string_agg(event_type || ' ' || metadata || ' ' || encode(convert_to(metadata, 'UTF8'), 'hex'), E'\n' ORDER BY event_type, metadata) FROM audit_logs`);

  // ---- user rows Go cannot scan
  q(`ALTER TABLE users ALTER COLUMN platform_ban_reason DROP NOT NULL`);
  q(`ALTER TABLE users ALTER COLUMN platform_banned_by DROP NOT NULL`);
  q(`UPDATE users SET platform_banned_at='infinity' WHERE id='${id("inf")}'`);
  q(`UPDATE users SET platform_ban_reason=NULL WHERE id='${id("nullreason")}'`);
  q(`UPDATE users SET platform_banned_by=NULL WHERE id='${id("nullby")}'`);
  // A row with every ban column set reads fine.
  q(`UPDATE users SET platform_ban_reason='r', platform_banned_by='${id("owner")}', platform_banned_at=TIMESTAMPTZ '2024-02-29 13:45:59.123456+00' WHERE id='${id("banned")}'`);
  out.gate = {};
  out.login = {};
  for (const u of ["plain", "inf", "nullreason", "nullby", "banned"]) {
    out.gate[u] = sum(await send("GET", "/api/users/me", undefined, u)).slice(0, 3);
    const r = await call("POST", "/api/auth/login", JSON.stringify({ username: u, password: "password123" }), { "X-Forwarded-For": `198.51.100.${Object.keys(out.login).length + 1}` });
    out.login[u] = [r.status, anon(r.json?.error ?? null), r.json?.code ?? null, typeof r.json?.data?.access_token];
  }
  // Each as the target of a moderation action by a readable actor: the
  // audit row's target_snapshot.
  q(`DELETE FROM audit_logs`);
  out.timeout = {};
  for (const u of ["plain", "inf", "nullreason", "nullby", "banned"])
    out.timeout[u] = sum(await send("PUT", `/api/servers/s1/members/${id(u)}/timeout`, { duration_seconds: 60, reason: u }, "mod")).slice(0, 3);
  out.kick = {};
  for (const u of ["plain", "inf", "nullreason"])
    out.kick[u] = sum(await send("DELETE", `/api/servers/s1/members/${id(u)}`, undefined, "mod")).slice(0, 3);
  await settle("SELECT count(*) FROM audit_logs");
  // And an actor that stops being readable after it signed in: its request
  // is refused at the gate, so no row; then one whose row breaks between
  // the gate and the audit write cannot be staged from outside.
  out.audit = anon(q(`SELECT string_agg(event_type || ' ' || metadata || ' actor=' || coalesce(actor_snapshot, 'NULL') || ' target=' || coalesce((SELECT username FROM users WHERE id = target_user_id), '-') || ' ' || coalesce(target_snapshot, 'NULL'), E'\n' ORDER BY event_type, metadata) FROM audit_logs`))
    .replace(/"expires_at":"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ"/g, '"expires_at":"T"');
} catch (e) {
  out.crash = String(e.stack);
}
h.done(out);
