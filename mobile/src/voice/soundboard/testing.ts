/** What the tests of the clips share: a file to pick and audio that ends when told. */
import { fireEvent, screen } from '@testing-library/react-native';
import { keepLocalCopy, pick } from '@react-native-documents/picker';
import BlobUtil from 'react-native-blob-util';

type Source = { onended: (() => void) | null; stop: () => void; start: jest.Mock };
export const played: Source[] = [];

/** The sound a file is read as: a quiet first half and a loud second one. */
export function decodeAs(seconds: number) {
  const rate = 1000;
  const samples = Float32Array.from({ length: seconds * rate }, (_, at) =>
    at < (seconds * rate) / 2 ? 0.1 : 1,
  );
  const buffer = {
    duration: seconds,
    length: samples.length,
    sampleRate: rate,
    numberOfChannels: 1,
    getChannelData: () => samples,
  };
  const node = () => ({ connect: jest.fn(), gain: { value: 1 } });
  const source = () => {
    const one = { ...node(), onended: null, start: jest.fn(), stop: jest.fn() };
    played.push(one);
    return one;
  };
  class Context {
    destination = {};
    decodeAudioData = async (bytes: ArrayBuffer) => {
      if (!bytes.byteLength) throw new Error('not audio');
      return buffer;
    };
    createGain = node;
    createBufferSource = source;
    close = async () => {};
  }
  class Offline extends Context {
    constructor(
      readonly numberOfChannels: number,
      readonly length: number,
      readonly sampleRate: number,
    ) {
      super();
    }
    createBufferSource = () => ({ ...node(), start: jest.fn() } as never);
    startRendering = async () => ({
      numberOfChannels: this.numberOfChannels,
      length: this.length,
      sampleRate: this.sampleRate,
      getChannelData: () => new Float32Array(this.length),
    });
  }
  const real = { AudioContext: globalThis.AudioContext, Offline: globalThis.OfflineAudioContext };
  Object.assign(globalThis, { AudioContext: Context, OfflineAudioContext: Offline });
  played.length = 0;
  return () =>
    Object.assign(globalThis, {
      AudioContext: real.AudioContext,
      OfflineAudioContext: real.Offline,
    });
}

/** Chooses a file with this content in the open form. */
export async function pickSound(name: string, content = 'sound') {
  const uri = `file:///picked/${name}`;
  jest
    .mocked(pick)
    .mockResolvedValueOnce([{ uri, name, type: 'audio/mpeg', size: content.length } as never]);
  jest
    .mocked(keepLocalCopy)
    .mockResolvedValueOnce([{ status: 'success', sourceUri: uri, localUri: uri }] as never);
  jest.spyOn(BlobUtil.fs, 'read').mockResolvedValue(new TextEncoder().encode(content) as never);
  await fireEvent.press(await screen.findByTestId('clip-choose'));
}

/** The fields of the form a request carried. */
export function fields(form: unknown): Record<string, unknown> {
  const parts = (form as { getParts(): { fieldName: string; string?: string }[] }).getParts();
  return Object.fromEntries(parts.map((part) => [part.fieldName, part.string ?? part]));
}
