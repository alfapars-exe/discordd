#!/usr/bin/env node
/**
 * Writes crates/server/tests/klipy_scenarios.json: what a fake Klipy answers,
 * request by request, for the GIF proxy (handlers/gif.go). The same file
 * drives Go (tools/klipy_golden_test.go, which records what the Go handlers
 * answer and what they send upstream) and Rust (uploads/klipy.rs tests,
 * which must match that record).
 *
 *   node crates/server/tools/klipy-scenarios.mjs
 *
 * A scenario is { name, key, calls, replies, varies? }:
 *   calls    the HiChat requests, in order: { route: "trending"|"search", query }
 *   replies  what the fake writes for each upstream request it receives, in
 *            order over all connections: { parts, after }
 *            parts  { t: text } | { b64: bytes } | { rep: text, n: count } |
 *                   { pause: ms } (what comes before it is written, then
 *                   the fake waits)
 *            after  "keep" (read the next request), "close", "stall" (hold
 *                   the connection and write nothing more)
 *            late   parts written right after the reply in a write of their
 *                   own (a TLS record of their own), before `after` applies
 * A request with no reply left gets its connection closed.
 *   varies   true where Go itself does not always dial the same number of
 *            connections (see "the drain and the dial" below): only the
 *            answers, the requests and the log lines are compared
 */
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "..", "tests", "klipy_scenarios.json");

const scenarios = [];
const add = (name, calls, replies, key = "KEY") => scenarios.push({ name, key, calls: Array.isArray(calls) ? calls : [calls], replies });
// Go's transport drains an unread body beside the client, which is already
// looking for a connection for its next request: recorded several times,
// Go dialled a second connection in some runs and not in others.
const varies = (name) => { scenarios.find((s) => s.name === name).varies = true; };
const trending = (query = "") => ({ route: "trending", query });
const search = (query = "q=cat") => ({ route: "search", query });

const len = (s) => Buffer.byteLength(s);
// A 200 with Content-Length.
const ok = (body, headers = [], after = "keep") => ({
  parts: [{ t: `HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n${headers.map((h) => `${h}\r\n`).join("")}Content-Length: ${len(body)}\r\n\r\n` }, { t: body }],
  after,
});
const raw = (text, after = "close") => ({ parts: [{ t: text }], after });
const status = (line, body = "", headers = [], after = "keep") =>
  ({ parts: [{ t: `HTTP/1.1 ${line}\r\n${headers.map((h) => `${h}\r\n`).join("")}Content-Length: ${len(body)}\r\n\r\n${body}` }], after });
const redirect = (code, location, after = "keep") => status(`${code} Redirect`, "", location === null ? [] : [`Location: ${location}`], after);

const media = (url, width = 0, height = 0) => ({ url, width, height, size: 1 });
const item = (id, title, file) => ({ id, slug: `s${id}`, title, file });
const page = (items, hasNext = false) => JSON.stringify({ result: true, data: { data: items, has_next: hasNext } });
const full = item(7, "Seven", {
  hd: { gif: media("https://cdn/hd.gif", 800, 600), webp: media("https://cdn/hd.webp"), mp4: media("https://cdn/hd.mp4") },
  md: { gif: media("https://cdn/md.gif", 400, 300), webp: media("https://cdn/md.webp") },
  sm: { gif: media("https://cdn/sm.gif", 200, 150) },
  xs: { gif: media("https://cdn/xs.gif", 100, 75) },
});
const one = page([full]);

// ---- the request Go builds: paging rules, escaping, the key in the path
add("trending defaults", trending(), [ok(one)]);
for (const q of ["per_page=0", "per_page=1", "per_page=50", "per_page=51", "per_page=abc", "per_page=%2B5", "per_page=-3", "per_page=",
  "per_page=99999999999999999999", "per_page=7&per_page=9", "per_page=+7", "per_page=7.0", "page=0", "page=100", "page=101", "page=-1",
  "page=2&per_page=10", "PER_PAGE=5", "per_page=5;page=3", "page=3&q=ignored&customer_id=evil"]) {
  add(`trending ${q}`, trending(q), [ok(one)]);
}
for (const q of ["q=cat", "q=cat&per_page=3", "q=cat&per_page=8", "q=cat&per_page=50", "q=cat&per_page=51", "q=cat&page=101",
  "q=funny+cats%26x%3D1%23frag+%C3%BC%2F%2B%3F", "q=%ff%fe", "q=a&q=b", "q=%20", "q=a%00b", "q=%E2%80%A8~_.-*'()!"]) {
  add(`search ${q}`, search(q), [ok(one)]);
}
// No upstream request at all.
add("search no q", search(""), []);
add("search empty q", search("q=&per_page=5"), []);
add("search q only in a pair with a semicolon", search("q=a;b"), []);
// The key is written into the path as it is.
for (const key of ["my key", "a/b", "a?b=c", "a#b", "a%2Fb", "a%zz", "k\u00fc", "a\u007fb", "a\nb", "..", "a b%20c", "a%", "k:1@x", "[k]", "a\\b"]) {
  add(`key ${JSON.stringify(key)}`, trending(), [ok(one)], key);
}

