// The launcher for scripts that stop a server the way an operator or a
// service manager does instead of killing it: tools/ctrlrun.rs, built with
// rustc on first use (and again when the source is newer). Pass its path to
// harness.mjs as `open(exe, port, { wrap })`; then `h.proc().stdin` takes
// "break" (CTRL_BREAK_EVENT), "c" (CTRL_C_EVENT) or "kill", one per line,
// and the launcher's exit code is the server's.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export function ctrlrun() {
  const source = fileURLToPath(new URL("./tools/ctrlrun.rs", import.meta.url));
  const toolDir = join(tmpdir(), "hichat-parity-ctrlrun");
  const launcher = join(toolDir, "ctrlrun.exe");
  if (!existsSync(launcher) || statSync(launcher).mtimeMs < statSync(source).mtimeMs) {
    mkdirSync(toolDir, { recursive: true });
    const b = spawnSync("rustc", ["-O", "--edition", "2024", source, "-o", launcher], { cwd: toolDir, encoding: "utf8" });
    if (b.status !== 0) throw new Error(`ctrlrun build: ${b.stderr}`);
  }
  return launcher;
}
