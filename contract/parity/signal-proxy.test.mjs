// node --test contract/parity/signal-proxy.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { bytes, fields, iceOf, number, withIce } from "./signal-proxy.mjs";

const server = Buffer.concat([bytes(1, "turn:a:1?transport=udp"), bytes(2, "user"), bytes(3, "secret")]);
const join = bytes(1, Buffer.concat([bytes(4, "1.13"), bytes(5, server), number(6, 1), bytes(8, Buffer.concat([number(3, 1), number(5, 1)])), number(10, 300)]));

test("a join answer's ICE servers and force_relay are read and replaced", () => {
  assert.deepEqual(iceOf(join), { ice: [{ urls: ["turn:a:1?transport=udp"], username: "user", credential: "secret" }], relay: 1 });
  const changed = withIce(join, { relay: true, ice: [{ urls: ["turns:x:443?transport=tcp"] }, { urls: ["stun:y:1"], username: "", credential: "" }] });
  assert.deepEqual(iceOf(changed), { relay: 2, ice: [{ urls: ["turns:x:443?transport=tcp"], username: "user", credential: "secret" }, { urls: ["stun:y:1"], username: "", credential: "" }] });
  // Everything else stays, once each.
  const f = fields(fields(changed)[0].v);
  assert.deepEqual(f.map((x) => x.n), [4, 5, 5, 6, 8, 10]);
  assert.equal(f.at(-1).v, 300);
  assert.equal(fields(f[4].v)[0].v, 1);
});
test("a reconnect answer has them elsewhere; other messages stay as they are", () => {
  const reconnect = bytes(19, bytes(1, server));
  assert.equal(iceOf(withIce(reconnect, { relay: true })).relay, 2);
  assert.deepEqual(withIce(join, {}), join);
  assert.deepEqual(withIce(bytes(3, "offer"), { relay: true }), bytes(3, "offer"));
});
