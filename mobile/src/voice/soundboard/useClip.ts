import { useEffect, useRef, useState } from 'react';
import { decodeAudioFile, renderClipToWav } from '../../../../client/src/utils/wavEncode';
import { pickFiles } from '../../client/pick';
import { moveEnd, type Range } from './range';

type Sound = { file: File; buffer: AudioBuffer; total: number; bars: number[] };
const BARS = 56;

/** The loudness of the file in even parts, from 0 to 1; a few samples of each are enough. */
function loudness(buffer: AudioBuffer) {
  const samples = buffer.getChannelData(0);
  const part = samples.length / BARS;
  const stride = Math.max(1, Math.floor(part / 200));
  const peaks = Array.from({ length: BARS }, (_, bar) => {
    let peak = 0;
    for (let i = Math.floor(bar * part); i < (bar + 1) * part; i += stride) {
      peak = Math.max(peak, Math.abs(samples[i] ?? 0));
    }
    return peak;
  });
  const highest = Math.max(...peaks) || 1;
  return peaks.map((peak) => peak / highest);
}

/** A file being chosen, cut to at most `max` milliseconds and listened to. */
export function useClip(max: number, volume: () => number) {
  const [sound, setSound] = useState<Sound>();
  const [range, setRange] = useState<Range>({ start: 0, end: 0 });
  const [reading, setReading] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [problem, setProblem] = useState<'unreadable' | 'silent'>();
  const player = useRef<{ context: AudioContext; source: AudioBufferSourceNode }>(undefined);
  const choice = useRef(0);

  const stop = () => {
    const now = player.current;
    player.current = undefined;
    setPlaying(false);
    if (!now) return;
    now.source.onended = null;
    now.source.stop();
    void now.context.close();
  };
  useEffect(
    () => () => {
      choice.current++;
      stop();
    },
    [],
  );

  /** Answers with the file once it could be read. */
  const choose = async () => {
    const mine = ++choice.current;
    setProblem(undefined);
    try {
      const [file] = await pickFiles();
      if (!file || mine !== choice.current) return;
      stop();
      setSound(undefined);
      setReading(true);
      const buffer = await decodeAudioFile(file);
      if (mine !== choice.current) return;
      const total = Math.floor(buffer.duration * 1000);
      if (!(total > 0)) throw new Error('empty audio');
      setSound({ file, buffer, total, bars: loudness(buffer) });
      setRange({ start: 0, end: Math.min(total, max) });
      return file;
    } catch {
      if (mine === choice.current) setProblem('unreadable');
    } finally {
      if (mine === choice.current) setReading(false);
    }
  };

  const move = (edge: keyof Range, at: number) => {
    if (!sound) return;
    stop();
    setRange((now) => moveEnd(now, edge, at, { total: sound.total, max }));
  };

  const togglePlay = () => {
    if (playing) return stop();
    if (!sound) return;
    const level = volume();
    setProblem(level > 0 ? undefined : 'silent');
    if (level <= 0) return;
    const context = new AudioContext();
    const gain = context.createGain();
    gain.gain.value = level;
    gain.connect(context.destination);
    const source = context.createBufferSource();
    source.buffer = sound.buffer;
    source.connect(gain);
    source.onended = stop;
    source.start(0, range.start / 1000, (range.end - range.start) / 1000);
    player.current = { context, source };
    setPlaying(true);
  };

  return {
    file: sound?.file,
    total: sound?.total ?? 0,
    bars: sound?.bars ?? [],
    ...range,
    reading,
    playing,
    problem,
    choose,
    move,
    stop,
    togglePlay,
    /** The kept part as the WAV file the server wants. */
    render: () => renderClipToWav(sound!.file, range.start, range.end),
  };
}

export type Clip = ReturnType<typeof useClip>;
