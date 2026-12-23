// The launcher for scripts that stop a server the way an operator or a
// service manager does instead of killing it: tools/ctrlrun.rs, built with
// rustc on first use. Pass its path to harness.mjs as
// `open(exe, port, { wrap })`; then `h.proc().stdin` takes "break"
// (CTRL_BREAK_EVENT), "c" (CTRL_C_EVENT), "close" (CTRL_CLOSE_EVENT, with
// CTRLRUN_PTY=1 in the server's environment) or "kill", one per line, and
// the launcher's exit code is the server's.
//
// The binary is named after a hash of its source, so a changed source never
// reuses an old build and two worktrees with different sources never share
// one. Several scripts may start together: each builds to a name of its own
// and renames it into place; whoever loses the rename uses the winner's
// file. CTRLRUN_DIR overrides the directory (the default is shared, under
// the system's temporary directory).
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export function ctrlrun() {
  const source = fileURLToPath(new URL("./tools/ctrlrun.rs", import.meta.url));
  const hash = createHash("sha256").update(readFileSync(source)).digest("hex").slice(0, 12);
  const toolDir = process.env.CTRLRUN_DIR || join(tmpdir(), "hichat-parity-ctrlrun");
  const launcher = join(toolDir, `ctrlrun-${hash}.exe`);
  if (existsSync(launcher)) return launcher;
  mkdirSync(toolDir, { recursive: true });
  const stem = `ctrlrun-${hash}.${process.pid}.${Math.random().toString(36).slice(2, 10)}`;
  const temp = join(toolDir, `${stem}.exe`);
  const b = spawnSync("rustc", ["-O", "--edition", "2024", "-C", "debuginfo=0", source, "-o", temp], { cwd: toolDir, encoding: "utf8" });
  const cleanup = () => { for (const f of [temp, join(toolDir, `${stem}.pdb`)]) rmSync(f, { force: true }); };
  if (b.status !== 0) {
    cleanup();
    // A concurrent builder may have finished meanwhile.
    if (existsSync(launcher)) return launcher;
    throw new Error(`ctrlrun build: ${b.stderr}`);
  }
  try {
    renameSync(temp, launcher);
  } catch (e) {
    // Another script renamed its build into place first (EPERM or EEXIST
    // on Windows while the file is in use): theirs is the same source.
    if (!existsSync(launcher)) { cleanup(); throw e; }
  }
  cleanup();
  return launcher;
}
