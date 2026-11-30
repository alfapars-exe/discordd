import assert from "node:assert/strict";
import path from "node:path";
import { _electron as electron } from "@playwright/test";

// Start the installer the way electron-updater's NsisUpdater does, as a detached
// child of HiChat.exe, and leave the app open so the installer has to close it.
// app.close() is deliberately not used: it would hide the race under test.
const [executablePath, profile, installer, installDir] = process.argv.slice(2);
for (const value of [executablePath, profile, installer, installDir]) assert.ok(path.isAbsolute(value));
const app = await electron.launch({ executablePath, args: [
  `--user-data-dir=${profile}`,
  "--host-resolver-rules=MAP huggingface.co ~NOTFOUND",
], timeout: 45000 });
const exited = new Promise(resolve => app.process().once("exit", () => resolve(true)));
const pid = await app.evaluate((_electron, [file, directory]) => {
  const { spawn } = process.getBuiltinModule("node:child_process");
  const child = spawn(file, ["--updated", "/S", "--force-run", `/D=${directory}`], { detached: true, stdio: "ignore" });
  child.unref();
  return child.pid;
}, [installer, installDir]).catch(error => {
  // The installer may close the app before its pid is returned; the caller
  // checks the installed version either way.
  console.log(`Application closed during start: ${error.message}`);
  return -1;
});
assert.ok(pid, "Installer did not start");
const closed = await Promise.race([exited, new Promise(resolve => setTimeout(() => resolve(false), 60000))]);
assert.ok(closed, "Installer did not close the running application");
console.log("Installer started from the running application and closed it");
process.exit(0);
