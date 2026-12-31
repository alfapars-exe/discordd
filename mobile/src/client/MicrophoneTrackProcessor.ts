import type { AudioProcessorOptions, LocalAudioTrack, Track, TrackProcessor } from 'livekit-client';
import type { MicrophonePipeline } from '../../../client/src/audio/microphonePipeline';
import type { MicrophoneSettings } from '../../../client/src/audio/microphoneSettings';
import { registerMicrophonePipeline } from '../../../client/src/audio/pipelineStatus';
import { phoneConstraints } from './captureOwnedMicrophone';
import { createMicrophonePipeline } from './microphonePipeline';

/** Stands in for client/src/audio/MicrophoneTrackProcessor.ts, without Web Audio. */
export class MicrophoneTrackProcessor
  implements TrackProcessor<Track.Kind.Audio, AudioProcessorOptions>
{
  name = 'hichat-microphone-pipeline';
  processedTrack?: MediaStreamTrack;
  pipeline?: MicrophonePipeline;
  private readonly abort = new AbortController();
  private unregister?: () => void;
  private readonly recorded: string;
  private settings: MicrophoneSettings;
  private readonly localTrack: LocalAudioTrack;

  constructor(settings: MicrophoneSettings, localTrack: LocalAudioTrack) {
    this.settings = settings;
    this.localTrack = localTrack;
    this.recorded = JSON.stringify(phoneConstraints(settings));
  }

  /** A phone cannot change its filters while it records: it has to start again. */
  needsCapture(settings: MicrophoneSettings) {
    return JSON.stringify(phoneConstraints(settings)) !== this.recorded;
  }

  async init({ track }: AudioProcessorOptions) {
    this.pipeline = await createMicrophonePipeline(track, this.settings, {
      signal: this.abort.signal,
    });
    this.processedTrack = this.pipeline.processedTrack;
    this.processedTrack.enabled = !this.localTrack.isMuted;
  }

  activate() {
    if (this.pipeline) this.unregister ??= registerMicrophonePipeline(this.pipeline, 'call');
  }

  async update(settings: MicrophoneSettings) {
    this.settings = settings;
    await this.pipeline?.update(settings);
  }

  async restart(options: AudioProcessorOptions) {
    const active = !!this.unregister;
    await this.close();
    await this.init(options);
    if (active) this.activate();
  }

  cancel() {
    this.abort.abort();
  }

  async destroy() {
    this.abort.abort();
    await this.close();
  }

  private async close() {
    this.unregister?.();
    this.unregister = undefined;
    await this.pipeline?.dispose();
    this.pipeline = undefined;
    this.processedTrack = undefined;
  }
}
