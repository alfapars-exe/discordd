/**
 * Account and session contract on a fresh database: registration rules, login,
 * the current-user endpoint, refresh-token rotation and its CSRF gate, logout.
 *
 * Steps run in order and share one Normalizer, so placeholders keep identity
 * across the whole flow (the user id from register is <uuid:1> everywhere).
 */
import { Normalizer } from "../lib/normalize.mjs";
import { cookieHeader, exchange } from "../lib/client.mjs";

const PASSWORD = "Contract-Passw0rd!x";
const CLIENT = { "X-HiChat-Client": "contract" };

export async function runAuth(base) {
  const n = new Normalizer().alias("contract_alice", "<alice>").alias("contract_bob", "<bob>");
  const results = {};
  // Each step comes from its own loopback address (127.0.0.10 upwards), so per-IP
  // limits never leak between steps; the rate-limit scenarios below share one.
  let next = 10;
  const step = async (name, request) => {
    const out = await exchange(base, { from: request.from ?? `127.0.0.${next++}`, ...request, normalizer: n });
    results[name] = { request: `${request.method ?? "GET"} ${request.path}`, ...out.record };
    return out;
  };
  const bearer = (token) => ({ Authorization: `Bearer ${token}` });

  await step("register: missing body", { method: "POST", path: "/api/auth/register", body: "", headers: { "Content-Type": "application/json" } });
  await step("register: invalid json", { method: "POST", path: "/api/auth/register", body: "{", headers: { "Content-Type": "application/json" } });
  await step("register: short username", { method: "POST", path: "/api/auth/register", json: { username: "ab", password: PASSWORD } });
  await step("register: bad characters", { method: "POST", path: "/api/auth/register", json: { username: "bad name!", password: PASSWORD } });
  await step("register: weak password", { method: "POST", path: "/api/auth/register", json: { username: "contract_weak", password: "short" } });
  const alice = await step("register: alice", { method: "POST", path: "/api/auth/register", headers: CLIENT, json: { username: "contract_alice", password: PASSWORD, display_name: "Alice", email: "alice@contract.test" } });
  await step("register: missing email", { method: "POST", path: "/api/auth/register", json: { username: "contract_carol", password: PASSWORD } });
  await step("register: duplicate username", { method: "POST", path: "/api/auth/register", json: { username: "contract_alice", password: PASSWORD, email: "alice2@contract.test" } });
  await step("register: duplicate username, other case", { method: "POST", path: "/api/auth/register", json: { username: "Contract_Alice", password: PASSWORD, email: "alice3@contract.test" } });
  await step("register: duplicate email", { method: "POST", path: "/api/auth/register", json: { username: "contract_dave", password: PASSWORD, email: "alice@contract.test" } });
  await step("register: bob", { method: "POST", path: "/api/auth/register", json: { username: "contract_bob", password: PASSWORD, email: "bob@contract.test" } });

  await step("login: missing username", { method: "POST", path: "/api/auth/login", json: { password: PASSWORD } });
  await step("login: wrong password", { method: "POST", path: "/api/auth/login", json: { username: "contract_alice", password: "Wrong-Passw0rd!x" } });
  await step("login: unknown user", { method: "POST", path: "/api/auth/login", json: { username: "contract_nobody", password: PASSWORD } });
  const login = await step("login: alice with client header", { method: "POST", path: "/api/auth/login", headers: CLIENT, json: { username: "contract_alice", password: PASSWORD } });
  const access = login.data?.data?.access_token ?? alice.data?.data?.access_token;
  const refreshBody = login.data?.data?.refresh_token;

  await step("me: no token", { path: "/api/users/me" });
  await step("me: malformed token", { path: "/api/users/me", headers: bearer("not-a-jwt") });
  await step("me: tampered token", { path: "/api/users/me", headers: bearer(`${access}x`) });
  await step("me: alice", { path: "/api/users/me", headers: bearer(access) });

  const cookie = cookieHeader(login.cookies);
  await step("refresh: cookie without client header", { method: "POST", path: "/api/auth/refresh", headers: { Cookie: cookie }, json: {} });
  const rotated = await step("refresh: cookie with client header", { method: "POST", path: "/api/auth/refresh", headers: { ...CLIENT, Cookie: cookie }, json: {} });
  await step("refresh: reuse rotated cookie", { method: "POST", path: "/api/auth/refresh", headers: { ...CLIENT, Cookie: cookie }, json: {} });
  if (refreshBody) await step("refresh: body token (already rotated)", { method: "POST", path: "/api/auth/refresh", json: { refresh_token: refreshBody } });
  await step("refresh: nothing", { method: "POST", path: "/api/auth/refresh", json: {} });

  const nextAccess = rotated.data?.data?.access_token ?? access;
  const nextCookie = rotated.cookies.length ? cookieHeader(rotated.cookies) : cookie;
  await step("me: after refresh", { path: "/api/users/me", headers: bearer(nextAccess) });
  await step("logout: cookie with client header", { method: "POST", path: "/api/auth/logout", headers: { ...CLIENT, Cookie: nextCookie, ...bearer(nextAccess) }, json: {} });
  await step("refresh: after logout", { method: "POST", path: "/api/auth/refresh", headers: { ...CLIENT, Cookie: nextCookie }, json: {} });

  const bobLogin = await step("login: bob", { method: "POST", path: "/api/auth/login", headers: CLIENT, json: { username: "contract_bob", password: PASSWORD } });
  const bobAccess = bobLogin.data?.data?.access_token;
  await step("logout-all: no token", { method: "POST", path: "/api/auth/logout-all", json: {} });
  const bobHeaders = { ...CLIENT, ...bearer(bobAccess), Cookie: cookieHeader(bobLogin.cookies) };
  await step("logout-all: without expected account", { method: "POST", path: "/api/auth/logout-all", headers: bobHeaders, json: {} });
  await step("logout-all: wrong expected account", { method: "POST", path: "/api/auth/logout-all", headers: bobHeaders, json: { expected_user_id: alice.data?.data?.user?.id } });
  await step("logout-all: bob", { method: "POST", path: "/api/auth/logout-all", headers: bobHeaders, json: { expected_user_id: bobLogin.data?.data?.user?.id } });
  await step("me: bob after logout-all", { path: "/api/users/me", headers: bearer(bobAccess) });

  // Rate limits are contract too: 3 registrations per 10 minutes and 5 logins per
  // 2 minutes per address (server/init_rate_limiters.go).
  for (let i = 1; i <= 4; i += 1) {
    await step(`rate limit: registration ${i} from one address`, { from: "127.0.0.200", method: "POST", path: "/api/auth/register", json: { username: `ab${i}`, password: PASSWORD } });
  }
  for (let i = 1; i <= 6; i += 1) {
    await step(`rate limit: failed login ${i} from one address`, { from: "127.0.0.201", method: "POST", path: "/api/auth/login", json: { username: "contract_bob", password: "Wrong-Passw0rd!x" } });
  }
  await step("rate limit: correct login after the limit", { from: "127.0.0.201", method: "POST", path: "/api/auth/login", json: { username: "contract_bob", password: PASSWORD } });
  return results;
}
