import { LocalAudioTrack, Track } from 'livekit-client';
import {
  captureConstraints,
  desiredEngine,
  type MicrophoneSettings,
} from '../../../client/src/audio/microphoneSettings';

const obsolete = () => new DOMException('Obsolete microphone capture', 'AbortError');

/** What the phone filters itself; any noise reduction chosen means its own. */
export const phoneConstraints = (settings: MicrophoneSettings) =>
  captureConstraints(
    { ...settings, inputDevice: '' },
    desiredEngine(settings) === 'none' ? 'none' : 'webrtc',
  );

/** The phone's Web Audio cannot listen to a microphone, which LiveKit's check for silence needs. */
class PhoneMicrophone extends LocalAudioTrack {
  async checkForSilence() {
    return false;
  }
}

/** Stands in for client/src/audio/captureOwnedMicrophone.ts. */
export async function captureOwnedMicrophone(settings: MicrophoneSettings, current: () => boolean) {
  if (!current()) throw obsolete();
  const constraints = phoneConstraints(settings);
  const stream = await navigator.mediaDevices.getUserMedia({ audio: constraints, video: false });
  try {
    if (!current()) throw obsolete();
    const source = stream.getAudioTracks()[0];
    if (!source || source.readyState === 'ended') {
      throw new Error('Microphone returned no live source');
    }
    // Ours, so LiveKit does not open the microphone again by itself.
    const track = new PhoneMicrophone(source, constraints, true);
    track.source = Track.Source.Microphone;
    return { track, source };
  } catch (error) {
    stream.getTracks().forEach((track) => track.stop());
    throw error;
  }
}
