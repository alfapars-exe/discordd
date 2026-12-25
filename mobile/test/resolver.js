// The same rules as in metro.config.js for the shared client code.
const path = require('node:path');
const { resolver } = require('@react-native/jest-preset/jest-preset');
const resolve = require(resolver);

const app = path.join(__dirname, '..');
const shared = path.join(app, '../client/src');

module.exports = (request, options) => {
  // Its packages come from this app, so that there is one React and one zustand.
  if (!/^[./]|^\w:/.test(request) && options.basedir.startsWith(shared)) {
    options = { ...options, basedir: app };
  }
  try {
    return resolve(request, options);
  } catch (error) {
    // TypeScript files are imported as ".js" in places.
    if (!/^\.{1,2}\/.*\.js$/.test(request)) throw error;
    return resolve(request.slice(0, -3), options);
  }
};
