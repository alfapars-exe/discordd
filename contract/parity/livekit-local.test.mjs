// node --test contract/parity/livekit-local.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { publicServers } from "./livekit-local.mjs";

test("a public ICE server is found among local ones", () => {
  const local = ["stun:127.0.0.1:9", "turn:turn.test:19478?transport=udp", "stun:172.30.80.1:9", "turns:10.0.0.1:443?transport=tcp", "stun:[::1]:9"];
  const far = ["stun:stun.l.google.com:19302", "stun:global.stun.twilio.com:3478", "stun:172.15.0.1:9", "turn:1.2.3.4", "stun:127.0.0.1.example.com:1"];
  assert.deepEqual(publicServers([{ urls: local }]), []);
  assert.deepEqual(publicServers([{ urls: local }, { urls: far }]), far);
});
