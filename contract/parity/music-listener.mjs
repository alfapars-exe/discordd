// The music listener (crates/server/tools/music-audio/subscriber.rs) as the
// scenarios use it: its lines as they come, and its commands.
import { spawn } from "node:child_process";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const silent = (l) => l.l_db < -60 && l.r_db < -60;
export function listen(command, args) {
  const child = spawn(command, args, { stdio: ["pipe", "pipe", "inherit"] });
  const lines = [];
  let buf = "";
  child.stdout.on("data", (d) => {
    buf += d.toString("utf8");
    for (let i; (i = buf.indexOf("\n")) >= 0; buf = buf.slice(i + 1)) {
      const text = buf.slice(0, i).trim();
      if (text) lines.push({ ...JSON.parse(text), at: Date.now() });
    }
  });
  const api = {
    lines,
    send: (v) => child.stdin.write(`${JSON.stringify(v)}\n`),
    mark: (label) => api.send({ cmd: "mark", label }),
    audio: () => lines.filter((l) => l.ev === "audio"),
    last: () => { const a = api.audio(); return a[a.length - 1] ?? null; },
    // Waits until the last heard window satisfies `test`.
    async until(test, what, timeout = 20000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) {
        const l = api.last();
        if (l && test(l)) return l;
      }
      throw new Error(`listener: timed out waiting for ${what}`);
    },
    async event(test, what, timeout = 15000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(20)) {
        const l = lines.find(test);
        if (l) return l;
      }
      throw new Error(`listener: no ${what}`);
    },
    // The track went quiet: a second of silence, or no audio at all.
    async quiet(what, timeout = 20000) {
      for (const end = Date.now() + timeout; Date.now() < end; await sleep(50)) {
        const a = api.audio();
        const tail = a.slice(-10);
        if (tail.length === 10 && tail.every(silent)) return;
        if (a.length && Date.now() - a[a.length - 1].at > 1000) return;
      }
      throw new Error(`listener: timed out waiting for ${what}`);
    },
    async stats(label) {
      api.send({ cmd: "stats", label });
      return api.event((l) => l.ev === "stats" && l.label === label, `stats ${label}`);
    },
    async quit() { if (child.exitCode !== null) return; try { api.send({ cmd: "quit" }); } catch {} await sleep(500); child.kill(); },
  };
  return api;
}
