/**
 * Stands in for client/src/audio/microphonePipeline.ts, which filters the
 * microphone in audio worklets. Calls are not part of the phone app yet, so
 * this fails loudly instead of sending unfiltered sound.
 */
export function createMicrophonePipeline(): Promise<never> {
  return Promise.reject(new Error('Calls are not available in the phone app yet'));
}