// ---- response mapping
const mapping = {
  "no md": item(1, "t", { sm: { gif: media("sm", 5, 6) }, hd: { gif: media("hd", 7, 8) }, xs: { gif: media("xs") } }),
  "only hd": item(2, "t", { hd: { gif: media("hd", 7, 8) } }),
  "no gif anywhere": item(3, "t", { md: { webp: media("w"), mp4: media("m") } }),
  "empty md url": item(4, "t", { md: { gif: media("", 9, 9) }, sm: { gif: media("sm") } }),
  "no xs": item(5, "t", { md: { gif: media("md", 1, 2) }, sm: { gif: media("sm") } }),
  "no xs no sm": item(6, "t", { md: { gif: media("md", 1, 2) } }),
  "empty xs url": item(8, "t", { md: { gif: media("md", 1, 2) }, xs: { gif: media("") } }),
  "no file": { id: 9, title: "t" },
  "null file": { id: 9, title: "t", file: null },
  "null gif": item(10, "t", { md: { gif: null }, hd: { gif: media("hd") } }),
  "html title": item(11, "<b>&\"'\u2028\u00fc\ud83d\ude00</b>", { md: { gif: media("https://x/?a=1&b=<2>", 1, 2) } }),
  "null title": item(12, null, { md: { gif: media("md") } }),
  "no title no id": { file: { md: { gif: { url: "md" } } } },
  "negative id": item(-5, "t", { md: { gif: media("md", -1, -2) } }),
  "big id": item(9007199254740993, "t", { md: { gif: media("md") } }),
  "extra fields": { id: 13, title: "t", extra: [1, { a: null }], file: { md: { gif: { url: "md", width: 3, height: 4, other: "x" }, jpg: 1 }, xl: {} } },
};
for (const [name, it] of Object.entries(mapping)) add(`map ${name}`, trending(), [ok(page([it]))]);
add("map several", trending(), [ok(page([full, mapping["no md"], mapping["no gif anywhere"], mapping["only hd"]], true))]);
add("map search several", search(), [ok(page([full, mapping["no xs"]], true))]);
const bodies = {
  "empty list": `{"result":true,"data":{"data":[],"has_next":false}}`,
  "null list": `{"result":true,"data":{"data":null,"has_next":true}}`,
  "no data": `{"result":true}`,
  "null data": `{"result":true,"data":null}`,
  "has_next only": `{"result":true,"data":{"has_next":true}}`,
  "result false": `{"result":false,"data":{"data":[${JSON.stringify(full)}]}}`,
  "result missing": `{"data":{"data":[${JSON.stringify(full)}]}}`,
  "result null": `{"result":null,"data":{"data":[${JSON.stringify(full)}]}}`,
  "result string": `{"result":"true","data":{"data":[]}}`,
  "result number": `{"result":1,"data":{"data":[]}}`,
  "id string": `{"result":true,"data":{"data":[{"id":"12","file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id float": `{"result":true,"data":{"data":[{"id":1.5,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id exponent": `{"result":true,"data":{"data":[{"id":1e3,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id zero fraction": `{"result":true,"data":{"data":[{"id":1.0,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id too big": `{"result":true,"data":{"data":[{"id":9223372036854775808,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id max": `{"result":true,"data":{"data":[{"id":9223372036854775807,"file":{"md":{"gif":{"url":"md"}}}},{"id":-9223372036854775808,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id null": `{"result":true,"data":{"data":[{"id":null,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "id minus zero": `{"result":true,"data":{"data":[{"id":-0,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "width float": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":"md","width":1.5}}}}]}}`,
  "width string": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":"md","width":"3"}}}}]}}`,
  "size string": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":"md","size":"3"}}}}]}}`,
  "unused field of the wrong type": `{"result":true,"data":{"data":[{"id":1,"slug":5,"file":{"md":{"gif":{"url":"md"},"webp":7}}}]}}`,
  "title number": `{"result":true,"data":{"data":[{"id":1,"title":5,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "url number": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":5}}}}]}}`,
  "gif string": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":"x"}}}]}}`,
  "file array": `{"result":true,"data":{"data":[{"id":1,"file":[]}]}}`,
  "data list object": `{"result":true,"data":{"data":{}}}`,
  "data array": `{"result":true,"data":[]}`,
  "item null": `{"result":true,"data":{"data":[null,{"id":1,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "item number": `{"result":true,"data":{"data":[1]}}`,
  "has_next string": `{"result":true,"data":{"data":[],"has_next":"yes"}}`,
  "has_next null": `{"result":true,"data":{"data":[],"has_next":null}}`,
  "type error then result false": `{"data":{"data":[{"id":"x"}]},"result":false}`,
  "key case": `{"RESULT":true,"Data":{"DATA":[{"ID":3,"Title":"T","FILE":{"Md":{"GIF":{"URL":"md","WIDTH":4,"Height":5}},"XS":{"gif":{"Url":"xs"}}}}],"HAS_NEXT":true}}`,
  "duplicate keys": `{"result":false,"result":true,"data":{"has_next":true,"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"one","width":1,"height":1}}}},{"id":2,"title":"b","file":{"md":{"gif":{"url":"two"}}}}]},"data":{"data":[{"title":"c","file":{"md":{"gif":{"width":9}}}}]}}`,
  "duplicate file": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":"one","width":1,"height":2}},"sm":{"gif":{"url":"sm"}}},"file":{"md":{"gif":{"height":7}},"sm":{"gif":null}}}]}}`,
  "duplicate id null": `{"result":true,"data":{"data":[{"id":4,"id":null,"title":"x","title":null,"file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "duplicate list shrinks": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}},{"id":2,"title":"b","file":{"md":{"gif":{"url":"u2"}}}}],"data":[{"id":5}]}}`,
  "duplicate list grows": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}}],"data":[{"id":5},{"title":"n","file":{"md":{"gif":{"url":"u3"}}}}]}}`,
  "duplicate list null": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}}],"data":null,"data":[{"id":5}]}}`,
  "duplicate data null": `{"result":true,"data":{"has_next":true,"data":[{"id":1,"file":{"md":{"gif":{"url":"u1"}}}}]},"data":null}`,
  "duplicate list shrinks then grows": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}},{"id":2,"title":"b","file":{"md":{"gif":{"url":"u2","width":2}}}},{"id":3,"title":"c","file":{"md":{"gif":{"url":"u3"}}}}],"data":[{"id":5}],"data":[{},{"title":"z"},{},{"file":{"md":{"gif":{"url":"u4"}}}}]}}`,
  "duplicate list emptied then grows": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}},{"id":2,"title":"b","file":{"md":{"gif":{"url":"u2"}}}}],"data":[],"data":[{"title":"y","file":{"md":{"gif":{"url":"u9"}}}},{"title":"z"}]}}`,
  "duplicate list after a null item": `{"result":true,"data":{"data":[{"id":1,"title":"a","file":{"md":{"gif":{"url":"u1"}}}}],"data":[null]}}`,
  "duplicate gif after null": `{"result":true,"data":{"data":[{"id":1,"file":{"md":{"gif":{"url":"u1","width":3},"gif":null,"gif":{"height":4}},"sm":{"gif":{"url":"sm"}}}}]}}`,
  "trailing text": `{"result":true,"data":{"data":[${JSON.stringify(full)}]}} trailing garbage {`,
  "two values": `{"result":true,"data":{"data":[]}}{"result":false}`,
  "leading space": ` \r\n\t{"result":true,"data":{"data":[]}}`,
  "bom": `\ufeff{"result":true,"data":{"data":[]}}`,
  "top null": `null`,
  "top array": `[]`,
  "top number": `12`,
  "top string": `"x"`,
  "top true": `true`,
  "empty body": ``,
  "only space": `  \n`,
  "html body": `<html>busy</html>`,
  "cut json": `{"result":true,"data":{"data":[`,
  "syntax error late": `{"result":true,"data":{"data":[]},}`,
  "bad escape": `{"result":true,"data":{"data":[{"id":1,"title":"a\\qb","file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "surrogates": `{"result":true,"data":{"data":[{"id":1,"title":"\\ud83d\\ude00 \\ud800 \\udc00x \\u0000","file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "control char in string": `{"result":true,"data":{"data":[{"id":1,"title":"a\tb","file":{"md":{"gif":{"url":"md"}}}}]}}`,
  "deep nesting in an unused field": `{"result":true,"x":${"[".repeat(200)}${"]".repeat(200)},"data":{"data":[]}}`,
};
for (const [name, body] of Object.entries(bodies)) add(`body ${name}`, trending(), [ok(body)]);
// Invalid UTF-8 in a title.
add("body invalid utf8", trending(), [{
  parts: [{ t: "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n" }, { t: `{"result":true,"data":{"data":[{"id":1,"title":"a` }, { b64: Buffer.from([0xff, 0xc3, 0x28, 0xe2, 0x82]).toString("base64") },
    { t: `b","file":{"md":{"gif":{"url":"md"}}}}]}}` }], after: "close",
}]);

// ---- the 1 MiB read limit
const pad = (n) => ({ rep: " ", n });
const sized = (bodyParts, after = "close") => ({ parts: [{ t: "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n" }, ...bodyParts], after });
const small = `{"result":true,"data":{"data":[],"has_next":true}}`;
add("limit value ends at 1 MiB", trending(), [sized([pad((1 << 20) - len(small)), { t: small }])]);
add("limit value ends one past 1 MiB", trending(), [sized([pad((1 << 20) - len(small) + 1), { t: small }])]);
add("limit value then 2 MiB of text", trending(), [sized([{ t: small }, { rep: "x", n: 2 << 20 }])]);
add("limit long title", trending(), [sized([{ t: `{"result":true,"data":{"data":[{"id":1,"title":"` }, { rep: "a", n: 1 << 20 }, { t: `","file":{"md":{"gif":{"url":"md"}}}}]}}` }])]);

// ---- status codes
for (const line of ["201 Created", "202 Accepted", "204 No Content", "206 Partial Content", "300 Multiple Choices", "304 Not Modified", "400 Bad Request",
  "401 Unauthorized", "403 Forbidden", "404 Not Found", "429 Too Many Requests", "500 Internal Server Error", "502 Bad Gateway", "503 Service Unavailable"]) {
  const bodyless = line.startsWith("204") || line.startsWith("304");
  add(`status ${line}`, trending(), [bodyless ? raw(`HTTP/1.1 ${line}\r\n\r\n`, "keep") : status(line, one)]);
}
add("status 200 with another reason", trending(), [raw(`HTTP/1.1 200 Fine By Me\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("status 200 without a reason", trending(), [raw(`HTTP/1.1 200\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("status http 1.0", trending(), [raw(`HTTP/1.0 200 OK\r\n\r\n${one}`)]);
add("status 100 then 200", trending(), [raw(`HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("status 103 then 200", trending(), [raw(`HTTP/1.1 103 Early Hints\r\nLink: </x>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("status 101", trending(), [raw(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: x\r\nConnection: Upgrade\r\n\r\n${one}`)]);
add("status line garbage", trending(), [raw(`HELLO\r\n\r\n`)]);
add("status line http 2", trending(), [raw(`HTTP/2 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("status not a number", trending(), [raw(`HTTP/1.1 2x0 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("status bare lf lines", trending(), [raw(`HTTP/1.1 200 OK\nContent-Length: ${len(one)}\n\n${one}`)]);
add("header without colon", trending(), [raw(`HTTP/1.1 200 OK\r\nBroken header\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("header continuation line", trending(), [raw(`HTTP/1.1 200 OK\r\nX-A: 1\r\n more\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);

// ---- body framing
const chunked = (body, sizes) => {
  let s = "", i = 0;
  const b = Buffer.from(body);
  for (const n of sizes) { const c = b.subarray(i, i + n); if (!c.length) break; s += `${c.length.toString(16)}\r\n${c.toString("latin1")}\r\n`; i += n; }
  if (i < b.length) { const c = b.subarray(i); s += `${c.length.toString(16)};ext=1\r\n${c.toString("latin1")}\r\n`; }
  return `${s}0\r\n\r\n`;
};
const asciiOne = page([item(7, "Seven", full.file)]);
add("framing chunked", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [5, 1, 100])}`, "keep")]);
add("framing chunked with trailer", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X-T\r\n\r\n${chunked(asciiOne, [50]).slice(0, -2)}X-T: 1\r\n\r\n`, "keep")]);
add("framing chunked and length", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [64])}`, "keep")]);
add("framing chunked cut", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n{"result":true,"d`)]);
add("framing chunked cut after the value", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [64]).slice(0, -5)}`)]);
add("framing bad chunk size", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n${asciiOne}\r\n0\r\n\r\n`)]);
add("framing until close", trending(), [raw(`HTTP/1.1 200 OK\r\n\r\n${one}`)]);
add("framing connection close with length", trending(), [raw(`HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("framing length short of the body", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n${one}`)]);
add("framing length past the body, value whole", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one) + 50}\r\n\r\n${one}`)]);
add("framing length past the body, value cut", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one.slice(0, 40)}`)]);
add("framing length zero", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n`, "keep")]);
add("framing length not a number", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n${one}`)]);
add("framing length negative", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n${one}`)]);
add("framing two equal lengths", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("framing two different lengths", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\nContent-Length: 5\r\n\r\n${one}`)]);
add("framing identity encoding", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: identity\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("framing gzip then chunked", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("framing chunk size with a bare lf", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${len(asciiOne).toString(16)}\n${asciiOne}\r\n0\r\n\r\n`)]);
add("framing chunk extension after a space", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${len(asciiOne).toString(16)} ;x=1\r\n${asciiOne}\r\n0\r\n\r\n`)]);
add("framing chunk size padded", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n000${len(asciiOne).toString(16).toUpperCase()} \t\r\n${asciiOne}\r\n0\r\n\r\n`, "keep")]);
add("framing chunk without its crlf", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{"resXX7\r\nult":1}\r\n0\r\n\r\n`)]);
add("framing chunked upper case", trending(), [raw(`HTTP/1.1 200 OK\r\ntransfer-encoding: CHUNKED\r\n\r\n${chunked(asciiOne, [64])}`, "keep")]);
add("framing chunked on http 1.0", trending(), [raw(`HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("framing two transfer encodings", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("framing empty length", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length:\r\n\r\n${one}`)]);
add("framing length with a plus", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: +${len(one)}\r\n\r\n${one}`)]);
add("framing length with spaces", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: \t ${len(one)} \r\n\r\n${one}`, "keep")]);
add("header name with a space", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length : 5\r\n\r\n${one}`)]);
add("header name with a bad byte", trending(), [raw(`HTTP/1.1 200 OK\r\nX(Y): 1\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("header value with a control byte", trending(), [raw(`HTTP/1.1 200 OK\r\nX-A: a\u0001b\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("header empty name", trending(), [raw(`HTTP/1.1 200 OK\r\n: x\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("header first line indented", trending(), [raw(`HTTP/1.1 200 OK\r\n X-A: 1\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("header lower case names", [trending(), trending("page=2")], [raw(`HTTP/1.1 200 OK\r\ncontent-length: ${len(one)}\r\nconnection: Keep-Alive, CLOSE\r\n\r\n${one}`), ok(one)]);
add("http 1.0 keep-alive", [trending(), trending("page=2")], [raw(`HTTP/1.0 200 OK\r\nContent-Length: ${len(one)}\r\nConnection: keep-alive\r\n\r\n${one}`, "keep"), ok(one)]);
add("http 1.0 with a length", [trending(), trending("page=2")], [raw(`HTTP/1.0 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep"), ok(one)]);
add("six 100s then 200", trending(), [raw(`${"HTTP/1.1 100 Continue\r\n\r\n".repeat(6)}HTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("status with a plus", trending(), [raw(`HTTP/1.1 +20 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("status http 2.0", trending(), [raw(`HTTP/2.0 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`)]);
add("status http 0.9", [trending(), trending("page=2")], [raw(`HTTP/0.9 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep"), ok(one)]);
add("status two spaces", trending(), [raw(`HTTP/1.1  200  OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}`, "keep")]);
add("junk after the answer", [trending(), trending("page=2")], [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one)}\r\n\r\n${one}JUNK`, "keep"), ok(one)]);
const gz = gzipSync(Buffer.from(one));
const gzParts = (headers, bytes, tail = "") => ({ parts: [{ t: `HTTP/1.1 200 OK\r\n${headers.map((h) => `${h}\r\n`).join("")}\r\n` }, { b64: bytes.toString("base64") }, { t: tail }] });
add("gzip with length", trending(), [{ ...gzParts(["Content-Encoding: gzip", `Content-Length: ${gz.length}`], gz), after: "keep" }]);
add("gzip upper case", trending(), [{ ...gzParts(["Content-Encoding: GZIP", `Content-Length: ${gz.length}`], gz), after: "keep" }]);
add("gzip until close", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gz), after: "close" }]);
add("gzip chunked", trending(), [{ parts: [{ t: "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n" }, { t: `${gz.length.toString(16)}\r\n` }, { b64: gz.toString("base64") }, { t: "\r\n0\r\n\r\n" }], after: "keep" }]);
add("gzip cut", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gz.subarray(0, gz.length - 12)), after: "close" }]);
add("gzip cut inside the trailer", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gz.subarray(0, gz.length - 3)), after: "close" }]);
add("gzip header but plain body", trending(), [{ ...gzParts(["Content-Encoding: gzip", `Content-Length: ${len(one)}`], Buffer.from(one)), after: "close" }]);
add("gzip two members", trending(), [{ ...gzParts(["Content-Encoding: gzip"], Buffer.concat([gzipSync(Buffer.from(one.slice(0, 30))), gzipSync(Buffer.from(one.slice(30)))])), after: "close" }]);
add("gzip empty body", trending(), [{ ...gzParts(["Content-Encoding: gzip", "Content-Length: 0"], Buffer.alloc(0)), after: "keep" }]);
add("gzip of a 3 MiB body", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gzipSync(Buffer.concat([Buffer.from(small), Buffer.alloc(3 << 20, 32)]))), after: "close" }]);
add("gzip of a long title", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gzipSync(Buffer.from(`{"result":true,"data":{"data":[{"id":1,"title":"${"a".repeat(1 << 20)}"}]}}`))), after: "close" }]);
add("gzip listed twice", trending(), [{ ...gzParts(["Content-Encoding: gzip, gzip", `Content-Length: ${gz.length}`], gz), after: "close" }]);
add("encoding deflate", trending(), [{ ...gzParts(["Content-Encoding: deflate", `Content-Length: ${gz.length}`], gz), after: "close" }]);
add("encoding x-gzip", trending(), [{ ...gzParts(["Content-Encoding: x-gzip", `Content-Length: ${gz.length}`], gz), after: "close" }]);
add("gzip named in the first of two headers", trending(), [{ ...gzParts(["Content-Encoding: gzip", "Content-Encoding: identity", `Content-Length: ${gz.length}`], gz), after: "keep" }]);
add("gzip named in the second of two headers", trending(), [{ ...gzParts(["Content-Encoding: identity", "Content-Encoding: gzip", `Content-Length: ${gz.length}`], gz), after: "close" }]);
add("gzip with text after it", trending(), [{ ...gzParts(["Content-Encoding: gzip"], Buffer.concat([gz, Buffer.from("not gzip at all")])), after: "close" }]);
add("gzip reuse", [trending(), trending("page=2")], [{ ...gzParts(["Content-Encoding: gzip", `Content-Length: ${gz.length}`], gz), after: "keep" }, ok(one)]);
add("gzip chunked reuse", [trending(), trending("page=2")], [{ parts: [{ t: "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n" }, { t: `${gz.length.toString(16)}\r\n` }, { b64: gz.toString("base64") }, { t: "\r\n0\r\n\r\n" }], after: "keep" }, ok(one)]);
add("encoding br", trending(), [{ ...gzParts(["Content-Encoding: br", `Content-Length: ${len(one)}`], Buffer.from(one)), after: "close" }]);

