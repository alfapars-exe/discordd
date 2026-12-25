/**
 * The installer of the Tauri shell: electron-builder's NSIS target around a
 * program that is built already (scripts/build-tauri-installer.mjs).
 *
 * Everything an installed HiChat is recognised by comes from the "build"
 * section of package.json, so the two installers cannot drift apart: registry
 * id, folder, shortcuts, uninstall entry and the name of the program.
 */
"use strict";

const { build } = require("../package.json");

const { target, icon, signAndEditExecutable, executableName, legalTrademarks } = build.win;

module.exports = {
  appId: build.appId,
  productName: build.productName,
  copyright: build.copyright,
  artifactName: build.artifactName,
  directories: { output: "release/desktop" },
  // Only the bridge reads the latest.yml that this makes.
  publish: { ...build.publish, url: `${build.publish.url}desktop/` },
  npmRebuild: false,
  win: { target, icon, signAndEditExecutable, executableName, legalTrademarks },
  nsis: { ...build.nsis, include: "build/tauri-installer.nsh", packElevateHelper: false },
};
