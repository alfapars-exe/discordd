// Request bodies nested as deep as encoding/json follows (10000 open
// containers) and deeper, sent without a session to POST /api/auth/login:
// the server answers each as Go does and is still there afterwards. Run once
// per server and diff.
// Usage: node contract/parity/json-depth.mjs <server-exe> <port>
// Needs HICHAT_E2E_POSTGRES_DSN and HICHAT_E2E_PG_CONTAINER (harness.mjs).
import { open } from "./harness.mjs";

const [exe, port] = process.argv.slice(2);
const h = await open(exe, port);
const out = {};
try {
  await h.register(["alice"]);
  // An address of its own for every request: the login limiter counts them.
  let n = 0;
  const send = async (body) => {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/api/auth/login`, { method: "POST", headers: { "content-type": "application/json", "X-Forwarded-For": `198.51.100.${++n}` }, body });
      return [r.status, (await r.json()).error ?? null];
    } catch (e) { return ["no answer", String(e.cause?.code ?? e.message)]; }
  };
  const shapes = { arrays: ["[", "", "]"], objects: ['{"a":', "1", "}"], mixed: ['[{"a":', "1", "}]"] };
  for (const [name, [open_, inner, end]] of Object.entries(shapes)) {
    const per = name === "mixed" ? 2 : 1;
    // The request object is one container itself.
    for (const depth of [101, 3001, 6001, 9999, 10000, 10001, 20001, 100001]) {
      const n = Math.floor((depth - 1) / per);
      out[`${name} ${depth}`] = await send(`{"zz":${open_.repeat(n)}${inner}${end.repeat(n)}}`);
    }
  }
  out["unclosed 100001"] = await send(`{"zz":${"[".repeat(100000)}`);
  out.after = await send(`{"username":"nobody"}`);
} catch (e) {
  out.error = String(e.stack || e);
}
h.done(out);
