import assert from "node:assert/strict";
import { test } from "node:test";
import { Normalizer } from "./normalize.mjs";

test("IDs keep identity inside one record and differ from each other", () => {
  const n = new Normalizer();
  const out = n.value({ id: "39b870fa4ec14f9b", owner_id: "39b870fa4ec14f9b", other_id: "0eb5291fd75316eb", user_ids: ["39b870fa4ec14f9b"] });
  assert.deepEqual(out, { id: "<id:1>", other_id: "<id:2>", owner_id: "<id:1>", user_ids: ["<id:1>"] });
});

test("UUIDs, JWTs, times and long tokens become placeholders", () => {
  const n = new Normalizer();
  const jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2lnbmF0dXJlc2lnbmF0dXJl";
  assert.equal(n.string(`a ${jwt} b`), "a <jwt> b");
  assert.equal(n.string("0F1A2B3C-0000-4000-8000-000000000000 and 0f1a2b3c-0000-4000-8000-000000000000"), "<uuid:1> and <uuid:1>");
  assert.equal(n.string("at 2026-12-17T14:25:57.7358597+03:00"), "at <time>");
  assert.equal(n.string("Wed, 17 Dec 2026 11:25:57 GMT"), "<http-date>");
});

test("volatile numbers and build strings are masked by key, others kept", () => {
  const n = new Normalizer();
  assert.deepEqual(n.value({ uptime_seconds: 12, last_checked_seconds_ago: 3, expires_in: 900, count: 2, version: "2.11.133" }), {
    count: 2, expires_in: "<number>", last_checked_seconds_ago: "<number>", uptime_seconds: "<number>", version: "<build>",
  });
});

test("short hex that is not an ID stays, so real values still compare", () => {
  const n = new Normalizer();
  assert.deepEqual(n.value({ color: "ff00aa", code: "BAD_REQUEST" }), { code: "BAD_REQUEST", color: "ff00aa" });
});

test("Set-Cookie keeps name and attributes, drops value and absolute expiry", () => {
  const n = new Normalizer();
  assert.equal(
    n.cookie("hichat_refresh=abc.def; Path=/api/auth; Expires=Wed, 17 Dec 2026 11:25:57 GMT; HttpOnly; Secure; SameSite=Strict"),
    "hichat_refresh=<value>; Expires=<http-date>; HttpOnly; Path=/api/auth; SameSite=Strict; Secure",
  );
  assert.equal(n.cookie("hichat_refresh=; Max-Age=0; Path=/api/auth"), "hichat_refresh=; Max-Age=0; Path=/api/auth");
});

test("aliases replace run-specific literals before pattern rules", () => {
  const n = new Normalizer().alias("contract_alice", "<alice>");
  assert.equal(n.string("user contract_alice joined"), "user <alice> joined");
});