// ---- redirects
const there = "https://api.klipy.com/moved?x=1";
for (const code of [301, 302, 303, 307, 308]) add(`redirect ${code}`, trending(), [redirect(code, there), ok(one)]);
add("redirect 300", trending(), [redirect(300, there), ok(one)]);
add("redirect 304 with location", trending(), [redirect(304, there), ok(one)]);
add("redirect 305", trending(), [redirect(305, there), ok(one)]);
add("redirect without location", trending(), [redirect(302, null), ok(one)]);
add("redirect empty location", trending(), [redirect(302, ""), ok(one)]);
for (const loc of ["/api/v2/other", "next?y=2", "?z=3", "../up", "//api.klipy.com/slashes", "#frag", "https://api.klipy.com", "https://api.klipy.com/a b",
  "https://api.klipy.com/%zz", "http://api.klipy.com/plain", "https://api.klipy.com:443/port", "https://API.KLIPY.COM/upper", "HTTPS://api.klipy.com/scheme",
  "https://api.klipy.com./dot", "https://evil.example/x", "https://api.klipy.com.evil.example/x", "https://user:pw@api.klipy.com/userinfo", "//evil.example/x",
  "ftp://api.klipy.com/x", "https://api.klipy.com/\u00fc?q=\u00e7", ":bad", "https://api.klipy.com/x y?a b#c d"]) {
  add(`redirect to ${loc}`, trending("per_page=3"), [redirect(302, loc), ok(one)]);
}
add("redirect twice", search("q=a+b"), [redirect(302, "/one"), redirect(307, "/two?k=v"), ok(one)]);
add("redirect three times", trending(), [redirect(302, "/one"), redirect(302, "/two"), redirect(302, "/three"), ok(one)]);
add("redirect then off origin", trending(), [redirect(302, "/one"), redirect(302, "https://evil.example/")]);
add("redirect two locations", trending(), [raw(`HTTP/1.1 302 Found\r\nLocation: /first\r\nLocation: /second\r\nContent-Length: 0\r\n\r\n`, "keep"), ok(one)]);
add("redirect with a body, connection kept", trending(), [status("302 Found", "moved over there", ["Location: /kept"]), ok(one)]);
add("redirect with a big body", trending(), [{ parts: [{ t: `HTTP/1.1 302 Found\r\nLocation: /big\r\nContent-Length: ${4 << 10}\r\n\r\n` }, { rep: "m", n: 4 << 10 }], after: "keep" }, ok(one)]);
add("redirect and close", trending(), [redirect(302, "/closed", "close"), ok(one)]);
add("redirect with userinfo then a relative one", trending(), [redirect(302, "https://u%20s:p%40w@api.klipy.com/a"), redirect(302, "/b"), ok(one)]);
add("redirect with a user and no password", trending(), [redirect(302, "https://solo@api.klipy.com/a"), ok(one)]);
add("redirect from a key with a fragment", trending(), [redirect(302, "/after"), ok(one)], "a#b");
add("redirect with a bad length", trending(), [raw("HTTP/1.1 302 Found\r\nLocation: /x\r\nContent-Length: abc\r\n\r\n"), ok(one)]);
add("redirect over chunked", trending(), [raw(`HTTP/1.1 302 Found\r\nLocation: /chunked\r\nTransfer-Encoding: chunked\r\n\r\n${chunked("see other", [4])}`, "keep"), ok(one)]);
add("redirect body of 300 KiB", trending(), [{ parts: [{ t: `HTTP/1.1 302 Found\r\nLocation: /huge\r\nContent-Length: ${300 << 10}\r\n\r\n` }, { rep: "m", n: 300 << 10 }], after: "keep" }, ok(one)]);
add("redirect then 500", trending(), [redirect(302, "/one"), status("500 Internal Server Error", "{}")]);

