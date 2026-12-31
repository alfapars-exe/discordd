const env = require.resolve('./tools/babel-import-meta-env');

module.exports = {
  presets: ['module:@react-native/babel-preset'],
  plugins: [env],
};
