/**
 * Copies one folder out of an Electron app.asar (no dependency on @electron/asar).
 *
 *   node scripts/bench/extract-asar-dir.cjs <app.asar> <folder-inside> <out-dir>
 *   e.g. ... e2e/.tmp/baseline-2.11.133/resources/app.asar client/dist e2e/.tmp/dist-2.11.133
 *
 * Used so a benchmark shell (Tauri spike) loads byte-identical renderer files
 * to the measured Electron build, without rebuilding the client.
 */
const fs = require('node:fs');
const path = require('node:path');

const [asarFile, inside, outDir] = process.argv.slice(2);
if (!asarFile || !inside || !outDir) throw Error('usage: extract-asar-dir.cjs <app.asar> <folder-inside> <out-dir>');

const fd = fs.openSync(asarFile, 'r');
const sizeBuf = Buffer.alloc(8);
fs.readSync(fd, sizeBuf, 0, 8, 0);
const headerSize = sizeBuf.readUInt32LE(4);
const headerBuf = Buffer.alloc(headerSize);
fs.readSync(fd, headerBuf, 0, headerSize, 8);
const header = JSON.parse(headerBuf.subarray(8, 8 + headerBuf.readUInt32LE(4)).toString('utf8'));
const dataStart = 8 + headerSize;

let node = header;
for (const part of inside.split('/').filter(Boolean)) {
  node = node.files?.[part];
  if (!node) throw Error(`${inside} not found in archive`);
}

let count = 0;
function copy(entry, rel) {
  for (const [name, child] of Object.entries(entry.files || {})) {
    const relPath = path.join(rel, name);
    const target = path.join(outDir, relPath);
    if (child.files) { copy(child, relPath); continue; }
    fs.mkdirSync(path.dirname(target), { recursive: true });
    if (child.unpacked) {
      fs.copyFileSync(path.join(`${asarFile}.unpacked`, inside, relPath), target);
    } else {
      const size = Number(child.size);
      const buf = Buffer.alloc(size);
      if (size) fs.readSync(fd, buf, 0, size, dataStart + Number(child.offset));
      fs.writeFileSync(target, buf);
    }
    count += 1;
  }
}
copy(node, '');
fs.closeSync(fd);
console.log(`extracted ${count} files to ${outDir}`);
