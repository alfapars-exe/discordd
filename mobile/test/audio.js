/* eslint-env jest */
// The package's own stand-in; nothing is played.
const mock = jest.requireActual('react-native-audio-api/mock');
mock.AudioManager.disableSessionManagement ??= () => {};
module.exports = mock;
