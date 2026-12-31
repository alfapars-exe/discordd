/**
 * `Audio` for the shared client code: received soundboard and entrance clips.
 * It plays one short file and has only what that code uses; pausing ends it.
 */
import { ensureFreshToken } from '../../../../client/src/api/client';
import { assetSource } from '../../client/assets';

class PhoneAudio {
  currentTime = 0;
  private level = 1;
  private run = 0;
  private ended = new Set<() => void>();
  private context?: AudioContext;
  private gain?: GainNode;
  private source?: AudioBufferSourceNode;

  constructor(private readonly url: string) {}

  get volume() {
    return this.level;
  }
  set volume(level: number) {
    this.level = level;
    if (this.gain) this.gain.gain.value = level;
  }

  async play() {
    this.pause();
    const mine = this.run;
    const stopped = () => {
      if (mine !== this.run) throw new DOMException('Stopped before it began', 'AbortError');
    };
    await ensureFreshToken();
    const { uri, headers } = assetSource(this.url);
    const response = await fetch(uri, { headers });
    if (!response.ok) throw new Error(`Failed to load audio: HTTP ${response.status}`);
    const bytes = await response.arrayBuffer();
    stopped();
    const context = new AudioContext();
    try {
      const buffer = await context.decodeAudioData(bytes);
      stopped();
      const gain = context.createGain();
      gain.gain.value = this.level;
      gain.connect(context.destination);
      const source = context.createBufferSource();
      source.buffer = buffer;
      source.connect(gain);
      source.onended = () => {
        this.pause();
        this.ended.forEach((tell) => tell());
      };
      source.start(0, this.currentTime);
      Object.assign(this, { context, gain, source });
    } catch (error) {
      void context.close();
      throw error;
    }
  }

  pause() {
    this.run++;
    const { source, context } = this;
    this.source = this.gain = this.context = undefined;
    if (!source) return;
    source.onended = null;
    source.stop();
    void context?.close();
  }

  // A file that cannot be played rejects play(); there is no "error" event.
  addEventListener(name: string, listener: () => void) {
    if (name === 'ended') this.ended.add(listener);
  }
  removeEventListener(_name: string, listener: () => void) {
    this.ended.delete(listener);
  }
  // How browsers are told to let go of the file; pause() has done that here.
  removeAttribute() {}
  load() {}
}

Object.assign(globalThis, { Audio: PhoneAudio });
