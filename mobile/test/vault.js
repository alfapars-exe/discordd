// The native Vault module, answered by the same Rust code built for this
// computer (cargo build --example vault). Each call is a new process, so
// everything these tests do also survives the end of the app.
const { spawnSync } = require('node:child_process');
const { mkdtempSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const path = require('node:path');

const program = path.join(__dirname, '../core/target/debug/examples/vault');
const folder = mkdtempSync(path.join(tmpdir(), 'hichat-vault-'));
process.on('exit', () => rmSync(folder, { recursive: true, force: true }));

function run(options, input) {
  const { status, stdout, stderr, error } = spawnSync(program, options, {
    input,
    encoding: 'utf8',
    windowsHide: true,
  });
  if (status !== 0) throw error ?? new Error(stderr);
  return stdout;
}

module.exports = {
  __esModule: true,
  default: {
    call: (name, input) => run([path.join(folder, name), '07'.repeat(32)], input),
    work: async (input) => run(['work'], input),
  },
};
