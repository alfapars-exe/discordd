// The music bot's ways to its LiveKit server, Go against Rust: TURN over UDP,
// TCP and TLS, force_relay, ICE-TCP, a server whose certificate is not
// trusted, a lossy network. The bot runs in a Linux container that cannot
// reach LiveKit's media address (crates/server/tools/ice-lab.sh sets the
// networks up); the listener is on the other side, so what it hears came the
// way under test. What the join answer names as ICE servers is LiveKit's own
// or, where LiveKit's configuration cannot say it, written by
// signal-proxy.mjs.
//
// Each scenario plays a song, counts what the listener hears, resumes (the
// signal socket is cut), joins again (LiveKit's Leave with RECONNECT) and
// stops; a scenario whose name is in NOTHING must fail to join instead.
//
// A scenario that cannot run to its end is `failed` in the output, and the
// script exits with 1: two equal failures say nothing about the servers.
//
// Run once per server and diff the two outputs. Times and rates go to stderr.
// Usage: node contract/parity/music-ice.mjs <server-exe> <port> <scenario>...
// Needs HICHAT_E2E_POSTGRES_DSN, HICHAT_E2E_PG_CONTAINER (harness.mjs) and,
// all set by ice-lab.sh:
//   MUSIC_AUDIO_LIVEKIT_KEY, _SECRET
//   MUSIC_ICE_CONTAINER       the server's container, MUSIC_ICE_EAR the listener's
//   MUSIC_ICE_LIVEKIT_API     http://127.0.0.1:<port>, LiveKit's HTTP port here
//   MUSIC_ICE_LIVEKIT_EAR     LiveKit's signal URL for the listener
//   MUSIC_PROXY_CONTROL       the proxy's control address here
//   MUSIC_PROXY_SIGNAL        the proxy's signal URL for the server
//   MUSIC_ICE_CA              the test CA in the server's container; only its
//                             process gets it (SSL_CERT_FILE)
//   MUSIC_ICE_OTHER_CA        a CA that signed nothing here
//   MUSIC_ICE_LONG            seconds that the scenario `long` plays (720)
import { createHmac } from "node:crypto";
import { open } from "./harness.mjs";
import { listen } from "./music-listener.mjs";
import { bytes, number } from "./signal-proxy.mjs";
import { wsClients } from "./wsclient.mjs";

const [exe, port, ...scenarios] = process.argv.slice(2);
const E = process.env, sleep = (ms) => new Promise((r) => setTimeout(r, ms));
for (const k of ["MUSIC_AUDIO_LIVEKIT_KEY", "MUSIC_AUDIO_LIVEKIT_SECRET", "MUSIC_ICE_CONTAINER", "MUSIC_ICE_EAR", "MUSIC_ICE_LIVEKIT_API", "MUSIC_ICE_LIVEKIT_EAR", "MUSIC_PROXY_CONTROL", "MUSIC_PROXY_SIGNAL"]) if (!E[k]) throw new Error(`set ${k}`);
const raw = (name, v) => process.stderr.write(`${name}: ${typeof v === "string" ? v : JSON.stringify(v)}\n`);
const ctl = async (path, body = {}) => (await fetch(`${E.MUSIC_PROXY_CONTROL}/${path}`, { method: "POST", body: JSON.stringify(body) })).json();

