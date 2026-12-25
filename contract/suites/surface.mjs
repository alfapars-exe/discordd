/**
 * Route surface: what the router itself promises, before any handler logic.
 *
 * - every route in server/testdata/routes.golden answers an unauthenticated request
 *   (path parameters filled with an ID that does not exist);
 * - one unregistered method per path: the 405 status, Allow header and body;
 * - unknown paths, trailing slashes, doubled slashes and case: 404 / redirect rules;
 * - health, ready and version, and the web-app fallback for client routes.
 *
 * No account exists during this suite, so it never depends on data.
 */
import { readFileSync } from "node:fs";
import { exchange } from "../lib/client.mjs";

const PLACEHOLDER_ID = "00000000-0000-4000-8000-000000000000";
const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];

export function goldenRoutes(goldenPath) {
  return readFileSync(goldenPath, "utf8").split(/\r?\n/).map((line) => line.trim()).filter(Boolean).map((line) => {
    const [method, pattern] = line.split(/\s+/);
    return { method, pattern };
  });
}

// Every parameter in routes.golden is a whole path segment: "{id}" or "{path...}".
const fill = (pattern) => pattern.split("/").map((segment) => {
  if (!segment.startsWith("{") || !segment.endsWith("}")) return segment;
  return segment.endsWith("...}") ? "missing/file.bin" : PLACEHOLDER_ID;
}).join("/");

export function surfaceProbes(goldenPath) {
  const routes = goldenRoutes(goldenPath);
  const probes = [];
  for (const { method, pattern } of routes) {
    probes.push({ name: `route ${method} ${pattern}`, method, path: fill(pattern) });
  }
  const byPath = new Map();
  for (const { method, pattern } of routes) {
    if (!byPath.has(pattern)) byPath.set(pattern, new Set());
    byPath.get(pattern).add(method);
  }
  for (const [pattern, methods] of byPath) {
    const wrong = METHODS.find((m) => !methods.has(m) && !(m === "GET" && methods.has("HEAD")));
    if (wrong) probes.push({ name: `wrong-method ${wrong} ${pattern}`, method: wrong, path: fill(pattern) });
  }
  probes.push(
    { name: "unknown api path", method: "GET", path: "/api/contract-does-not-exist" },
    { name: "unknown api path POST", method: "POST", path: "/api/contract-does-not-exist" },
    { name: "trailing slash on route", method: "GET", path: "/api/health/" },
    { name: "trailing slash on auth", method: "POST", path: "/api/auth/login/" },
    { name: "doubled slash", method: "GET", path: "/api//health" },
    { name: "dot segment", method: "GET", path: "/api/auth/../health" },
    { name: "upper-case path", method: "GET", path: "/API/HEALTH" },
    { name: "HEAD on GET route", method: "HEAD", path: "/api/health" },
    { name: "OPTIONS without origin", method: "OPTIONS", path: "/api/auth/login" },
    { name: "CORS preflight foreign origin", method: "OPTIONS", path: "/api/auth/login", headers: { Origin: "https://contract.invalid", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type,x-hichat-client" } },
    { name: "CORS preflight allowed origin", method: "OPTIONS", path: "/api/auth/login", headers: { Origin: "app://hichat", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type,x-hichat-client" } },
    { name: "CORS preflight disallowed header", method: "OPTIONS", path: "/api/auth/login", headers: { Origin: "app://hichat", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "x-forbidden" } },
    { name: "CORS actual request allowed origin", method: "GET", path: "/api/health", headers: { Origin: "app://hichat" } },
    { name: "CORS actual request foreign origin", method: "GET", path: "/api/health", headers: { Origin: "https://contract.invalid" } },
    { name: "request id echoed when safe", method: "GET", path: "/api/contract-does-not-exist", headers: { "X-Request-Id": "contract-req.1:a_b" } },
    { name: "request id replaced when unsafe", method: "GET", path: "/api/contract-does-not-exist", headers: { "X-Request-Id": "bad id!" } },
    { name: "health", method: "GET", path: "/api/health" },
    { name: "ready", method: "GET", path: "/api/ready" },
    { name: "version", method: "GET", path: "/api/version" },
    { name: "web app root", method: "GET", path: "/" },
    { name: "web app client route", method: "GET", path: "/channels/@me/friends" },
    { name: "missing static asset", method: "GET", path: "/assets/contract-missing.js" },
  );
  return probes;
}

export async function runSurface(base, goldenPath) {
  const results = {};
  for (const probe of surfaceProbes(goldenPath)) {
    const { record } = await exchange(base, { method: probe.method, path: probe.path, headers: probe.headers });
    results[probe.name] = { request: `${probe.method} ${probe.path}`, ...record };
  }
  return results;
}
