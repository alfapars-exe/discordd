// The LiveKit server of a test run must not send the bot to the internet:
// without a TURN server or `rtc.stun_servers` in its configuration LiveKit
// names public STUN servers (Google's, Twilio's), and every bot asks them.
// `localIceOnly` joins an empty room and throws when the join answer names an
// ICE server that is not on this machine or in a private network. For a
// LiveKit of your own set, for instance,
//   rtc: { stun_servers: ["127.0.0.1:<a port nobody listens on>"] }
import { createHmac } from "node:crypto";
import { iceOf } from "./signal-proxy.mjs";

const LOCAL = /^(localhost|127\.\d+\.\d+\.\d+|10\.\d+\.\d+\.\d+|192\.168\.\d+\.\d+|172\.(1[6-9]|2\d|3[01])\.\d+\.\d+|\[::1\]|[\w.-]+\.test)$/;
export const publicServers = (ice) => ice.flatMap((s) => s.urls).filter((u) => !LOCAL.test(/^(?:stun|turn)s?:(\[[^\]]*\]|[^:?]*)/.exec(u)?.[1] ?? ""));

export async function localIceOnly(url, key, secret) {
  const b64url = (v) => Buffer.from(typeof v === "string" ? v : JSON.stringify(v)).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  const body = `${b64url({ alg: "HS256", typ: "JWT" })}.${b64url({ iss: key, sub: "ice-check", nbf: now - 5, exp: now + 60, video: { roomJoin: true, room: "ice-check" } })}`;
  const token = `${body}.${createHmac("sha256", secret).update(body).digest("base64url")}`;
  const ws = new WebSocket(`${url}/rtc?protocol=15&sdk=js&version=2.0.0&access_token=${token}`);
  ws.binaryType = "arraybuffer";
  try {
    const ice = await new Promise((ok, no) => {
      ws.onmessage = (m) => { const a = typeof m.data === "string" ? null : iceOf(Buffer.from(m.data)); if (a) ok(a.ice); };
      ws.onerror = ws.onclose = () => no(new Error("LiveKit did not answer the join of the ICE check"));
      setTimeout(no, 10000, new Error("no join answer from LiveKit within 10 s")).unref();
    });
    const bad = publicServers(ice);
    if (bad.length) throw new Error(`this LiveKit names public ICE servers (${bad.join(", ")}): set rtc.stun_servers to a local address`);
  } finally {
    ws.close();
  }
}
