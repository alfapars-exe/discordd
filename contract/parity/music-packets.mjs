// The packets a music listener received against the pages ffmpeg wrote:
// the checks P1 to P6 of music-audio.mjs.
//
// The listener (crates/server/tools/music-audio/subscriber.rs) writes a
// `packet` line for every RTP packet of the bot; the test's ffmpeg
// (pagelog.rs there) writes one file per run with the hash of every page.
// Both bots send a page's payload as one Opus packet, so the decrypted
// packets must be the pages, in order, run after run.
//
// By hand, for a recorded run (exit 1 when a packet is not its page):
//   node contract/parity/music-packets.mjs <listener-lines> <page-log-dir> [sniff.jsonl [pump.log]]
// `sniff.jsonl` (tools/music-audio/sniff.py) adds the pace, the markers and
// the extensions of the bot's packets as LiveKit got them; `pump.log`, one
// Unix time in microseconds a line, the pace of the bot's own writes.
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

// The ffmpeg runs that wrote audio, in the order they started.
export function readRuns(dir) {
  return readdirSync(dir).filter((f) => f.endsWith(".pages")).sort()
    // A line without its end is one a running ffmpeg is writing.
    .map((f) => readFileSync(join(dir, f), "utf8").split("\n").slice(0, -1).map((l) => JSON.parse(l)))
    .map((pages) => ({
      audio: pages.filter((p) => p.kind === "audio"),
      other: pages.filter((p) => p.kind !== "audio").map((p) => p.kind),
    }))
    .filter((r) => r.audio.length > 0);
}

// The bot's packets by publication (track sid), without the frames the
// LiveKit server injects, in the order they came. A packet that waited for
// its key is written later, so `n` decides.
//
// Nothing after a `leave` mark counts (`afterLeave`): when the last
// listener leaves the channel its room key is dropped, and until the bot is
// gone both servers' bots may still send under a new one with index 0 that
// nobody is told (voice_e2ee.go:74-95, music_bot_e2ee.go:31-48).
const leaveMark = (lines) => lines.find((l) => l.ev === "mark" && l.label === "leave")?.at_us ?? Infinity;
export const afterLeave = (lines) => { const t = leaveMark(lines); return lines.filter((l) => l.ev === "packet" && !l.sif && l.at_us > t); };
export function publications(lines) {
  const by = new Map(), until = leaveMark(lines);
  for (const l of lines) {
    if (l.ev !== "packet" || l.sif || l.at_us > until || !l.identity.startsWith("__music_bot__")) continue;
    if (!by.has(l.sid)) by.set(l.sid, []);
    by.get(l.sid).push(l);
  }
  return [...by.values()].map((p) => p.sort((a, b) => a.n - b.n));
}

// P1: walks the packets along the pages. A publication may begin inside a
// run (its first packets were sent before the listener was subscribed);
// every other run begins at its first page, and no page is missing,
// repeated or changed. A run may end before its last page only by what the
// caller did (skip, seek, stop), which is the caller's to check (`left`).
//
// A bot that lost its connection publishes a new track and goes on in the
// same run: a publication that begins with a later page of the run before it
// continues it, and `lost` counts the pages in between. With `gaps`, pages
// may be missing inside a publication as well (its media was cut). An
// earlier page is never taken: nothing is played twice.
export function follow(pubs, runs, gaps = false) {
  const played = [];
  let r = -1;
  for (const [pub, packets] of pubs.entries()) {
    let cur = null;
    for (const [i, p] of packets.entries()) {
      if (p.sha === null || p.sha === undefined) return { played, problem: `packet ${i} of publication ${pub} was never decrypted (kid ${p.kid})` };
      if (cur && runs[cur.run].audio[cur.end]?.sha === p.sha) { cur.end++; cur.packets.push(p); continue; }
      const before = played[played.length - 1];
      if (before && before.run === r && (cur === null || gaps)) {
        const next = runs[r].audio.findIndex((x, n) => n >= before.end && x.sha === p.sha);
        if (next >= 0) {
          cur = { run: r, pub, start: next, end: next + 1, lost: next - before.end, packets: [p] };
          played.push(cur);
          continue;
        }
      }
      r++;
      const pages = runs[r]?.audio ?? [];
      const start = cur === null ? pages.findIndex((x) => x.sha === p.sha) : pages[0]?.sha === p.sha ? 0 : -1;
      if (start < 0) {
        const where = runs.flatMap((run, k) => run.audio.flatMap((x, n) => (x.sha === p.sha ? [`page ${n} of run ${k}`] : [])));
        return { played, problem: `packet ${i} of publication ${pub} is neither page ${cur?.end ?? "?"} of run ${r - 1} nor the start of run ${r}; it is ${where.join(", ") || "no page of any run"}` };
      }
      cur = { run: r, pub, start, end: start + 1, packets: [p] };
      played.push(cur);
    }
  }
  for (const [i, c] of played.entries()) c.left = played[i + 1]?.run === c.run ? 0 : runs[c.run].audio.length - c.end;
  if (r + 1 < runs.length) return { played, problem: `run ${r + 1} never reached the listener` };
  return { played, problem: null };
}

