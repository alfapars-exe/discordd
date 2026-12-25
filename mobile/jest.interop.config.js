// The web client's own key handling next to the phone's: nothing in the
// client's crypto folder is replaced here.
const config = require('./jest.config.js');

module.exports = {
  ...config,
  testPathIgnorePatterns: [],
  testMatch: ['**/*.interop.test.ts'],
  testTimeout: 60000,
  moduleNameMapper: Object.fromEntries(
    Object.entries(config.moduleNameMapper).filter(
      ([, file]) => !file.includes('/src/client/crypto/'),
    ),
  ),
};
