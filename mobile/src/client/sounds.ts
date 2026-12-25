/**
 * Stands in for client/src/utils/sounds.ts, which plays through Web Audio.
 * The phone app is silent until it has its own player.
 */
export type VoiceSoundEvent =
  | 'join'
  | 'leave'
  | 'streamStart'
  | 'streamStop'
  | 'watchStart'
  | 'watchStop'
  | 'mute'
  | 'unmute'
  | 'deafen'
  | 'undeafen';

const silent = () => {};
export const releaseAudioContextWhenIdle = silent;
export const prepareAudioContext = silent;
export const closeAudioContext = silent;
export const playToneAt = silent;
export const playVoiceEventSound: (event: VoiceSoundEvent) => void = silent;
export const playJoinSound = silent;
export const playLeaveSound = silent;
export const playWatchStartSound = silent;
export const playWatchStopSound = silent;
export const playNotificationSound = silent;
export const previewIncomingCallSound = silent;