// The gaps between packets that belong together. `split` are times (Unix
// us) no gap may span: a pause.
export function pacing(packets, split = []) {
  const at = packets.map((p) => p.at_us);
  const spans = [[]];
  for (const t of at) {
    const cur = spans[spans.length - 1];
    if (cur.length && split.some((s) => cur[cur.length - 1] < s && t >= s)) spans.push([t]);
    else cur.push(t);
  }
  const gaps = spans.flatMap((s) => s.slice(1).map((t, i) => (t - s[i]) / 1000));
  const mean = gaps.reduce((a, b) => a + b, 0) / gaps.length;
  let burst = 0;
  for (let i = 0, j = 0; j < at.length; j++) {
    while (at[j] - at[i] >= 100000) i++;
    burst = Math.max(burst, j - i + 1);
  }
  return {
    n: at.length, mean, sd: Math.sqrt(gaps.reduce((a, g) => a + (g - mean) ** 2, 0) / gaps.length),
    min: Math.min(...gaps), max: Math.max(...gaps), over40: gaps.filter((g) => g > 40).length, burst,
  };
}
export const rounded = (p) => Object.fromEntries(Object.entries(p).map(([k, v]) => [k, Math.round(v * 100) / 100]));

const distinct = (a) => [...new Set(a)];

// P3 and P4 over everything a listener received. The values are the ones
// both servers must show; a packet that breaks a rule is counted.
export function headers(pubs) {
  const all = pubs.flat(), after = pubs.flatMap((p) => p.slice(1));
  return {
    sequenceSteps: distinct(after.map((p) => p.dseq)),
    timestampSteps: distinct(after.map((p) => p.dts)),
    markers: distinct(all.map((p) => p.marker)),
    payloadTypes: distinct(all.map((p) => p.pt)),
    headerExtensions: distinct(all.flatMap((p) => (p.x ? p.ext : []))),
    packetsWithExtensionHeader: all.filter((p) => p.x).length,
    streamsPerPublication: pubs.map((p) => distinct(p.map((x) => x.ssrc)).length),
    e2ee: {
      kids: all.map((p) => p.kid).filter((k, i, a) => i === 0 || k !== a[i - 1]),
      ivLengths: distinct(all.map((p) => p.iv_len)),
      overheads: distinct(all.map((p) => p.len - p.plain_len)),
      everyTocInTheClear: all.every((p) => p.toc === p.plain_toc),
      everyIvNew: all.every((p) => p.iv_new) && pubs.length > 0,
    },
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [file, dir, sniff, pump] = process.argv.slice(2);
  const lines = readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
  const pubs = publications(lines), runs = readRuns(dir);
  const { played, problem } = follow(pubs, runs);
  // Where a second or more passed between two packets of a run: a pause.
  const pauses = (packets) => packets.slice(1).flatMap((p, i) => (p.at_us - packets[i].at_us > 1e6 ? [p.at_us - 5e5] : []));
  for (const c of played) {
    const { packets, ...rest } = c;
    console.log("received", JSON.stringify({ ...rest, ...rounded(pacing(packets, pauses(packets))) }));
  }
  console.log(JSON.stringify(headers(pubs)));
  // The same runs seen elsewhere, where the bot's first and last packets
  // may be more than the listener got: `first` says where it begins.
  const elsewhere = (what, streams, first) => {
    for (const [i, pub] of pubs.entries()) {
      const s = streams[i] ?? [];
      const there = s.slice(Math.max(first(s, pub), 0));
      console.log(`${what} ${i}:`, s.length, "packets;", played.filter((c) => c.pub === i).map((c) => {
        const from = pub.indexOf(c.packets[0]);
        return JSON.stringify({ run: c.run, ...rounded(pacing(there.slice(from, from + c.packets.length), pauses(c.packets))) });
      }).join(" "));
    }
  };
  if (sniff) {
    const by = new Map();
    for (const l of readFileSync(sniff, "utf8").split("\n").filter(Boolean).map((x) => JSON.parse(x))) {
      if (l.kind !== "rtp" || l.dir !== "to_sfu") continue;
      if (!by.has(l.ssrc)) by.set(l.ssrc, []);
      by.get(l.ssrc).push({ ...l, at_us: l.t * 1e6 });
    }
    // SRTP adds a tag of 16 to the frame: the sizes tell which stream is
    // which publication, and where the listener's first packet is in it.
    const first = (s, pub) => s.findIndex((_, k) => pub.length + k <= s.length && pub.every((p, i) => s[k + i].srtp_len === p.len + 16));
    const streams = [];
    for (const pub of pubs) streams.push([...by.values()].find((s) => !streams.includes(s) && first(s, pub) >= 0) ?? []);
    elsewhere("sniffed", streams, first);
    for (const s of streams) console.log("sniffed headers:", JSON.stringify({ markers: distinct(s.map((p) => p.m)), pt: distinct(s.map((p) => p.pt)), ext: distinct(s.flatMap((p) => p.ext_ids)),
      sequenceSteps: distinct(s.slice(1).map((p, i) => (p.seq - s[i].seq) & 0xffff)), timestampSteps: distinct(s.slice(1).map((p, i) => (p.ts - s[i].ts) >>> 0)) }));
  }
  if (pump) {
    const writes = readFileSync(pump, "utf8").split("\n").filter(Boolean).map((t) => ({ at_us: Number(t) }));
    // One log for all publications: the bot leaves in between.
    const gap = writes.findIndex((w, i) => i > 0 && w.at_us - writes[i - 1].at_us > 0 && pubs[1] && w.at_us > pubs[0][pubs[0].length - 1].at_us + 5e5);
    // Written on the listener's clock: a packet is written before it comes,
    // and less than a period before.
    elsewhere("written", gap > 0 ? [writes.slice(0, gap), writes.slice(gap)] : [writes],
      (s, pub) => s.length - pub.length - s.filter((w) => w.at_us > pub[pub.length - 1].at_us).length);
  }
  console.log(problem ?? "every packet is its page");
  process.exitCode = problem === null ? 0 : 1;
}