// ---- connections
add("reuse over two calls", [trending(), search()], [ok(one), ok(one)]);
add("no reuse after connection close", [trending(), search()], [ok(one, ["Connection: close"], "close"), ok(one)]);
add("no reuse after an unread body", [trending(), trending("page=2")], [{ parts: [{ t: `HTTP/1.1 200 OK\r\nContent-Length: ${len(small) + 70000}\r\n\r\n${small}` }, { rep: "x", n: 70000 }], after: "keep" }, ok(one)]);
add("no reuse after a non-200", [trending(), trending("page=2")], [{ parts: [{ t: "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5000\r\n\r\n" }, { rep: "x", n: 5000 }], after: "keep" }, ok(one)]);
add("reuse after a small non-200", [trending(), trending("page=2")], [status("404 Not Found", "nope"), ok(one)]);
add("no reuse past 256 KiB unread", [trending(), trending("page=2")], [{ parts: [{ t: `HTTP/1.1 200 OK\r\nContent-Length: ${len(small) + (300 << 10)}\r\n\r\n${small}` }, { rep: "x", n: 300 << 10 }], after: "keep" }, ok(one)]);
add("reuse after a failed decode", [trending(), trending("page=2")], [ok(`{"result":false}`), ok(one)]);
add("closed without an answer", trending(), [raw("", "close")]);
add("closed inside the head", trending(), [raw("HTTP/1.1 200 OK\r\nContent-Le")]);
add("idle connection closed by the server", [trending(), trending("page=2"), trending("page=3")], [ok(one), raw("", "close"), ok(one), ok(one)]);
add("three calls", [trending(), trending("page=2"), search("q=z")], [ok(one), ok(one), ok(one)]);

