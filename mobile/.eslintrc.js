module.exports = {
  root: true,
  extends: '@react-native',
  ignorePatterns: ['build/', 'core/target/', 'android/', 'ios/'],
  // "void" marks a promise nobody waits for, as in the web client.
  rules: { 'no-void': 'off' },
};
