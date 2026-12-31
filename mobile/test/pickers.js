/* eslint-env jest */
// The pickers of pictures and files; a test sets what the person chose.
module.exports = {
  launchImageLibrary: jest.fn(async () => ({ didCancel: true })),
  launchCamera: jest.fn(async () => ({ didCancel: true })),
  pick: jest.fn(async () => []),
  keepLocalCopy: jest.fn(async () => []),
  isErrorWithCode: () => false,
  errorCodes: {},
};