const T = "turn.test", url = (u) => ({ urls: [u] });
const WAYS = {
  // LiveKit's answer as it is.
  asSent: {},
  forceRelay: { join: { relay: true } },
  turnUdp: { join: { ice: [url(`turn:${T}:19478?transport=udp`)] } },
  turnTcp: { join: { ice: [url(`turn:${T}:5349?transport=tcp`)] } },
  turnTls: { join: { ice: [url(`turns:${T}:443?transport=tcp`)] } },
  // The same with only another CA trusted, and by a name that the certificate
  // does not have.
  turnTlsUntrusted: { join: { ice: [url(`turns:${T}:443?transport=tcp`)] }, env: { SSL_CERT_FILE: E.MUSIC_ICE_OTHER_CA ?? "" } },
  // No trust anchor at all: the server has nothing to check with.
  turnTlsNoRoots: { join: { ice: [url(`turns:${T}:443?transport=tcp`)] }, env: { SSL_CERT_FILE: "" } },
  turnTlsOtherName: { join: { ice: [url("turns:other.test:443?transport=tcp")] } },
  noServers: { join: { ice: [] } },
  // LiveKit never names one; next to one that works it must do no harm.
  turnsUdpBesideTurn: { join: { ice: [url(`turns:${T}:5350?transport=udp`), url(`turn:${T}:19478?transport=udp`)] } },
  lossy: { lossy: { loss: 0.05, reorder: 0.05, seed: 7 }, times: true },
  long: { join: { ice: [url(`turn:${T}:19478?transport=udp`)] } },
  iceTcpOnly: {},
};
const NOTHING = ["noServers", "turnTlsUntrusted", "turnTlsNoRoots", "turnTlsOtherName", "iceTcpOnly"];
for (const s of scenarios) if (!WAYS[s]) throw new Error(`no scenario ${s}`);

const h = await open(exe, port, { container: { name: E.MUSIC_ICE_CONTAINER, env: { PATH: "/w:/usr/local/bin:/usr/bin:/bin", TRUSTED_PROXIES: "172.16.0.0/12" } } });
const { q, call, anon, users, as } = h;
const ws = wsClients(h, port);
const b64url = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
const bot = async () => {
  const now = Math.floor(Date.now() / 1000);
  const claims = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: E.MUSIC_AUDIO_LIVEKIT_KEY, sub: "music-ice-test", nbf: now - 5, exp: now + 600, video: { roomAdmin: true, roomList: true, room: "s1:v1" } })}`;
  const r = await fetch(`${E.MUSIC_ICE_LIVEKIT_API}/twirp/livekit.RoomService/ListParticipants`, { method: "POST", body: JSON.stringify({ room: "s1:v1" }),
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${claims}.${createHmac("sha256", E.MUSIC_AUDIO_LIVEKIT_SECRET).update(claims).digest("base64url")}` } });
  return ((await r.json()).participants ?? []).find((p) => p.identity?.startsWith("__music_bot__:")) ?? null;
};
const until = async (test, what, timeout = 30000) => {
  for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) { const v = await test(); if (v) return v; }
  throw new Error(`no ${what}`);
};
const NAMES = ["alice", "ben", "cem", "dan", "eve"];
const send = (method, rest, body, u = "alice") => call(method, `/api/servers/s1/channels/v1/music/${rest}`, body === undefined ? undefined : JSON.stringify(body), as(u));
const between = (name, v, lo, hi) => { raw(name, v); return v >= lo && v <= hi ? `${lo} to ${hi}` : v; };
let turn = 0;
const out = {};