// ---- time: the 10 second client timeout
add("stall before the head", trending(), [raw("", "stall")]);
add("stall inside the body", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{"result":true,"data":{"data":[`, "stall")]);
add("stall after a whole value", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: ${len(one) + 500}\r\n\r\n${one}`, "stall")]);
add("stall after a whole value, chunked", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${len(asciiOne).toString(16)}\r\n${asciiOne}`, "stall")]);
add("stall in a redirect's small body", trending(), [raw("HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 100\r\n\r\n0123456789", "stall"), ok(one)]);
add("stall in a redirect's big body", trending(), [raw("HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 5000\r\n\r\n0123456789", "stall"), ok(one)]);
add("stall in a 500's body", trending(), [raw("HTTP/1.1 500 Oops\r\nContent-Length: 100\r\n\r\n0123456789", "stall")]);
add("stall after 1024 bytes of a 500", trending(), [{ parts: [{ t: "HTTP/1.1 500 Oops\r\nContent-Length: 5000\r\n\r\n" }, { rep: "e", n: 1024 }], after: "stall" }]);
add("stall after a top level number", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n12`, "stall")]);

// ---- errors Go reports at the byte that makes them, without waiting
add("stall after a bad status line", trending(), [raw("HTTP/1.1 20 OK\r\n", "stall")]);
add("stall after a header line without a colon", trending(), [raw("HTTP/1.1 200 OK\r\nNoColon\r\n", "stall")]);
add("stall after a bad header value and another line", trending(), [raw("HTTP/1.1 200 OK\r\nA: b\u0001\r\nB: c\r\n", "stall")]);
add("stall after a bad header value", trending(), [raw("HTTP/1.1 200 OK\r\nA: b\u0001\r\n", "stall")]);
add("stall after a JSON syntax error", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{"result":tru!`, "stall")]);
add("stall after a top level string and a byte", trending(), [raw(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n"x" `, "stall")]);
add("stall after a bad chunk size", trending(), [raw("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n", "stall")]);

