// TypeScript files that are imported as ".js", as in metro.config.js.
const { resolver } = require('@react-native/jest-preset/jest-preset');
const resolve = require(resolver);

module.exports = (request, options) => {
  try {
    return resolve(request, options);
  } catch (error) {
    if (!/^\.{1,2}\/.*\.js$/.test(request)) throw error;
    return resolve(request.slice(0, -3), options);
  }
};
