/**
 * Puts both picture models, and the licences they are shared under, into a folder:
 *   node build.mjs <folder>
 */
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { convert } from './convert.mjs';

const [, , target] = process.argv;
if (!target) throw new Error('Name a folder');
const web = join(import.meta.dirname, '../../client/public/media-classifier');
const disturbing = readFileSync(join(web, 'v2/model.onnx'));
if (disturbing.length < 1e6) throw new Error('model.onnx is missing: run git lfs pull');

mkdirSync(target, { recursive: true });
writeFileSync(join(target, 'sexual.onnx'), convert());
writeFileSync(join(target, 'disturbing.onnx'), disturbing);
copyFileSync(join(web, 'v1/LICENSE'), join(target, 'NSFWJS-LICENSE'));
for (const name of [
  'NOTICE.md',
  'SWIFTFORMER-LICENSE',
  'ONNX-RUNTIME-LICENSE',
  'ONNX-ThirdPartyNotices.txt',
]) {
  copyFileSync(join(web, 'v2', name), join(target, name));
}
