/**
 * Process-tree resource sampler for desktop benchmarks (Windows).
 *
 * Every number is scoped to one launched process tree: the root PID that the
 * benchmark started plus all of its descendants. Never sample by image name;
 * an installed copy of HiChat may be running on the same machine.
 *
 * The same sampler is meant for Electron (HiChat.exe children) and for a
 * later Tauri build (msedgewebview2.exe children), so it only uses OS
 * counters from Win32_Process, not Electron's app.getAppMetrics().
 *
 *   privateBytes   Win32_Process.PrivatePageCount (committed private memory)
 *   workingSet     Win32_Process.WorkingSetSize   (resident, includes shared pages)
 *   cpuTime100ns   KernelModeTime + UserModeTime
 */
const { execFileSync } = require('node:child_process');
const path = require('node:path');

/** Windows tools by absolute path, so a writable PATH entry cannot shadow them. */
const SYSTEM32 = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32');
const POWERSHELL = path.join(SYSTEM32, 'WindowsPowerShell', 'v1.0', 'powershell.exe');
const TASKKILL = path.join(SYSTEM32, 'taskkill.exe');

const QUERY = [
  '$ErrorActionPreference="Stop";',
  'Get-CimInstance Win32_Process |',
  'Select-Object ProcessId,ParentProcessId,Name,CommandLine,PrivatePageCount,WorkingSetSize,KernelModeTime,UserModeTime |',
  'ConvertTo-Json -Compress',
].join(' ');

function listProcesses() {
  const out = execFileSync(POWERSHELL, ['-NoProfile', '-NonInteractive', '-Command', QUERY], {
    encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, windowsHide: true,
  });
  const rows = JSON.parse(out);
  return Array.isArray(rows) ? rows : [rows];
}

/** All processes in the tree rooted at rootPid (root included). */
function treeOf(rows, rootPid) {
  const children = new Map();
  for (const row of rows) {
    if (row.ProcessId === row.ParentProcessId) continue;
    if (!children.has(row.ParentProcessId)) children.set(row.ParentProcessId, []);
    children.get(row.ParentProcessId).push(row);
  }
  const root = rows.find((row) => row.ProcessId === rootPid);
  if (!root) return [];
  // Playwright starts Electron through a cmd.exe, which is no part of the app.
  const found = root.Name === 'cmd.exe' ? [] : [root];
  const queue = [rootPid];
  const seen = new Set(queue);
  while (queue.length) {
    for (const child of children.get(queue.shift()) || []) {
      if (seen.has(child.ProcessId)) continue;
      seen.add(child.ProcessId);
      found.push(child);
      queue.push(child.ProcessId);
    }
  }
  return found;
}

/** One snapshot of the tree: totals plus a per-image breakdown. */
function sampleTree(rootPid) {
  const at = Date.now();
  const tree = treeOf(listProcesses(), rootPid);
  const sum = (key) => tree.reduce((total, row) => total + Number(row[key] || 0), 0);
  const byImage = {};
  for (const row of tree) {
    // Browser processes are told apart by what they do: gpu-process, renderer, ...
    const kind = / --type=([a-z-]+)/.exec(row.CommandLine || '')?.[1];
    const name = kind ? `${row.Name} ${kind}` : row.Name;
    const entry = byImage[name] || (byImage[name] = { count: 0, privateBytes: 0, workingSet: 0 });
    entry.count += 1;
    entry.privateBytes += Number(row.PrivatePageCount || 0);
    entry.workingSet += Number(row.WorkingSetSize || 0);
  }
  return {
    at,
    processCount: tree.length,
    privateBytes: sum('PrivatePageCount'),
    workingSet: sum('WorkingSetSize'),
    cpuTime100ns: sum('KernelModeTime') + sum('UserModeTime'),
    pids: tree.map((row) => row.ProcessId),
    byImage,
  };
}

/**
 * CPU between two samples as a percentage of ONE logical core. Processes
 * that exited between the samples make the delta slightly low; processes
 * that started contribute their whole lifetime. Both are rare once settled.
 */
function cpuPercent(first, last) {
  const wallMs = last.at - first.at;
  if (wallMs <= 0) return null;
  const cpuMs = (last.cpuTime100ns - first.cpuTime100ns) / 10_000;
  return Math.max(0, (cpuMs / wallMs) * 100);
}

module.exports = { POWERSHELL, TASKKILL, listProcesses, treeOf, sampleTree, cpuPercent };
