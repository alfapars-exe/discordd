// The native crypto module, answered by Node's own Web Crypto.
const { webcrypto } = require('node:crypto');

module.exports = {
  install() {
    Object.defineProperty(global, 'crypto', { value: webcrypto, configurable: true });
  },
};
