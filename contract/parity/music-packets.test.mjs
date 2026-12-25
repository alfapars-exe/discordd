// The checks of music-packets.mjs see what they are for:
//   node --test contract/parity/music-packets.test.mjs
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { follow, headers, pacing, publications, readRuns } from "./music-packets.mjs";

const run = (name, n) => ({ audio: Array.from({ length: n }, (_, i) => ({ kind: "audio", sha: `${name}${i}` })), other: ["head", "tags"] });
const line = (sha, i, more = {}) => ({ ev: "packet", identity: "__music_bot__:v1", sid: "TR_1", ssrc: 1, n: i, sha, seq: i, dseq: i ? 1 : undefined, dts: i ? 960 : undefined,
  marker: false, pt: 111, x: false, ext: [], kid: 0, iv_len: 12, iv_new: true, toc: 252, plain_toc: 252, len: 130, plain_len: 100, at_us: i * 20000, ...more });
const lines = (...shas) => shas.map((s, i) => line(s, i));
const played = (ls, runs) => { const r = follow(publications(ls), runs); return [r.problem, r.played.map((c) => [c.run, c.start, c.end, c.left])]; };

test("packets that are the pages", () => {
  // The first run is joined late, the second is heard whole, the third is cut.
  assert.deepEqual(played(lines("a2", "a3", "b0", "b1", "c0"), [run("a", 4), run("b", 2), run("c", 3)]), [null, [[0, 2, 4, 0], [1, 0, 2, 0], [2, 0, 1, 2]]]);
  // A run played twice is two runs.
  assert.deepEqual(played(lines("a0", "a1", "a0", "a1"), [run("a", 2), run("a", 2)])[0], null);
});
test("packets that are not", () => {
  const runs = [run("a", 4), run("b", 4)];
  for (const [what, ...shas] of [["lost", "a0", "a2", "a3", "b0"], ["twice", "a0", "a0", "a1", "b0"], ["swapped", "a0", "a2", "a1", "b0"], ["changed", "a0", "x", "a2", "b0"],
    ["a late start", "a0", "a1", "b1"], ["never decrypted", "a0", null, "a2", "b0"], ["a run nobody heard", "a0", "a1"]]) {
    assert.notEqual(played(lines(...shas), runs)[0], null, what);
  }
});
test("a new publication goes on in the run", () => {
  const a = run("a", 8), on = (sid, ...shas) => shas.map((s, i) => line(s, i, { sid }));
  const f = (ls, gaps) => { const r = follow(publications(ls), [a], gaps); return [r.problem, r.played.map((c) => [c.pub, c.start, c.end, c.lost ?? 0, c.left])]; };
  assert.deepEqual(f([...on("TR_1", "a0", "a1"), ...on("TR_2", "a4", "a5")]), [null, [[0, 0, 2, 0, 0], [1, 4, 6, 2, 2]]]);
  assert.deepEqual(f([...on("TR_1", "a0", "a1"), ...on("TR_2", "a2")])[0], null, "nothing lost");
  assert.notEqual(f([...on("TR_1", "a0", "a1"), ...on("TR_2", "a1", "a2")])[0], null, "a page twice");
  assert.notEqual(f([...on("TR_1", "a0", "a1"), ...on("TR_2", "a4", "a6")])[0], null, "a page missing inside the second");
  // Media that was cut: only when asked for, and never backwards.
  assert.notEqual(f(on("TR_1", "a0", "a1", "a5"))[0], null);
  assert.deepEqual(f(on("TR_1", "a0", "a1", "a5", "a6"), true), [null, [[0, 0, 2, 0, 0], [0, 5, 7, 3, 1]]]);
  assert.notEqual(f(on("TR_1", "a0", "a3", "a2"), true)[0], null);
});
test("injected frames are left out and late records find their place", () => {
  const [a, b, c] = lines("a0", "a1", "a2");
  assert.deepEqual(played([a, { ...line(undefined, 9), sif: true, n: undefined }, c, { ...b, late: true }], [run("a", 3)]), [null, [[0, 0, 3, 0]]]);
});
test("what the bot sends after the last listener left does not count", () => {
  const mark = { ev: "mark", label: "leave", at_us: 30000 };
  assert.deepEqual(played([...lines("a0", "a1"), mark, line(null, 2, { kid: 0 })], [run("a", 3)]), [null, [[0, 0, 2, 1]]]);
});
test("headers", () => {
  const good = headers(publications(lines("a0", "a1", "a2")));
  assert.deepEqual([good.sequenceSteps, good.timestampSteps, good.markers, good.headerExtensions, good.e2ee.overheads, good.e2ee.kids], [[1], [960], [false], [], [30], [0]]);
  const bad = headers(publications([line("a0", 0), line("a1", 1, { dseq: 2, dts: 1920, marker: true, x: true, ext: [3], len: 131, kid: 1, iv_new: false, toc: 1, ssrc: 2 })]));
  assert.deepEqual([bad.sequenceSteps, bad.timestampSteps, bad.markers, bad.headerExtensions, bad.streamsPerPublication, bad.e2ee],
    [[2], [1920], [false, true], [3], [2], { kids: [0, 1], ivLengths: [12], overheads: [30, 31], everyTocInTheClear: false, everyIvNew: false }]);
});
test("pacing", () => {
  const at = (...ms) => ms.map((t) => ({ at_us: t * 1000 }));
  const p = pacing(at(0, 20, 40, 2040, 2060), [1000000]);
  assert.deepEqual([p.mean, p.max, p.burst], [20, 20, 3]);
  assert.equal(pacing(at(0, 20, 40, 2040, 2060)).max, 2000);
  assert.equal(pacing(at(0, 100, 101, 102, 103, 104, 105, 106)).burst, 7);
});
test("page logs", () => {
  const dir = mkdtempSync(join(tmpdir(), "pages-"));
  try {
    writeFileSync(join(dir, "2-1.pages"), '{"kind":"head"}\n{"kind":"audio","sha":"b0"}\n{"kind":"audio","sha":"b1"}\n{"kind":"au');
    writeFileSync(join(dir, "1-9.pages"), '{"kind":"audio","sha":"a0"}\n{"kind":"empty"}\n');
    writeFileSync(join(dir, "0-1.pages"), '{"kind":"head"}\n');
    assert.deepEqual(readRuns(dir).map((r) => [r.audio.map((p) => p.sha), r.other]), [[["a0"], ["empty"]], [["b0", "b1"], ["head"]]]);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
