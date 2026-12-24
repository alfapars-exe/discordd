// E2EE devices on a fresh database: register (validation order, trimming,
// display-name limits, the upsert keeping its id, initial prekeys in the
// same transaction, a failing prekey batch rolling the device back), the
// lists, delete, signed-prekey rotation (stored untrimmed), prekey upload
// (duplicates ignored, a missing device's foreign key failing after the
// earlier rows), the prekey count and the bundles that consume one
// one-time prekey per device. Seeded rows with fixed times are compared
// exactly; live times by shape. Run once per server and diff.
// Usage: node contract/parity/devices.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const { q, call, anon, users, as } = h;
const live = (s) => typeof s === "string" ? s.replace(/\b(?!2025-03-04)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g, (_, f, z) => `<live ${z}>`) : s;
const mask = (v) => JSON.parse(live(anon(JSON.stringify(v))));
const sum = (r) => mask([r.status, r.json?.error ?? null, r.json?.code ?? null, r.json?.correlation_id ? "cid" : null,
  r.json === null ? r.text : (r.json?.data === undefined ? "<no data>" : r.json.data), r.text.endsWith("\n")]);

const out = {};
try {
  await h.register(["alice", "bob", "carol"]);
  const id = (u) => users[u].id;
  const send = async (method, path, body, u = "alice") => sum(await call(method, path, body === undefined ? undefined : (typeof body === "string" ? body : JSON.stringify(body)), as(u)));
  const T = (s) => `TIMESTAMPTZ '2025-03-04 10:11:${s}+00'`;
  q(`INSERT INTO user_devices(id,user_id,device_id,display_name,identity_key,signing_key,signed_prekey,signed_prekey_id,signed_prekey_signature,registration_id,last_seen_at,created_at) VALUES
    ('0000000000000001','${id("carol")}','zeta',NULL,'ik<1>',NULL,'sp',1,'sig',5,${T("12.5")},${T("12")}),
    ('0000000000000002','${id("carol")}','alpha','Désk & <tab>','ik2','sk2','sp2',2,'sig2',6,${T("13")},${T("12.123456")}),
    ('0000000000000003','${id("carol")}','mid','x','ik3','','sp3',3,'sig3',7,${T("14.100000")},${T("12.000001")})`);
  q(`INSERT INTO device_one_time_prekeys(id,device_id,user_id,prekey_id,public_key,created_at) VALUES
    ('a1','alpha','${id("carol")}',11,'k11',${T("20")}),('a2','alpha','${id("carol")}',12,'k12',${T("21")}),
    ('z1','zeta','${id("carol")}',31,'k31',${T("22")})`);

  out.seededList = await send("GET", "/api/devices", undefined, "carol");
  out.seededPublic = await send("GET", `/api/users/${id("carol")}/devices`);
  out.emptyList = await send("GET", "/api/devices", undefined, "bob");
  out.emptyPublic = await send("GET", `/api/users/${id("bob")}/devices`);
  out.emptyBundles = await send("GET", `/api/users/${id("bob")}/prekey-bundles`);
  out.missingUserBundles = await send("GET", "/api/users/nobody/prekey-bundles");
  out.counts0 = [await send("GET", "/api/devices/alpha/prekey-count", undefined, "carol"), await send("GET", "/api/devices/nope/prekey-count", undefined, "carol")];
  out.bundles1 = await send("GET", `/api/users/${id("carol")}/prekey-bundles`);
  out.bundles2 = await send("GET", `/api/users/${id("carol")}/prekey-bundles`);
  out.bundles3 = await send("GET", `/api/users/${id("carol")}/prekey-bundles`);
  out.counts1 = await send("GET", "/api/devices/alpha/prekey-count", undefined, "carol");

  const full = { device_id: " d1 ", display_name: "  Laptop <1> ", identity_key: " ik ", signing_key: " sk ", signed_prekey: " sp ", signed_prekey_id: 9, signed_prekey_signature: " sg ", registration_id: 77 };
  for (const [name, body] of Object.entries({
    empty: "", nul: "null", arr: "[]", str: `"x"`, bad: "{", obj: "{}",
    noIdentity: { device_id: "x" }, noSp: { device_id: "x", identity_key: "i" }, noSig: { device_id: "x", identity_key: "i", signed_prekey: "s" },
    blanks: { device_id: " ", identity_key: "i", signed_prekey: "s", signed_prekey_signature: "g" },
    long: { ...full, device_id: "long", display_name: "é".repeat(65) }, long64: { ...full, device_id: "long64", display_name: "é".repeat(64) },
    bidi: { ...full, device_id: "bidi", display_name: "a\u202Eb" }, ctl: { ...full, device_id: "ctl", display_name: "a\u0007" },
    typeErr: `{"device_id":"t","identity_key":"i","signed_prekey":"s","signed_prekey_signature":"g","registration_id":"1"}`,
    float: `{"device_id":"t","identity_key":"i","signed_prekey":"s","signed_prekey_signature":"g","registration_id":1.0}`,
    trailing: `{"device_id":"tr","identity_key":"i","signed_prekey":"s","signed_prekey_signature":"g"} garbage`,
    folded: `{"DEVICE_ID":"fold","Identity_Key":"i","signed_PREKEY":"s","signed_prekey_signature":"g","unknown":1}`,
  })) out[`reg_${name}`] = await send("POST", "/api/devices", typeof body === "string" ? body : JSON.stringify(body));
  out.regFull = await send("POST", "/api/devices", { ...full, one_time_prekeys: [{ prekey_id: 1, public_key: "p1" }, { prekey_id: 2, public_key: "" }, { prekey_id: 1, public_key: "dup" }] });
  const before = q(`SELECT id FROM user_devices WHERE device_id='d1'`);
  out.regUpsert = await send("POST", "/api/devices", { device_id: "d1", identity_key: "ik9", signed_prekey: "sp9", signed_prekey_signature: "sg9", one_time_prekeys: [{ prekey_id: 3, public_key: "p3" }] });
  out.upsertKeptId = q(`SELECT id FROM user_devices WHERE device_id='d1'`) === before;
  out.regReuse = await send("POST", "/api/devices", `{"device_id":"reuse","identity_key":"i","signed_prekey":"s","signed_prekey_signature":"g","one_time_prekeys":[{"prekey_id":5,"public_key":"a"},{"prekey_id":6,"public_key":"b"}],"one_time_prekeys":[{"prekey_id":7}]}`);
  out.regBobSame = await send("POST", "/api/devices", { device_id: "d1", identity_key: "b", signed_prekey: "b", signed_prekey_signature: "b" }, "bob");

  out.upload = {
    none: await send("POST", "/api/devices/d1/prekeys", {}), empty: await send("POST", "/api/devices/d1/prekeys", { one_time_prekeys: [] }),
    blank: await send("POST", "/api/devices/d1/prekeys", { one_time_prekeys: [{ prekey_id: 8, public_key: " \t" }] }),
    bad: await send("POST", "/api/devices/d1/prekeys", "{"), typeErr: await send("POST", "/api/devices/d1/prekeys", `{"one_time_prekeys":[{"prekey_id":"8","public_key":"x"}]}`),
    ok: await send("POST", "/api/devices/d1/prekeys", { one_time_prekeys: [{ prekey_id: 8, public_key: " k8 " }, { prekey_id: 3, public_key: "again" }, { prekey_id: 9, public_key: "k9" }] }),
    reuseBlank: await send("POST", "/api/devices/d1/prekeys", `{"one_time_prekeys":[{"prekey_id":20,"public_key":""}],"one_time_prekeys":[{"prekey_id":21}]}`),
    reuseKept: await send("POST", "/api/devices/d1/prekeys", `{"one_time_prekeys":[{"prekey_id":22,"public_key":"kept"}],"one_time_prekeys":[{"prekey_id":23}]}`),
    missingDevice: await send("POST", "/api/devices/ghost/prekeys", { one_time_prekeys: [{ prekey_id: 1, public_key: "x" }] }),
  };
  out.count = await send("GET", "/api/devices/d1/prekey-count");
  out.signed = {
    blank: await send("PUT", "/api/devices/d1/signed-prekey", { signed_prekey: " ", signed_prekey_signature: "x" }),
    noSig: await send("PUT", "/api/devices/d1/signed-prekey", { signed_prekey: "x" }),
    missing: await send("PUT", "/api/devices/ghost/signed-prekey", { signed_prekey: "x", signed_prekey_signature: "y" }),
    bad: await send("PUT", "/api/devices/d1/signed-prekey", "[]"),
    ok: await send("PUT", "/api/devices/d1/signed-prekey", { signed_prekey: " new ", signed_prekey_id: 44, signed_prekey_signature: " nsig " }),
  };
  out.list = await send("GET", "/api/devices");
  out.bundlesAlice = await send("GET", `/api/users/${id("alice")}/prekey-bundles`, undefined, "bob");
  out.del = {
    missing: await send("DELETE", "/api/devices/ghost"), other: await send("DELETE", "/api/devices/d1", undefined, "carol"),
    ok: await send("DELETE", "/api/devices/reuse"), again: await send("DELETE", "/api/devices/reuse"),
  };
  out.rows = anon(q(`SELECT user_id, device_id, coalesce(display_name,'NULL'), identity_key, coalesce(signing_key,'NULL'), signed_prekey, signed_prekey_id, signed_prekey_signature, registration_id, last_seen_at >= created_at FROM user_devices ORDER BY device_id, identity_key`));
  out.prekeys = anon(q(`SELECT user_id, device_id, prekey_id, public_key FROM device_one_time_prekeys ORDER BY device_id, prekey_id`));
  // ---- hub frames: device_list_update to the owner and each server they
  // share (bob shares s1 with alice, carol shares nothing), the key change
  // and prekey_low after a bundle read.
  {
    const T0 = `TIMESTAMPTZ '2025-03-04 10:11:12+00'`;
    q(`INSERT INTO servers(id,name,owner_id,created_at) VALUES ('s1','Main','${id("alice")}',${T0}), ('s2','Two','${id("alice")}',${T0})`);
    q(`INSERT INTO server_members(server_id,user_id) VALUES ('s1','${id("alice")}'),('s1','${id("bob")}'),('s2','${id("alice")}')`);
    const ws = wsClients(h, port);
    const c = { alice: await ws.open("alice"), bob: await ws.open("bob"), carol: await ws.open("carol") };
    await ws.drain(c);
    await send("POST", "/api/devices", { device_id: "wsdev", identity_key: "i", signed_prekey: "s", signed_prekey_signature: "g", one_time_prekeys: [{ prekey_id: 1, public_key: "p" }] });
    out.wsRegister = await ws.step(c);
    await send("POST", "/api/devices", { device_id: "wsdev", identity_key: "i2", signed_prekey: "s", signed_prekey_signature: "g" });
    out.wsReRegister = await ws.step(c);
    await send("PUT", "/api/devices/wsdev/signed-prekey", { signed_prekey: "n", signed_prekey_id: 2, signed_prekey_signature: "g" });
    out.wsKeyChange = await ws.step(c);
    await send("GET", `/api/users/${id("alice")}/prekey-bundles`, undefined, "bob");
    out.wsPrekeyLow = await ws.step(c);
    await send("DELETE", "/api/devices/wsdev");
    out.wsDelete = await ws.step(c);
    await send("DELETE", "/api/devices/wsdev");
    out.wsDeleteAgain = await ws.step(c);
    ws.closeAll();
  }
  out.tables = h.tables().replace(/runtime_telemetry=\d+/, "runtime_telemetry=*");
} catch (e) {
  out.error = String(e.stack ?? e);
}
h.done(out);
