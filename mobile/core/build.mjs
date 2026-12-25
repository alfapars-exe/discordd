/**
 * Builds the key vault for a phone.
 *   node build.mjs android <NDK folder> <output folder> <ABI>...
 *   node build.mjs ios            (makes ios/HiChatCore.xcframework)
 * Gradle and the Podfile call this.
 */
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readdirSync, rmSync } from 'node:fs';
import { join } from 'node:path';

const here = import.meta.dirname;
const [system, ...rest] = process.argv.slice(2);
// The processor's own AES where there is one; it is asked at run time.
const hardware = '--cfg aes_armv8 --cfg polyval_armv8';
const run = (program, args, env) =>
  execFileSync(program, args, { cwd: here, stdio: 'inherit', env: { ...process.env, ...env } });

function build(target, env) {
  run('rustup', ['target', 'add', target]);
  run('cargo', ['build', '--release', '--locked', '--lib', '--target', target], env);
  return join(here, 'target', target, 'release');
}

if (system === 'android') {
  const [ndk, output, ...abis] = rest;
  const targets = {
    'arm64-v8a': 'aarch64-linux-android',
    'armeabi-v7a': 'armv7-linux-androideabi',
    x86: 'i686-linux-android',
    x86_64: 'x86_64-linux-android',
  };
  const prebuilt = join(ndk, 'toolchains/llvm/prebuilt');
  const [host] = readdirSync(prebuilt).filter((name) => !name.startsWith('.'));
  const clang = join(prebuilt, host, 'bin', process.platform === 'win32' ? 'clang.exe' : 'clang');
  rmSync(output, { recursive: true, force: true });
  for (const abi of abis) {
    const target = targets[abi];
    if (!target) throw new Error(`No key vault for ${abi}`);
    const name = target.toUpperCase().replaceAll('-', '_');
    const folder = build(target, {
      [`CARGO_TARGET_${name}_LINKER`]: clang,
      // Android 7, the oldest version the app supports.
      [`CARGO_TARGET_${name}_RUSTFLAGS`]: `${hardware} -Clink-arg=--target=${target.replace(
        'armv7',
        'armv7a',
      )}24`,
    });
    mkdirSync(join(output, abi), { recursive: true });
    copyFileSync(
      join(folder, 'libhichat_mobile_core.so'),
      join(output, abi, 'libhichat_mobile_core.so'),
    );
  }
} else if (system === 'ios') {
  const library = 'libhichat_mobile_core.a';
  const flags = { RUSTFLAGS: hardware };
  const phone = join(build('aarch64-apple-ios', flags), library);
  const simulators = ['aarch64-apple-ios-sim', 'x86_64-apple-ios'].map((target) =>
    join(build(target, flags), library),
  );
  const both = join(here, 'target', 'simulator');
  mkdirSync(both, { recursive: true });
  run('lipo', ['-create', ...simulators, '-output', join(both, library)]);
  const framework = join(here, 'ios/HiChatCore.xcframework');
  rmSync(framework, { recursive: true, force: true });
  run('xcodebuild', [
    '-create-xcframework',
    ...['-library', phone, '-library', join(both, library)],
    ...['-output', framework],
  ]);
} else {
  throw new Error('android or ios?');
}