// ---- a whole value inside a body whose framing never ends: Go answers
// when its timeout cuts the read
add("stall after a whole gzip member", trending(), [{ ...gzParts(["Content-Encoding: gzip"], gz), after: "stall" }]);
add("stall after a whole value inside an unfinished chunk", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${(len(asciiOne) + 100).toString(16)}\r\n${asciiOne}`, "stall")]);

// ---- trailers, odd status codes, a redirect whose body has to be drained
add("trailer announcing content-length and another", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: Content-Length, X\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("trailer announcing content-length alone", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: content-length\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("trailer announcing trailer twice", trending(), [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: Trailer\r\nTrailer: Trailer\r\n\r\n${chunked(asciiOne, [64])}`)]);
add("forbidden trailer names without chunking", trending(), [ok(one, ["Trailer: Content-Length, Transfer-Encoding"])]);
add("status 099", [trending(), trending("page=2")], [raw("HTTP/1.1 099 Odd\r\nContent-Length: 0\r\n\r\n", "keep"), ok(one)]);
add("status 000 with a body", [trending(), trending("page=2")], [raw("HTTP/1.1 000 Odd\r\nContent-Length: 2\r\n\r\n{}", "keep"), ok(one)]);
add("status 101 without an upgrade", [trending(), trending("page=2")], [raw("HTTP/1.1 101 Switching\r\n\r\n", "keep"), ok(one)]);
add("redirect with a 5000 byte body, two calls", [trending(), trending("page=2")], [{ parts: [{ t: "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 5000\r\n\r\n" }, { rep: "x", n: 5000 }], after: "keep" }, ok(one), ok(one)]);

