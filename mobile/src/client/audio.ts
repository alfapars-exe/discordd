/** Web Audio for the shared client code: cues, clips and previews. */
import { AudioContext, AudioManager, OfflineAudioContext } from 'react-native-audio-api';

// The system's audio session belongs to the call, not to a short sound.
AudioManager.disableSessionManagement();
Object.assign(globalThis, { AudioContext, OfflineAudioContext });