const scenario = async (name) => {
  const way = WAYS[name];
  await ctl("set", {});
  await h.restart({ LIVEKIT_URL: E.MUSIC_PROXY_SIGNAL, LIVEKIT_API_KEY: E.MUSIC_AUDIO_LIVEKIT_KEY, LIVEKIT_API_SECRET: E.MUSIC_AUDIO_LIVEKIT_SECRET, ...(E.MUSIC_ICE_CA ? { SSL_CERT_FILE: E.MUSIC_ICE_CA } : {}), ...way.env });
  const conns = {};
  for (const u of NAMES) { conns[u] = await ws.open(u); conns[u].send({ op: "voice_join", d: { channel_id: "v1", is_muted: false, is_deafened: false } }); }
  await sleep(1000);
  await ctl("clear");
  await ctl("set", { join: way.join });
  q("DELETE FROM app_logs");
  const offset = h.log().length, r = { };
  const token = (await call("POST", "/api/servers/s1/voice/token", JSON.stringify({ channel_id: "v1" }), as("alice"))).json.data;
  // A listener has UDP only, too: with LiveKit's TCP port alone it hears nothing.
  const ear = name === "iceTcpOnly" ? null : listen("docker", ["exec", "-i", E.MUSIC_ICE_EAR, "/w/music-subscriber", E.MUSIC_ICE_LIVEKIT_EAR, token.token, token.e2ee_passphrase, String(token.e2ee_key_index)]);
  await ear?.event((x) => x.ev === "connected", "listener");
  const packets = (after) => ear.lines.filter((l) => l.ev === "packet" && !l.sif && l.at > after);
  // `n` packets after `at`: how long they took to begin, and the rate.
  const hears = async (what, at, n = 300) => {
    const got = await until(() => { const p = packets(at); return p.length > n && p; }, `audio: ${what}`, 60000);
    raw(`${name}, ${what}: first packet after ms`, got[0].at - at);
    const span = got[n].at_us - got[0].at_us, steps = got.slice(1, n).map((p, i) => (p.at_us - got[i].at_us) / 1000);
    return { decrypted: got.slice(0, n).every((p) => p.sha), msPerPacket: way.times ? (raw(`${name}, ${what}: ms per packet`, span / n / 1000), "see stderr") : between(`${name}, ${what}: ms per packet`, Math.round(span / n / 10) / 100, 19.7, 20.3), longest: (raw(`${name}, ${what}: longest step, ms`, Math.max(...steps)), undefined) };
  };
  const song = (id) => send("POST", "play", { url: `https://www.youtube.com/watch?v=${id}` }, NAMES[turn++ % NAMES.length]);
  const t0 = Date.now(), played = await song("t60L044R088");
  r.play = [played.status, anon(played.json?.error ?? null)];
  raw(`${name}: Play answered after ms`, Date.now() - t0);
  { const { ice, relay } = await ctl("ice"); raw(`${name}: ICE servers LiveKit sent`, { ice, relay }); }
  if (NOTHING.includes(name)) {
    r.joinTime = between(`${name}: join, ms`, Date.now() - t0, 9500, 13000);
    r.bot = await bot();
  } else if (played.status !== 200) {
    process.exitCode = 1;
  } else {
    r.repeat = (await send("PUT", "repeat", { mode: "one" })).status;
    r.first = await hears("the song", t0);
    if (name === "long") {
      const seconds = Number(E.MUSIC_ICE_LONG ?? 720), from = Date.now();
      await sleep(seconds * 1000);
      const p = packets(from), gaps = p.slice(1).map((x, i) => x.at_us - p[i].at_us), sids = new Set((await ctl("log")).log.filter((e) => e.name === "dial").map((e) => e.conn));
      raw("long: packets, longest step ms, dials", [p.length, Math.max(...gaps) / 1000, sids.size]);
      r.long = { longestStep: between("long: longest step, ms", Math.round(Math.max(...gaps) / 1000), 0, 2500), dials: sids.size, all: p.length >= seconds * 48 };
    }
    if (way.lossy) {
      await ctl("set", { lossy: way.lossy });
      const from = Date.now();
      await sleep(40000);
      const mangled = (await ctl("ice")).mangled, p = packets(from), dseq = [...p].sort((a, b) => a.n - b.n);
      const have = new Set(dseq.map((x) => x.seq)), span = (p.at(-1).at_us - p[0].at_us) / 20000;
      const steps = p.slice(1).map((x, i) => (x.at_us - p[i].at_us) / 1000);
      raw("lossy", { mangled, heard: have.size, of: Math.round(span), lost: Math.round((1 - have.size / span) * 1000) / 10, longestStep: Math.max(...steps), dials: (await ctl("log")).log.filter((e) => e.name === "dial").length });
      r.lossy = { heardShare: between("lossy: heard, %", Math.round((have.size / span) * 1000) / 10, 85, 100), decrypted: p.every((x) => x.sha), dials: (await ctl("log")).log.filter((e) => e.name === "dial").length };
    }
    let t = Date.now();
    await ctl("cut");
    await until(async () => (await ctl("log")).log.some((e) => e.dir === "out" && e.name === "sync_state"), "SyncState");
    // The ICE restart takes the path away up to 2 s after the cut, over a relay.
    await sleep(3000);
    { const p = packets(t); raw(`${name}: longest silence of the resume, ms`, Math.max(...p.slice(1).map((x, i) => x.at - p[i].at))); }
    r.afterResume = await hears("after the resume", Date.now());
    await ctl("clear");
    t = Date.now();
    await ctl("inject", { b64: bytes(8, number(3, 2)).toString("base64") });
    await until(async () => (await ctl("log")).log.some((e) => e.dir === "in" && e.name === "track_published"), "publication", 60000);
    await sleep(500);
    r.afterReconnect = await hears("after the reconnect", Date.now());
    raw(`${name}: publication after the Leave, ms`, (await ctl("log")).log.find((e) => e.name === "track_published").t - t);
  }
  const stopped = await send("POST", "stop");
  await until(async () => (await bot()) === null, "end of the bot", 40000);
  r.stop = stopped.status;
  await sleep(1200);
  r.logged = [...new Set(q(`SELECT level || '|' || message || '|' || COALESCE(metadata,'') FROM app_logs WHERE message ILIKE '%connectBot%' OR message ILIKE '%playback failed%'`).split("\n").filter(Boolean).map((l) => anon(l).replace(/"duration[^,}]*/g, "")))];
  raw(`${name}: server log`, h.log().slice(offset).split("\n").filter((l) => /turn|relay|ice|certificate|x509|lksdk|stun/i.test(l) && !/http request|voice_/.test(l)).map((l) => l.slice(0, 300)).slice(0, 30));
  await ear?.quit();
  ws.closeAll();
  out[name] = r;
};

try {
  await h.register(NAMES);
  const id = (u) => users[u].id;
  await h.restart({ LIVEKIT_URL: E.MUSIC_PROXY_SIGNAL, LIVEKIT_API_KEY: E.MUSIC_AUDIO_LIVEKIT_KEY, LIVEKIT_API_SECRET: E.MUSIC_AUDIO_LIVEKIT_SECRET });
  const lk1 = q(`SELECT id FROM livekit_instances ORDER BY created_at LIMIT 1`), at = `TIMESTAMPTZ '2025-03-04 10:11:12.345678+00'`;
  q(`INSERT INTO servers(id,name,owner_id,icon_url,created_at,livekit_instance_id) VALUES ('s1','Main','${id("alice")}',NULL,${at},'${lk1}')`);
  q(`INSERT INTO server_members(server_id,user_id,position) VALUES ${NAMES.map((u) => `('s1','${id(u)}',1)`)}`);
  q(`INSERT INTO roles(id,server_id,name,color,position,permissions,is_default,is_owner,mentionable,created_at) VALUES ('every','s1','@everyone','#99AAB5',0,${(1 << 12) | (1 << 11) | 64 | 128},1,0,0,${at}), ('owner1','s1','Owner','#FF0000',9,512,0,1,1,${at})`);
  q(`INSERT INTO user_roles(user_id,role_id,server_id) VALUES ('${id("alice")}','owner1','s1'),${NAMES.map((u) => `('${id(u)}','every','s1')`)}`);
  q(`INSERT INTO channels(id,server_id,name,type,position,created_at) VALUES ('v1','s1','Lounge','voice',0,${at})`);
  for (const s of scenarios) {
    try { await scenario(s); } catch (e) {
      process.exitCode = 1;
      out[s] = { failed: String(e?.message ?? e) };
      raw(`${s}: server log tail`, h.log().split("\n").slice(-25).join("\n"));
      ws.closeAll();
    }
  }
} catch (e) { process.exitCode = 1; out.failed = String(e?.stack ?? e); raw("server log tail", h.log().split("\n").slice(-40).join("\n")); }
console.log(JSON.stringify(out, null, 1));
process.exit(process.exitCode ?? 0);
