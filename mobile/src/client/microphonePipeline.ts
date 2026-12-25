import {
  desiredEngine,
  type MicrophoneSettings,
} from '../../../client/src/audio/microphoneSettings';
import type { MicrophoneStatus } from '../../../client/src/audio/pipelineStatus';
import type {
  MicrophonePipeline,
  PipelineOptions,
} from '../../../client/src/audio/microphonePipeline';

/**
 * Stands in for client/src/audio/microphonePipeline.ts, which filters the
 * microphone in audio worklets. The phone does that while recording, so the
 * track passes through; there is no gate, no gain and no meter.
 */
export async function createMicrophonePipeline(
  sourceTrack: MediaStreamTrack,
  settings: MicrophoneSettings,
  options: PipelineOptions = {},
): Promise<MicrophonePipeline> {
  const listeners = new Set<(status: MicrophoneStatus) => void>();
  const describe = (now: MicrophoneSettings): MicrophoneStatus => {
    const requested = desiredEngine(now);
    return {
      requestedEngine: requested,
      activeEngine: requested === 'none' ? 'none' : 'webrtc',
      phase: 'ready',
      sampleRate: 48000,
      gateAvailable: false,
      gateEnabled: false,
      gainAvailable: false,
      inputDb: -120,
      outputDb: -120,
      gateOpen: true,
    };
  };
  const cancelled = () => new DOMException('Microphone operation cancelled', 'AbortError');
  let status = describe(settings);
  let disposed = false;
  if (options.signal?.aborted) throw cancelled();
  return {
    processedTrack: sourceTrack,
    async update(next) {
      if (disposed || options.signal?.aborted) throw cancelled();
      status = describe(next);
      listeners.forEach((listener) => listener(status));
    },
    getStatus: () => status,
    subscribe(listener) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    // The track belongs to whoever opened the microphone.
    async dispose() {
      disposed = true;
      listeners.clear();
    },
  };
}
