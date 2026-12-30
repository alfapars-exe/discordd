/**
 * Turns an HTTP exchange into a stable record: values that legitimately differ
 * between runs (IDs, tokens, timestamps, cookie values) become placeholders, so a
 * recording from the Go server can be compared byte for byte with a later run of
 * Go or of the Rust server.
 *
 * Placeholders keep identity inside one record: the first UUID seen becomes
 * <uuid:1>, the same UUID later in the record is <uuid:1> again, a different one
 * <uuid:2>. So "the refresh returned the same user id as login" stays checkable
 * without pinning the value itself.
 */

const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const JWT = /\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b/g;
const ISO_TIME = /\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b/g;
const HTTP_DATE = /\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), \d{2} [A-Z][a-z]{2} \d{4} \d{2}:\d{2}:\d{2} GMT\b/g;
const LONG_HEX = /\b[0-9a-f]{32,}\b/gi;
const LONG_TOKEN = /\b[A-Za-z0-9_-]{40,}\b/g;

/** Keys whose numeric values are times or run-dependent counters, not contract. */
const VOLATILE_NUMBER_KEYS = /^(?:exp|iat|nbf|expires_in|expires_at|issued_at|uptime(?:_seconds)?|.*seconds(?:_ago)?|.*_at|.*_ms|timestamp|ts|goroutines|heap.*|alloc.*|sys_bytes|num_gc|pid)$/i;
/** Keys whose string values are build or host identity, not contract. */
const VOLATILE_STRING_KEYS = /^(?:version|commit|build(?:_time|_date)?|go_version|runtime|hostname|instance(?:_id)?|request_id|trace_id)$/i;

/** Code-unit order (the default sort order), written out so it is explicit. */
const byCodeUnit = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

export class Normalizer {
  constructor() {
    this.maps = new Map();
    this.literals = [];
  }

  /** Replace a known run-specific literal (a generated username, say) everywhere. */
  alias(value, placeholder) {
    if (value) this.literals.push([String(value), placeholder]);
    return this;
  }

  token(kind, value) {
    if (!this.maps.has(kind)) this.maps.set(kind, new Map());
    const seen = this.maps.get(kind);
    if (!seen.has(value)) seen.set(value, `<${kind}:${seen.size + 1}>`);
    return seen.get(value);
  }

  string(input) {
    let s = String(input);
    for (const [literal, placeholder] of this.literals) s = s.split(literal).join(placeholder);
    return s
      // Two tokens minted in the same second are byte-identical, so identity
      // between JWTs depends on timing; record only that a token is there.
      .replace(JWT, "<jwt>")
      .replace(UUID, (m) => this.token("uuid", m.toLowerCase()))
      .replace(ISO_TIME, "<time>")
      .replace(HTTP_DATE, "<http-date>")
      .replace(LONG_HEX, (m) => this.token("hex", m.toLowerCase()))
      .replace(LONG_TOKEN, (m) => this.token("token", m));
  }

  value(input, key = "") {
    if (input === null || typeof input === "boolean") return input;
    if (typeof input === "number") return VOLATILE_NUMBER_KEYS.test(key) ? "<number>" : input;
    if (typeof input === "string") {
      if (VOLATILE_STRING_KEYS.test(key)) return "<build>";
      // Snowflake-style numeric IDs travel as strings (dm_sequence and friends).
      // IDs: 16-hex entity IDs and snowflake-style numbers (dm_sequence and friends).
      if (/(?:^|_)ids?$/i.test(key) && (/^[0-9a-f]{16}$/.test(input) || /^\d{6,}$/.test(input))) return this.token("id", input);
      return this.string(input);
    }
    if (Array.isArray(input)) return input.map((item) => this.value(item, key));
    if (typeof input === "object") {
      const out = {};
      for (const k of Object.keys(input).sort(byCodeUnit)) out[k] = this.value(input[k], k);
      return out;
    }
    return input;
  }

  /** Set-Cookie: keep name and attributes, drop the value and absolute expiry. */
  cookie(line) {
    const [pair, ...attrs] = line.split(";").map((part) => part.trim());
    const name = pair.slice(0, pair.indexOf("="));
    const value = pair.slice(pair.indexOf("=") + 1);
    const kept = attrs
      .map((attr) => (/^expires=/i.test(attr) ? "Expires=<http-date>" : attr))
      .sort((a, b) => a.toLowerCase().localeCompare(b.toLowerCase()));
    return [`${name}=${value ? "<value>" : ""}`, ...kept].join("; ");
  }
}

/** Response headers that are part of the contract. Date, Server and lengths are not. */
export const CONTRACT_HEADERS = [
  "allow",
  "cache-control",
  "content-type",
  "location",
  "retry-after",
  "www-authenticate",
  "x-content-type-options",
  "x-frame-options",
  "referrer-policy",
  "access-control-allow-origin",
  "access-control-allow-credentials",
  "access-control-allow-headers",
  "access-control-allow-methods",
  "access-control-expose-headers",
  "access-control-max-age",
  "vary",
  "content-security-policy",
  "permissions-policy",
  "strict-transport-security",
  "cross-origin-opener-policy",
  "x-request-id",
];

/** Reads a fetch Response into a normalized record. */
export async function recordResponse(response, normalizer) {
  const headers = {};
  for (const name of CONTRACT_HEADERS) {
    const value = response.headers.get(name);
    if (value !== null) headers[name] = normalizer.string(value);
  }
  const cookies = (response.headers.getSetCookie?.() ?? []).map((line) => normalizer.cookie(line)).sort();
  const text = await response.text();
  let body;
  const type = response.headers.get("content-type") ?? "";
  if (type.includes("json")) {
    try {
      body = { json: normalizer.value(JSON.parse(text)) };
    } catch {
      body = { invalidJson: normalizer.string(text) };
    }
  } else if (text.length === 0) {
    body = { empty: true };
  } else if (type.startsWith("text/html")) {
    // Pages are compared by shape: whether the app shell is served, not its bytes.
    body = { html: { length: text.length > 0, appShell: /<div id="root"/.test(text), title: (text.match(/<title>([^<]*)<\/title>/i) ?? [])[1] ?? null } };
  } else {
    body = { text: normalizer.string(text).slice(0, 2000) };
  }
  return { status: response.status, headers, ...(cookies.length ? { cookies } : {}), body };
}
