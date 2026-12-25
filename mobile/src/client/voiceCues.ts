/** Stands in for client/src/utils/voiceCues.ts: the cues are in the app itself. */
import type { BaseAudioContext } from 'react-native-audio-api';

export const VOICE_SOUND_ASSETS = {
  join: require('../../../client/src/assets/voice-sounds/join.m4a'),
  leave: require('../../../client/src/assets/voice-sounds/leave.m4a'),
  streamStart: require('../../../client/src/assets/voice-sounds/streamStart.m4a'),
  streamStop: require('../../../client/src/assets/voice-sounds/streamStop.m4a'),
  watchStart: require('../../../client/src/assets/voice-sounds/watchStart.m4a'),
};

export const loadVoiceCue = (context: BaseAudioContext, asset: number) =>
  context.decodeAudioData(asset);
