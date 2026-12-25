// The same resolution as metro.config.js.
const { inRust } = require('./metro.config.js');
const crypto = Object.fromEntries(
  inRust.map((name) => [
    `^\\.\\.?/(.*/)?${name}(\\.js)?$`,
    `<rootDir>/src/client/crypto/${name}.ts`,
  ]),
);

module.exports = {
  preset: '@react-native/jest-preset',
  roots: ['<rootDir>/src'],
  setupFiles: ['<rootDir>/test/setup.ts'],
  resolver: '<rootDir>/test/resolver.js',
  // The shared stores keep timers running for as long as the app lives.
  forceExit: true,
  modulePaths: ['<rootDir>/node_modules'],
  testPathIgnorePatterns: ['\\.interop\\.test\\.'],
  moduleNameMapper: {
    // Key handling that runs in Rust on a phone.
    ...crypto,
    '/NativeVault$': '<rootDir>/test/vault.js',
    '\\?(url|worker)': '<rootDir>/test/empty.js',
    '^@capacitor/core$': '<rootDir>/src/client/capacitor.ts',
    '^@capacitor/app$': '<rootDir>/src/client/capacitorApp.ts',
    '^@capacitor/status-bar$': '<rootDir>/src/client/capacitorStatusBar.ts',
    '^react-native-blob-util$': '<rootDir>/test/blobUtil.js',
    '^react-native-image-picker$': '<rootDir>/test/pickers.js',
    '^@react-native-documents/picker$': '<rootDir>/test/pickers.js',
    '^react-native-nitro-modules$': '<rootDir>/test/empty.js',
    '^react-native-quick-crypto$': '<rootDir>/test/crypto.js',
    '^@react-native-clipboard/clipboard$':
      '@react-native-clipboard/clipboard/jest/clipboard-mock.js',
    '/client/src/i18n$': '<rootDir>/src/client/i18n.ts',
    '/i18n$': '<rootDir>/src/client/i18n.ts',
    '/voiceCues$': '<rootDir>/src/client/voiceCues.ts',
    '^react-native-audio-api$': '<rootDir>/test/audio.js',
    '^react-native-video$': '<rootDir>/test/video.js',
    '^@react-native-community/netinfo$': '@react-native-community/netinfo/jest/netinfo-mock.js',
    '/microphonePipeline$': '<rootDir>/src/client/microphonePipeline.ts',
    '/captureOwnedMicrophone$': '<rootDir>/src/client/captureOwnedMicrophone.ts',
    '/MicrophoneTrackProcessor$': '<rootDir>/src/client/MicrophoneTrackProcessor.ts',
    '/nativePlugins$': '<rootDir>/src/client/nativePlugins.ts',
    '/mediaEncryption$': '<rootDir>/src/client/mediaEncryption.ts',
    '^@livekit/react-native$': '<rootDir>/test/livekit.js',
    '^@livekit/react-native-webrtc$': '<rootDir>/test/webrtc.js',
  },
  transform: {
    '\\.m4a$': require.resolve('@react-native/jest-preset/jest/assetFileTransformer.js'),
    '\\.[jt]sx?$': [
      'babel-jest',
      {
        configFile: require.resolve('./babel.config.js'),
        plugins: ['@babel/plugin-transform-dynamic-import'],
      },
    ],
  },
  transformIgnorePatterns: [
    'node_modules/(?!((jest-)?react-native|@react-native(-community)?|@react-navigation|@noble|livekit-client|test-renderer|idb)/|react-native)',
  ],
};
