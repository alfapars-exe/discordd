// Texts only a Linux server prints, compared between the Linux Go build and
// the Linux Rust build (linux-docker.mjs runs them):
//   errno   the error text of a failed diagnostics e-mail (the app_logs row)
//           for: a resolver that does not answer, a refused connection, no
//           route to the host, a connection reset by the peer, and a name the
//           resolver says does not exist (NXDOMAIN, with the resolv.conf
//           server in Go's text), and names Go's resolver refuses before
//           asking any server (isDomainName: no server in the text; glibc
//           would read the numeric one as 127.0.0.1); then the link
//           preview of such names
//   mime    Content-Type of /static/landing/f<ext> for every extension of the
//           image's /usr/share/mime/globs2 and /etc/mime.types (and an upper
//           case variant), first with globs2, then with /usr/share/mime
//           hidden so /etc/mime.types is read
//   tz      the zones of the times in /api/health for TZ unset (the image's
//           /etc/localtime, then another one linked in), TZ="", TZ=UTC, a
//           zone name, ":name", an absolute path and a name that is no zone
//   signal  a backup cycle whose `hf` dies by SIGUSR1: the "backup step
//           failed" row names the signal (takes about six minutes)
// Usage: node contract/parity/linux-texts.mjs <linux-server-binary> <port> [mode...]
//   <port>+1 is the resetting fake, inside the namespace (not published).
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { dirname } from "node:path";
import { open, PG } from "./linux-docker.mjs";

const [exe, portArg, ...modes] = process.argv.slice(2);
const port = Number(portArg);
const want = (m) => modes.length === 0 || modes.includes(m);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const docker = (args) => spawnSync("docker", args, { encoding: "utf8", env: { ...process.env, MSYS_NO_PATHCONV: "1" } });
const FAKES = `hichat-w13-linux-fakes${port}`;
const tools = fileURLToPath(new URL("./tools/", import.meta.url));
const stopFakes = () => docker(["rm", "-f", FAKES]);
process.on("exit", stopFakes);
const startFakes = async () => {
  stopFakes();
  const r = docker(["run", "-d", "--name", FAKES, "--network", `container:${PG}`, "-v", `${dirname(tools + "x")}:/tools:ro`,
    "node:22-bookworm-slim", "node", "/tools/linux-netfakes.mjs", String(port + 1)]);
  if (r.status !== 0) throw new Error(`fakes: ${r.stderr}`);
  for (let i = 0; i < 40; i++) { if (/rst ready/.test(docker(["logs", FAKES]).stdout) && /dns ready/.test(docker(["logs", FAKES]).stdout)) return; await sleep(250); }
  throw new Error("fakes not ready");
};

