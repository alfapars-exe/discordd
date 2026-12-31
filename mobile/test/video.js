// react-native-video as a plain view: a test looks at its source and calls its handlers.
const { createElement, forwardRef } = require('react');
const { View } = require('react-native');
const Video = forwardRef((props, ref) => createElement(View, { ...props, ref }));
module.exports = { __esModule: true, default: Video };
