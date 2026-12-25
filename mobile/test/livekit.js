/* eslint-env jest */
/** Stands in for @livekit/react-native: what was asked of the phone's sound, and a plain view for video. */
const React = require('react');
const { View } = require('react-native');

const log = [];
const AudioSession = {
  outputs: ['speaker', 'earpiece'],
  configureAudio: async () => {},
  startAudioSession: async () => void log.push('start'),
  stopAudioSession: async () => void log.push('stop'),
  getAudioOutputs: async () => AudioSession.outputs,
  selectAudioOutput: async (id) => void log.push(`output ${id}`),
  showAudioRoutePicker: async () => void log.push('picker'),
};

module.exports = {
  log,
  AudioSession,
  AndroidAudioTypePresets: { communication: {}, media: {} },
  VideoTrack: ({ trackRef }) =>
    React.createElement(View, {
      testID: `video-${trackRef.participant.identity}-${trackRef.source}`,
    }),
  useTrackVolume: () => 0.4,
  registerGlobals: () => {},
};
