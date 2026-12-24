import http from "node:http";
import { Normalizer, recordResponse } from "./normalize.mjs";

/**
 * One HTTP exchange against the server under test, returned as a normalized record.
 *
 * `from` picks the loopback source address (127.0.0.x). The server keys its per-IP
 * rate limits on the TCP peer, so separate scenarios use separate addresses and
 * never spend each other's budget; a scenario that tests a limit shares one.
 */
export function exchange(base, { method = "GET", path, headers = {}, body, json, from = "127.0.0.2", normalizer = new Normalizer() }) {
  const url = new URL(base);
  // Send the path exactly as written: URL parsing would resolve "..", and the
  // server's handling of such paths is part of the contract.
  const rawPath = path;
  const sendHeaders = { ...headers };
  let payload = body;
  if (json !== undefined) {
    payload = JSON.stringify(json);
    sendHeaders["Content-Type"] ??= "application/json";
  }
  if (payload !== undefined) sendHeaders["Content-Length"] = Buffer.byteLength(payload);
  return new Promise((resolve, reject) => {
    const request = http.request({
      host: url.hostname, port: url.port, path: rawPath, method,
      headers: sendHeaders, localAddress: from, timeout: 15000,
    }, (res) => {
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      res.on("end", async () => {
        try {
          const text = Buffer.concat(chunks).toString("utf8");
          const responseHeaders = new Headers();
          for (let i = 0; i < res.rawHeaders.length; i += 2) responseHeaders.append(res.rawHeaders[i], res.rawHeaders[i + 1]);
          const noBody = method === "HEAD" || res.statusCode === 204 || res.statusCode === 304;
          const response = new Response(noBody ? null : text, { status: res.statusCode, headers: responseHeaders });
          const cookies = responseHeaders.getSetCookie();
          const record = await recordResponse(response, normalizer);
          let data = null;
          try { data = JSON.parse(text); } catch { /* not JSON */ }
          resolve({ record, data, cookies, normalizer });
        } catch (error) {
          reject(error);
        }
      });
    });
    request.on("timeout", () => request.destroy(new Error(`timeout ${method} ${path}`)));
    request.on("error", reject);
    if (payload !== undefined) request.write(payload);
    request.end();
  });
}

/** "name=value" pairs from Set-Cookie lines, for sending a cookie back. */
export function cookieHeader(setCookies) {
  return setCookies.map((line) => line.split(";")[0]).join("; ");
}
