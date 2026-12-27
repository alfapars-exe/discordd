import assert from "node:assert/strict";
import { generateKeyPairSync, createPublicKey, verify } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { accepted } from "./third-party-notices.mjs";
import { createManifest, publicLine } from "./update-signing.mjs";

const require = createRequire(import.meta.url);
const { build, version } = require("../package.json");
const root = join(import.meta.dirname, "..");
const tauri = JSON.parse(readFileSync(join(root, "crates/desktop/tauri.conf.json"), "utf8"));
const code = (path) => readFileSync(join(root, path), "utf8").split(/\r?\n/).filter((line) => !/^\s*;/.test(line)).join("\n");

test("the Tauri installer is recognised as the installed HiChat", () => {
  const config = require("../build/tauri-builder.cjs");
  for (const name of ["appId", "productName", "copyright", "artifactName"]) assert.equal(config[name], build[name], name);
  assert.equal(config.win.executableName, "HiChat");
  assert.equal(config.nsis.oneClick, true);
  assert.equal(config.nsis.perMachine, false);
  const { include, packElevateHelper, ...same } = config.nsis;
  assert.deepEqual({ ...same, include: build.nsis.include }, build.nsis);
  assert.equal(config.publish.url, `${build.publish.url}desktop/`);
  assert.equal(config.artifactName.replace("${ext}", "exe"), "hichat-setup.exe");
  assert.equal(tauri.identifier, build.appId);
  assert.equal(tauri.productName, build.productName);
  assert.equal(tauri.bundle.copyright, build.copyright);
});

test("the installer looks for WebView2 before it ends the old version", () => {
  const script = code("build/tauri-installer.nsh");
  assert.ok(script.indexOf("findWebView2") >= 0);
  assert.ok(script.indexOf("Quit") < script.indexOf("!insertmacro closeHiChat"));
  // The updating shell is the parent of the installer.
  assert.doesNotMatch(script, /taskkill[^\n]*\/T/);
  const closing = (text) => /!macro closeHiChat\n[^]*?!macroend/.exec(text)[0];
  assert.equal(closing(script), closing(code("build/installer.nsh")));
});

test("a licence is accepted only when a whole choice of it is", () => {
  for (const good of ["MIT", "GPL-3.0 OR MIT", "MIT/Apache-2.0", "(MIT OR Apache-2.0) AND Unicode-3.0"]) assert.ok(accepted(good), good);
  for (const bad of ["GPL-3.0", "MIT AND GPL-3.0", "(GPL-3.0 OR LGPL-3.0) AND MIT", "Unknown"]) assert.ok(!accepted(bad), bad);
  assert.throws(() => accepted("(MIT"));
});

test("a release is signed over the exact text", () => {
  const folder = mkdtempSync(join(tmpdir(), "hichat-signing-"));
  try {
    const { privateKey } = generateKeyPairSync("ed25519");
    const pem = privateKey.export({ type: "pkcs8", format: "pem" });
    const installer = join(folder, "hichat-setup.exe");
    writeFileSync(installer, "installer");
    const { manifest, signature } = JSON.parse(createManifest(installer, version, pem));
    assert.ok(verify(null, Buffer.from(manifest), createPublicKey(privateKey), Buffer.from(signature, "base64")));
    const { file, size, app } = JSON.parse(manifest);
    assert.deepEqual({ file, size, app }, { file: "hichat-setup.exe", size: 9, app: build.appId });
    assert.equal(Buffer.from(publicLine(privateKey), "base64").length, 32);
    assert.throws(() => createManifest(installer, "latest", pem));
    const rsa = generateKeyPairSync("rsa", { modulusLength: 2048 }).privateKey.export({ type: "pkcs8", format: "pem" });
    assert.throws(() => createManifest(installer, version, rsa));
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});

test("a key is made once, outside the repository", () => {
  const script = join(root, "scripts/update-signing.mjs");
  const folder = mkdtempSync(join(tmpdir(), "hichat-keys-"));
  try {
    execFileSync(process.execPath, [script, "keygen", folder], { stdio: "pipe" });
    const first = readFileSync(join(folder, "hichat-update-private.pem"), "utf8");
    assert.notEqual(spawnSync(process.execPath, [script, "keygen", folder]).status, 0);
    assert.equal(readFileSync(join(folder, "hichat-update-private.pem"), "utf8"), first);
    const inside = spawnSync(process.execPath, [script, "keygen", join(root, "scripts")]);
    assert.match(String(inside.stderr), /must not be inside the repository/);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
