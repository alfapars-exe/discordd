const fs = require('fs');
const path = require('path');
const { getDefaultConfig, mergeConfig } = require('@react-native/metro-config');

// The app runs the web client's own stores, API and encryption code from
// ../client/src, unchanged. This file makes that code resolvable here.
const shared = path.resolve(__dirname, '../client/src');
// A few message formats the client shares with the desktop shell.
const contracts = path.resolve(__dirname, '../electron');
const here = path.join(__dirname, 'index.js');
const stand = (name) => path.join(__dirname, 'src/client', name);

/** Browser and Capacitor packages, answered by this app. */
const packages = {
  '@capacitor/core': stand('capacitor.ts'),
  '@capacitor/app': stand('capacitorApp.ts'),
  '@capacitor/status-bar': stand('capacitorStatusBar.ts'),
};
/** Key handling: on a phone the keys stay in Rust (see core/). */
const inRust = [
  'signalProtocol',
  'senderKeyProtocol',
  'keyStorage',
  'keyBackup',
  'legacyKeyArchive',
  'fileEncryption',
];
/** Client files that need the web bundler, Web Audio or a worker. */
const files = {
  [path.join(shared, 'i18n/index.ts')]: stand('i18n.ts'),
  [path.join(shared, 'utils/voiceCues.ts')]: stand('voiceCues.ts'),
  [path.join(shared, 'audio/microphonePipeline.ts')]: stand('microphonePipeline.ts'),
  [path.join(shared, 'audio/captureOwnedMicrophone.ts')]: stand('captureOwnedMicrophone.ts'),
  [path.join(shared, 'audio/MicrophoneTrackProcessor.ts')]: stand('MicrophoneTrackProcessor.ts'),
  [path.join(shared, 'utils/nativePlugins.ts')]: stand('nativePlugins.ts'),
  [path.join(shared, 'audio/mediaEncryption.ts')]: stand('mediaEncryption.ts'),
  ...Object.fromEntries(
    inRust.map((name) => [path.join(shared, `crypto/${name}.ts`), stand(`crypto/${name}.ts`)]),
  ),
};

function resolveRequest(context, name, platform) {
  if (packages[name]) return { type: 'sourceFile', filePath: packages[name] };
  const fromShared = [shared, contracts].some((folder) =>
    context.originModulePath.startsWith(folder + path.sep),
  );
  if (!fromShared) return replaced(context.resolveRequest(context, name, platform));
  // Vite's "?url" and "?worker" imports: no such files in this app.
  if (name.includes('?')) return { type: 'empty' };
  if (name.startsWith('.')) {
    // TypeScript files are imported as ".js" in places.
    const source = path.resolve(path.dirname(context.originModulePath), name);
    if (name.endsWith('.js') && !fs.existsSync(source)) name = name.slice(0, -3);
    return replaced(context.resolveRequest(context, name, platform));
  }
  // Packages come from this app, so that there is one React and one zustand.
  return context.resolveRequest({ ...context, originModulePath: here }, name, platform);
}

function replaced(found) {
  const other = found.type === 'sourceFile' && files[path.normalize(found.filePath)];
  return other ? { type: 'sourceFile', filePath: other } : found;
}

module.exports = mergeConfig(getDefaultConfig(__dirname), {
  watchFolders: [shared, contracts],
  resolver: { resolveRequest },
});
module.exports.inRust = inRust;
