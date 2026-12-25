/**
 * Builds hichat-setup.exe around the Tauri shell, into release/desktop.
 *
 *   node scripts/build-tauri-installer.mjs [--program <hichat-desktop.exe>] [--unconfigured]
 *
 * Needs Windows with Rust, `npm ci` in the root and in client/, and a client
 * build. To make its uninstaller, electron-builder runs a stub of the
 * installer. That happens only on a CI runner; on anyone's own computer the
 * packing runs in a container (Docker with electron-builder's Wine image).
 *
 * --unconfigured allows a build without an update key, for tests.
 */
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(import.meta.dirname, "..");
const output = join(root, "release", "desktop");
const stage = join(output, "win-unpacked");
const IMAGE = "electronuserland/builder:wine";
/** Microsoft's own address for the evergreen bootstrapper. */
const BOOTSTRAPPER = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";
const run = (program, args, options = {}) => execFileSync(program, args, { cwd: root, stdio: "inherit", ...options });

/** The program folder: HiChat.exe, the client and the notices. */
function stageProgram(program) {
  const { build } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  const dist = join(root, "client", "dist");
  if (!existsSync(join(dist, "index.html"))) throw new Error("client/dist is missing; build the client first.");
  rmSync(output, { recursive: true, force: true });
  mkdirSync(stage, { recursive: true });
  cpSync(program, join(stage, `${build.win.executableName}.exe`));
  cpSync(dist, join(stage, "client", "dist"), { recursive: true, filter: (path) => !path.endsWith(".map") });
  cpSync(join(root, "LICENSE"), join(stage, "LICENSE.txt"));
  run(process.execPath, [join(root, "scripts", "third-party-notices.mjs"), join(stage, "THIRD-PARTY-NOTICES.txt")]);
}

/** Checked here, because the installer runs it without asking anybody. */
async function fetchBootstrapper(path) {
  const answer = await fetch(BOOTSTRAPPER);
  if (!answer.ok) throw new Error(`The WebView2 bootstrapper: ${answer.status}`);
  writeFileSync(path, Buffer.from(await answer.arrayBuffer()));
  const signer = execFileSync("powershell", ["-NoProfile", "-Command",
    "$s = Get-AuthenticodeSignature -LiteralPath $env:FILE; \"$($s.Status)|$($s.SignerCertificate.Subject)\""],
  { env: { ...process.env, FILE: path, PSModulePath: "" }, encoding: "utf8" }).trim();
  if (!/^Valid\|CN=Microsoft Corporation, O=Microsoft Corporation,/.test(signer)) {
    throw new Error(`The WebView2 bootstrapper is not signed by Microsoft: ${signer}`);
  }
}

const BUILDER = ["electron-builder", "--win", "nsis", "--x64", "--publish", "never", "--config", "build/tauri-builder.cjs", "--prepackaged"];

function packHere(bootstrapper) {
  run(process.execPath, [join(root, "node_modules", "electron-builder", "cli.js"), ...BUILDER.slice(1), stage],
    { env: { ...process.env, WEBVIEW2_BOOTSTRAPPER: bootstrapper } });
}

/** A copy of what electron-builder needs; nothing of this computer is mounted for writing. */
function packInContainer(folder) {
  const work = join(folder, "work");
  mkdirSync(work);
  for (const name of ["package.json", "package-lock.json", "build", "icons"]) {
    cpSync(join(root, name), join(work, name), { recursive: true });
  }
  const out = join(folder, "out");
  mkdirSync(out);
  const script = "cp -r /source/work /tmp/project && cp -r /stage /tmp/project/stage && cd /tmp/project"
    + " && npm ci --ignore-scripts --no-audit --no-fund"
    + ` && npx --no-install ${BUILDER.join(" ")} stage`
    + " && cp release/desktop/hichat-setup.exe release/desktop/latest.yml /out/";
  run("docker", ["run", "--rm",
    "-v", `${folder}:/source:ro`, "-v", `${stage}:/stage:ro`, "-v", `${out}:/out`,
    "-e", "WEBVIEW2_BOOTSTRAPPER=/source/MicrosoftEdgeWebview2Setup.exe", IMAGE, "bash", "-c", script]);
  for (const name of readdirSync(out)) {
    cpSync(join(out, name), join(output, `${name}.new`));
    renameSync(join(output, `${name}.new`), join(output, name));
  }
}

async function main(args) {
  const at = args.indexOf("--program");
  const given = at < 0 ? null : resolve(args[at + 1]);
  const key = readFileSync(join(root, "crates", "desktop", "update-key.pub"), "utf8");
  if (!args.includes("--unconfigured") && !key.split(/\r?\n/).some((line) => line.trim() && !line.startsWith("#"))) {
    throw new Error("crates/desktop/update-key.pub has no key. A program built like this could never be updated;"
      + " see implementation/desktop-move.md.");
  }
  if (!given) run("cargo", ["build", "--release", "--locked"], { cwd: join(root, "crates", "desktop") });
  stageProgram(given ?? join(root, "crates", "desktop", "target", "release", "hichat-desktop.exe"));
  const folder = mkdtempSync(join(tmpdir(), "hichat-installer-"));
  try {
    const bootstrapper = join(folder, "MicrosoftEdgeWebview2Setup.exe");
    await fetchBootstrapper(bootstrapper);
    if (process.env.GITHUB_ACTIONS === "true") packHere(bootstrapper);
    else packInContainer(folder);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
  const installer = join(output, "hichat-setup.exe");
  console.log(`${installer}: ${statSync(installer).size} bytes`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main(process.argv.slice(2));
