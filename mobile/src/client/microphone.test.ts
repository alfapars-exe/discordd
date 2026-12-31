import { captureOwnedMicrophone } from '../../../client/src/audio/captureOwnedMicrophone';
import { MicrophoneTrackProcessor } from '../../../client/src/audio/MicrophoneTrackProcessor';
import { getActiveCallPipeline } from '../../../client/src/audio/pipelineStatus';
import type { MicrophoneSettings } from '../../../client/src/audio/microphoneSettings';

const settings: MicrophoneSettings = {
  noiseReduction: true,
  noiseReductionEngine: 'rnnoise',
  noiseSuppressionLevel: 'medium',
  micSensitivity: 50,
  inputVolume: 100,
  deepfilterSuppression: 70,
  micProfile: 'konusma',
  inputDevice: 'chosen on another computer',
} as MicrophoneSettings;

const track = { enabled: true, readyState: 'live', stop: jest.fn() };
const getUserMedia = jest.fn(async (_wanted: MediaStreamConstraints) => ({
  getAudioTracks: () => [track],
  getTracks: () => [track],
}));
beforeEach(() => {
  jest.clearAllMocks();
  Object.defineProperty(navigator, 'mediaDevices', { value: { getUserMedia }, configurable: true });
});

test('stops the microphone when the call is over before it opened', async () => {
  let current = true;
  getUserMedia.mockImplementationOnce(async () => {
    current = false;
    return { getAudioTracks: () => [track], getTracks: () => [track] };
  });
  await expect(captureOwnedMicrophone(settings, () => current)).rejects.toThrow('Obsolete');
  expect(track.stop).toHaveBeenCalled();
  // The phone's own noise reduction, whichever one was chosen, and its own microphone.
  const { audio } = getUserMedia.mock.calls[0][0];
  expect(audio).toMatchObject({ noiseSuppression: true, echoCancellation: true });
  expect(audio).not.toHaveProperty('deviceId');
});

test('hands on the recorded track and leaves it to its owner', async () => {
  const processor = new MicrophoneTrackProcessor(settings, { isMuted: true } as never);
  await processor.init({ track } as never);
  expect(processor.processedTrack).toBe(track);
  expect(track.enabled).toBe(false);
  processor.activate();
  expect(getActiveCallPipeline()?.getStatus()).toMatchObject({
    activeEngine: 'webrtc',
    gateAvailable: false,
  });
  await processor.destroy();
  expect(getActiveCallPipeline()).toBeNull();
  expect(track.stop).not.toHaveBeenCalled();
});

test('asks for a new recording only when the filters change', () => {
  const processor = new MicrophoneTrackProcessor(settings, { isMuted: false } as never);
  expect(processor.needsCapture({ ...settings, inputVolume: 50 })).toBe(false);
  expect(processor.needsCapture({ ...settings, noiseReductionEngine: 'dtln' })).toBe(false);
  expect(processor.needsCapture({ ...settings, noiseReduction: false })).toBe(true);
});