const MAIL = { RESEND_API_KEY: "re_test_key", RESEND_FROM: "noreply@hichat.test", DIAG_REPORT_TO: "ops@x.io", HTTP_PROXY: "", HTTPS_PROXY: "", NO_PROXY: "", ALL_PROXY: "" };
const h = await open(exe, port, { env: MAIL });
const { q, as } = h;
// Ephemeral ports and the like are the kernel's, not the server's.
// (In the row's JSON "->" is written "\\u003e" by Go and Rust alike.)
const mask = (s) => s.replace(/(127\.0\.0\.1|172\.\d+\.\d+\.\d+):(\d{4,5})(->|-\\u003e)/g, "$1:EPHEMERAL$3");
const out = {};
try {
  await h.register(["u00"]);

  if (want("errno")) {
    const diag = async () => {
      const fd = new FormData();
      fd.append("description", "linux texts");
      fd.append("file", new Blob(["log line\n"]), "client.log");
      const r = await fetch(`${h.base}/api/diagnostics-report`, { method: "POST", headers: as("u00"), body: fd });
      await r.text();
      let rows = "";
      for (const until = Date.now() + 30000; Date.now() < until && rows === "";) {
        await sleep(500);
        rows = q(`SELECT level, message, metadata FROM app_logs WHERE message LIKE 'diagnostics_email%' ORDER BY message`);
      }
      q(`DELETE FROM app_logs WHERE message LIKE 'diagnostics%'`);
      return { status: r.status, rows: mask(rows) };
    };
    out.errno = {};
    const cases = [
      ["resolver not answering", "http://nosuch.hichat.test/", false],
      ["refused", `http://127.0.0.1:${port + 2}/`, true],
      ["no route to host", "http://172.17.255.250/", true],
      ["reset by peer", `http://127.0.0.1:${port + 1}/`, true],
      ["no such host", "http://nosuch.hichat.test/", true],
      ["not a domain name", "http://a..b/", true],
      ["not a domain name, numeric", "http://2130706433/", true],
    ];
    for (const [name, base, fakes] of cases) {
      if (fakes) await startFakes(); else stopFakes();
      await h.restart({ RESEND_BASE_URL: base });
      out.errno[name] = await diag();
    }
    // The link preview's own lookup (net.DefaultResolver.LookupIPAddr in
    // Go): a name the fake resolver says does not exist, then names Go
    // refuses before asking it. The answer, and the request's diagnostic
    // record if one is written.
    const previews = [
      ["link preview, no such host", "https://nosuch-preview.hichat.test/x", "nosuch-preview"],
      ["link preview, a..b", "https://a..b/x", "a..b"],
      ["link preview, foo-.example", "https://foo-.example/x", "foo-.example"],
      ["link preview, 2130706433", "http://2130706433/x", "2130706433"],
    ];
    await startFakes();
    for (const [name, url, key] of previews) {
      q(`DELETE FROM app_logs`);
      const preview = await fetch(`${h.base}/api/link-preview?url=${encodeURIComponent(url)}`, { headers: as("u00") });
      const previewBody = await preview.text();
      await sleep(2500);
      out.errno[name] = { status: preview.status, body: h.anon(previewBody),
        rows: h.anon(mask(q(`SELECT level, message, metadata FROM app_logs WHERE metadata::text LIKE '%${key}%' ORDER BY message`)))
          .replace(/"duration_ms":"\d+"/g, '"duration_ms":"N"') };
    }
    stopFakes();
  }

  if (want("mime")) {
    const exts = h.exec("{ cut -d: -f3 /usr/share/mime/globs2 | grep -E '^\\*\\.[A-Za-z0-9_+.-]+$' | cut -c2-; awk '!/^#/ {for (i = 2; i <= NF; i++) print \".\" $i}' /etc/mime.types; } | sort -u").stdout.split("\n").filter(Boolean)
      .filter((e) => /^\.[A-Za-z0-9_+.-]+$/.test(e) && e.length < 40);
    const names = [...exts, ...exts.map((e) => e.toUpperCase())].filter((e, i, a) => a.indexOf(e) === i);
    const run = async () => {
      h.exec(`mkdir -p /work/data/landing && cd /work/data/landing && while read -r e; do printf 'x' > "f$e"; done`, names.join("\n") + "\n");
      const types = {};
      for (const e of names) {
        const r = await fetch(`${h.base}/static/landing/f${encodeURIComponent(e)}`);
        await r.arrayBuffer();
        types[e] = `${r.status} ${r.headers.get("content-type")}`;
      }
      return types;
    };
    await h.restart();
    out.mime = { extensions: names.length, globs2: await run() };
    await h.restart({}, { dockerArgs: ["--tmpfs", "/usr/share/mime"] });
    out.mime.mimeTypes = await run();
    await h.restart();
  }

  if (want("tz")) {
    const zones = async () => {
      const j = await (await fetch(`${h.base}/api/health`)).text();
      const found = [...j.matchAll(/"([A-Za-z_]+)":"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(Z|[+-]\d\d:\d\d)"/g)].map((m) => `${m[1]}=${m[2]}`);
      return [...new Set(found)].sort();
    };
    out.tz = {};
    const variants = [
      ["unset (image /etc/localtime)", {}, undefined],
      ["unset, /etc/localtime -> Asia/Kolkata", {}, "ln -sf /usr/share/zoneinfo/Asia/Kolkata /etc/localtime"],
      ["TZ empty", { TZ: "" }, undefined],
      ["TZ=UTC", { TZ: "UTC" }, undefined],
      ["TZ=Europe/Istanbul", { TZ: "Europe/Istanbul" }, undefined],
      ["TZ=:Asia/Tokyo", { TZ: ":Asia/Tokyo" }, undefined],
      ["TZ=/usr/share/zoneinfo/America/New_York", { TZ: "/usr/share/zoneinfo/America/New_York" }, undefined],
      ["TZ=Not/AZone", { TZ: "Not/AZone" }, undefined],
    ];
    for (const [name, env, pre] of variants) {
      await h.restart(env, { pre });
      await sleep(1500);
      out.tz[name] = await zones();
    }
  }

  if (want("signal")) {
    // `hf` first on PATH: it kills itself with SIGUSR1.
    const pre = "mkdir -p /work/stub && printf '#!/bin/sh\\nkill -USR1 $$\\n' > /work/stub/hf && chmod 755 /work/stub/hf";
    await h.restart({ HF_TOKEN: "hf_parity_token", HF_BUCKET: "parity/bucket", PATH: "/work/stub:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
      BACKUP_WORKDIR: "/work/backup-work" }, { pre });
    let rows = "";
    for (const until = Date.now() + 480000; Date.now() < until && rows === ""; ) {
      await sleep(5000);
      rows = q(`SELECT level, message, metadata FROM app_logs WHERE message IN ('backup step failed','backup cycle complete') ORDER BY created_at`);
    }
    out.signal = { rows: rows.split("\n").map((l) => l.replace(/"(duration_ms|elapsed_ms)":\s*\d+/g, '"$1":N')) };
  }
} catch (e) {
  out.error = String(e?.stack ?? e);
}
h.done(out);
