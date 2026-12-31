// react-native-blob-util over this computer's files. Downloads are answered
// by `BlobUtil.answer`, which a test sets.
const { mkdtempSync, rmSync } = require('node:fs');
const fs = require('node:fs/promises');
const { tmpdir } = require('node:os');
const path = require('node:path');

const folder = mkdtempSync(path.join(tmpdir(), 'hichat-files-')).replaceAll('\\', '/');
process.on('exit', () => rmSync(folder, { recursive: true, force: true }));

const BlobUtil = {
  saved: [],
  answer: () => ({ status: 404, bytes: new Uint8Array() }),
  fs: {
    dirs: { CacheDir: folder },
    unlink: (at) => fs.rm(at, { recursive: true }),
    mkdir: (at) => fs.mkdir(at, { recursive: true }),
    writeFile: (at, bytes) => fs.writeFile(at, bytes),
    async read(at, { position, length }) {
      return new Uint8Array(await fs.readFile(at)).slice(position, position + length);
    },
  },
  media: {
    copyToMediaStore: async (about, _collection, at) => {
      BlobUtil.saved.push({ ...about, content: await fs.readFile(at) });
    },
  },
  config: (options) => ({
    fetch(method, url, headers) {
      const run = async () => {
        const { status, bytes } = BlobUtil.answer({ method, url, headers });
        await fs.writeFile(options.path, bytes);
        return { info: () => ({ status, headers: {} }), path: () => options.path };
      };
      const task = run();
      task.progress = () => task;
      task.cancel = async () => {};
      return task;
    },
  }),
};
module.exports = { __esModule: true, default: BlobUtil };
