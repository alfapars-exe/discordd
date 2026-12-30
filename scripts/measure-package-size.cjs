/**
 * Install and bundle size baseline for a packaged desktop build.
 *
 * Usage:
 *   node scripts/measure-package-size.cjs --label baseline-2.11.133 \
 *     --app-dir e2e/.tmp/baseline-2.11.133 [--installer-bytes 165625337]
 *
 * Reads only local files. The renderer bundle is listed from app.asar's
 * header (no extraction). The installer size can be passed from the release
 * feed's latest.yml `size` so nothing has to be downloaded.
 */
const fs = require('node:fs');
const path = require('node:path');

const args = Object.fromEntries(process.argv.slice(2).reduce((pairs, value, index, all) => {
  if (value.startsWith('--')) pairs.push([value.slice(2), all[index + 1]]);
  return pairs;
}, []));
const label = args.label;
const appDir = path.resolve(args['app-dir'] || '');
const outDir = path.resolve(args.out || path.join(__dirname, '..', 'e2e', '.tmp', 'bench'));
if (!/^[a-z0-9.-]+$/.test(label || '')) throw Error('Use --label');
if (!fs.existsSync(appDir)) throw Error(`App dir not found: ${appDir}`);

const mb = (bytes) => Math.round((bytes / (1024 * 1024)) * 100) / 100;

function dirSize(dir) {
  let total = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    total += entry.isDirectory() ? dirSize(full) : fs.statSync(full).size;
  }
  return total;
}

/** Parses an asar archive header: { files: { name: { size } | { files } } }. */
function readAsarHeader(file) {
  const fd = fs.openSync(file, 'r');
  try {
    const sizeBuf = Buffer.alloc(8);
    fs.readSync(fd, sizeBuf, 0, 8, 0);
    const headerPickleSize = sizeBuf.readUInt32LE(4);
    const headerBuf = Buffer.alloc(headerPickleSize);
    fs.readSync(fd, headerBuf, 0, headerPickleSize, 8);
    const stringLength = headerBuf.readUInt32LE(4);
    return JSON.parse(headerBuf.subarray(8, 8 + stringLength).toString('utf8'));
  } finally {
    fs.closeSync(fd);
  }
}

function flatten(node, prefix = '', out = []) {
  for (const [name, child] of Object.entries(node.files || {})) {
    const p = prefix ? `${prefix}/${name}` : name;
    if (child.files) flatten(child, p, out);
    else out.push({ path: p, size: Number(child.size || 0), unpacked: !!child.unpacked });
  }
  return out;
}

const asarPath = path.join(appDir, 'resources', 'app.asar');
const files = fs.existsSync(asarPath) ? flatten(readAsarHeader(asarPath)) : [];
const renderer = files.filter((f) => /(^|\/)(client\/)?dist\/(assets\/)?/.test(f.path) && !f.path.includes('node_modules'));
const byExt = {};
for (const f of renderer) {
  const ext = path.extname(f.path).slice(1) || '(none)';
  byExt[ext] = (byExt[ext] || 0) + f.size;
}
const js = renderer.filter((f) => f.path.endsWith('.js'));
const entryJs = js.filter((f) => /\/index-[^/]+\.js$|\/vendor-[^/]+\.js$/.test(f.path));
const report = {
  label,
  appDir,
  measuredAt: new Date().toISOString(),
  installedMB: mb(dirSize(appDir)),
  installerMB: args['installer-bytes'] ? mb(Number(args['installer-bytes'])) : null,
  asarMB: fs.existsSync(asarPath) ? mb(fs.statSync(asarPath).size) : null,
  unpackedResourcesMB: fs.existsSync(path.join(appDir, 'resources', 'app.asar.unpacked')) ? mb(dirSize(path.join(appDir, 'resources', 'app.asar.unpacked'))) : null,
  renderer: {
    totalMB: mb(renderer.reduce((t, f) => t + f.size, 0)),
    fileCount: renderer.length,
    byExtensionMB: Object.fromEntries(Object.entries(byExt).sort((a, b) => b[1] - a[1]).map(([k, v]) => [k, mb(v)])),
    jsTotalMB: mb(js.reduce((t, f) => t + f.size, 0)),
    entryAndVendorJsMB: mb(entryJs.reduce((t, f) => t + f.size, 0)),
    largestFiles: [...renderer].sort((a, b) => b.size - a.size).slice(0, 15).map((f) => ({ path: f.path, MB: mb(f.size) })),
  },
  notes: [
    'Sizes are uncompressed bytes on disk; the web server may send JS compressed',
    'entryAndVendorJsMB is the JS a cold start must parse before lazy chunks',
  ],
};
fs.mkdirSync(outDir, { recursive: true });
const file = path.join(outDir, `size-${label}.json`);
fs.writeFileSync(file, `${JSON.stringify(report, null, 2)}\n`);
console.log(JSON.stringify({ installedMB: report.installedMB, installerMB: report.installerMB, asarMB: report.asarMB, renderer: { totalMB: report.renderer.totalMB, jsTotalMB: report.renderer.jsTotalMB, entryAndVendorJsMB: report.renderer.entryAndVendorJsMB } }));
console.log(`wrote ${file}`);