// ---- the drain and the dial. A redirect whose body is too long to read
// before following it is drained by the transport while the client asks for
// a connection: with none idle a new one is dialled, and the request goes on
// whichever is there first. When all of the body has arrived either can be
// (`varies`). When the rest of it is 300 ms away, well past the drain's
// 50 ms, the drained connection is closed and only the new one is left,
// however long its dial takes.
varies("redirect with a big body");
varies("redirect with a 5000 byte body, two calls");
add("redirect whose body arrives late", trending(), [{ parts: [{ t: "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 5000\r\n\r\n" }, { rep: "x", n: 1000 }, { pause: 300 }, { rep: "x", n: 4000 }], after: "keep" }, ok(one)]);

// ---- time again: a peer that keeps sending never moves the timeout
const drip = (first, piece) => ({ parts: [{ t: first }, ...Array.from({ length: 9 }, () => [{ pause: 1500 }, { t: piece }]).flat()], after: "close" });
add("body dripped past the timeout", trending(), [drip(`HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{"result":true,"data":{"data":[`, " ")]);
add("head dripped past the timeout", trending(), [drip("HTTP/1.1 200 OK\r\n", "X-Slow: yes\r\n")]);
add("chunks dripped past the timeout", trending(), [drip(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n`, "1\r\n \r\n")]);

// ---- bytes nobody asked for: net/http logs what its reader holds of them
// ("Unsolicited response received on idle HTTP channel") and closes the
// connection, unless they start like a 408
const tail = (reply, text) => ({ ...reply, parts: [...reply.parts, { t: text }] });
const late = (reply, part) => ({ ...reply, late: [part] });
const answer400 = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n";
const answer408 = "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n";
const notText = Buffer.from([0xff, 0x00, 0x61, 0x80, 0x22, 0x5c, 0x7f, 0xc3, 0xa9, 0xe2, 0x80, 0xa8, 0x0a, 0x09, 0x0d, 0x07, 0x1b, 0xf0, 0x9f, 0x98, 0x80,
  0xef, 0xbf, 0xbd, 0xc2, 0x85, 0xc2, 0xa0, 0xed, 0xa0, 0x80, 0xc3, 0x27, 0xf4, 0x90, 0x80, 0x80, 0xe2, 0x80]).toString("base64");
const two = [trending(), trending("page=2")];
add("unsolicited answer in the same write", two, [tail(ok(one), answer400), ok(one)]);
add("unsolicited 408 in the same write", two, [tail(ok(one), answer408), ok(one)]);
add("unsolicited HTTP/1.0 408 in the same write", two, [tail(ok(one), "HTTP/1.0 408 x\r\n\r\n"), ok(one)]);
add("unsolicited 408 of twelve bytes", two, [tail(ok(one), "HTTP/1.1 408"), ok(one)]);
add("unsolicited eleven bytes of a 408", two, [tail(ok(one), "HTTP/1.1 40"), ok(one)]);
add("unsolicited HTTP/2.0 408", two, [tail(ok(one), "HTTP/2.0 408 x\r\n\r\n"), ok(one)]);
add("unsolicited bytes that are not text", two, [{ ...ok(one), parts: [...ok(one).parts, { b64: notText }] }, ok(one)]);
add("unsolicited answer that names a secret", two, [tail(ok(one), "HTTP/1.1 400 Bad\r\nX: password=hunter2 Authorization: Bearer abc.def.ghi\r\n\r\n"), ok(one)]);
add("unsolicited answer after a small non-200", two, [tail(status("404 Not Found", "nope"), answer400), ok(one)]);
add("unsolicited answer after a body left unread", two, [{ parts: [{ t: `HTTP/1.1 200 OK\r\nContent-Length: ${len(small) + 3000}\r\n\r\n${small}` }, { rep: "x", n: 3000 }, { t: answer400 }], after: "keep" }, ok(one)]);
add("unsolicited answer after a failed decode", two, [tail(ok(`{"result":false}`), answer400), ok(one)]);
add("unsolicited answer after a redirect", trending(), [tail(redirect(302, "/next"), answer400), ok(one)]);
add("bytes after connection close", two, [tail(ok(one, ["Connection: close"], "close"), answer400), ok(one)]);
add("bytes after a chunked body", two, [raw(`HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n${chunked(asciiOne, [64])}${answer400}`, "keep"), ok(one)]);
add("unsolicited answer in a record of its own", two, [late(ok(one), { t: answer400 }), ok(one)]);
add("unsolicited 408 in a record of its own", two, [late(ok(one), { t: answer408 }), ok(one)]);
add("unsolicited bytes that are not text in a record of their own", two, [late(ok(one), { b64: notText }), ok(one)]);
add("unsolicited answer in a record of its own, then closed", two, [late(ok(one, [], "close"), { t: answer400 }), ok(one)]);
add("one unsolicited byte in a record of its own", two, [late(ok(one), { t: "x" }), ok(one)]);

writeFileSync(out, `${JSON.stringify({ scenarios }, null, 0).replace(/\{"name"/g, '\n{"name"')}\n`);
console.log(`${scenarios.length} scenarios -> ${out}`);
