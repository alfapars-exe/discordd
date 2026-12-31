import { existsSync, readFileSync } from 'node:fs';
import { Platform } from 'react-native';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import BlobUtil from 'react-native-blob-util';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useEmojiStore } from '../../../client/src/stores/emojiStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { message, openChannel, push, server, signIn } from '../../test/app';
import { encryptFile } from '../client/crypto/fileEncryption';
import Classifier from './NativeClassifier';

jest.mock('./NativeClassifier', () => ({
  __esModule: true,
  default: {
    classify: jest.fn(),
    classifyFrame: jest.fn(),
    videoInfo: jest.fn(),
    classifyVideoFrame: jest.fn(),
  },
}));

const { classify, classifyFrame, videoInfo, classifyVideoFrame } = Classifier as unknown as Record<
  'classify' | 'classifyFrame' | 'videoInfo' | 'classifyVideoFrame',
  jest.Mock
>;
const web = BlobUtil as unknown as {
  answer: (request: { url: string }) => { status: number; bytes: Uint8Array };
};
const chunk = (type: string, content: string) => {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(content.length);
  return Buffer.concat([length, Buffer.from(type + content), Buffer.alloc(4)]);
};
const png = (says: string, ...more: Buffer[]) =>
  Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', 'x'.repeat(13)),
    ...more,
    chunk('IDAT', says),
    chunk('IEND', ''),
  ]);
/** As many frames of one pixel as asked for. */
const gif = (frames: number) =>
  Buffer.concat([
    Buffer.from('GIF89a\x01\x00\x01\x00\x00\x00\x00', 'latin1'),
    ...Array(frames).fill(Buffer.from([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 1, 0, 0])),
    Buffer.from([0x3b]),
  ]);
/** The same as a WebP. */
const webp = (frames: number) => {
  const part = (type: string, content: Buffer) => {
    const length = Buffer.alloc(4);
    length.writeUInt32LE(content.length);
    return Buffer.concat([Buffer.from(type), length, content]);
  };
  const content = Buffer.concat([
    Buffer.from('WEBP'),
    part('VP8X', Buffer.from([2, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
    part('ANIM', Buffer.alloc(6)),
    ...Array(frames).fill(part('ANMF', Buffer.alloc(16))),
  ]);
  return part('RIFF', content);
};
const CLEAN = { sexual: 0.01, disturbing: [0.01, 0.01, 0.98] };

/** What lies on the server, what was asked for, and what the models were given. */
let files: Record<string, Buffer>;
let asked: string[];
let seen: string[];
/** What the models say of a picture that holds this word. */
let verdicts: Record<string, typeof CLEAN>;
/** What they say of a frame, by its number or second; null if it cannot be decoded. */
let frame: (at: number) => typeof CLEAN | null;
/** What was asked of each frame, without the path. */
let frames: number[][];

const defaults = web.answer;
beforeEach(async () => {
  server.answers['GET /users/me/media-label'] = { annotation: null };
  files = {};
  asked = [];
  seen = [];
  verdicts = { clean: CLEAN };
  web.answer = ({ url }) => {
    asked.push(url);
    const bytes = files[url.replace(/^.*\/api\/uploads\//, '')];
    return bytes ? { status: 200, bytes } : { status: 404, bytes: new Uint8Array() };
  };
  classify.mockReset().mockImplementation(async (path: string) => {
    seen.push(path);
    const content = readFileSync(path, 'latin1');
    const word = Object.keys(verdicts).find((one) => content.includes(one));
    if (!word) throw new Error('E_PICTURE');
    return verdicts[word];
  });
  frame = () => CLEAN;
  frames = [];
  const look = async (path: string, at: number, ...expected: number[]) => {
    expect(existsSync(path)).toBe(true);
    seen.push(path);
    frames.push([at, ...expected]);
    const said = frame(at);
    if (!said) throw new Error('E_PICTURE');
    return said;
  };
  classifyFrame.mockReset().mockImplementation(look);
  classifyVideoFrame.mockReset().mockImplementation(look);
  videoInfo.mockReset().mockImplementation(async (path: string) => {
    seen.push(path);
    return { duration: 8, width: 640, height: 360 };
  });
  await signIn();
  await openChannel();
});
afterEach(() => {
  web.answer = defaults;
  usePreferencesStore.setState({ data: {} });
  useE2EEStore.setState({ localDeviceId: null });
  jest.restoreAllMocks();
});

let count = 0;
/** Another person's message; every one has files of its own, as on the server. */
const theirs = async (bytes: Record<string, Buffer>, more: object = {}, about: object = {}) => {
  count += 1;
  const attachments = Object.entries(bytes).map(([name, content]) => {
    files[`${count}-${name}`] = content;
    return {
      id: `a${count}-${name}`,
      filename: name,
      file_url: `/api/uploads/${count}-${name}`,
      file_size: content.length,
      mime_type: 'image/png',
      ...about,
    };
  });
  await push('message_create', {
    ...message(`p${count}`, ''),
    user_id: 'u2',
    author: { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null },
    attachments,
    ...more,
  });
};
const waits = async () => {
  expect(await screen.findByTestId('reveal-media')).toBeTruthy();
  expect(screen.queryByTestId('picture-a.png')).toBeNull();
};
const prefer = (privacy: object) =>
  act(async () => usePreferencesStore.setState((s) => ({ data: { ...s.data, privacy } })));

test('a picture both models clear is shown, and its copy is deleted', async () => {
  await theirs({ 'a.png': png('clean') });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  expect(screen.queryByTestId('reveal-media')).toBeNull();
  expect(seen).toHaveLength(1);
  expect(existsSync(seen[0]!)).toBe(false);
});

test('each kind follows its own setting, with the thresholds of the web', async () => {
  // Uncertain about sexual, sure about disturbing content.
  verdicts.maybe = { ...CLEAN, sexual: 0.11 };
  await prefer({ sensitiveMedia: { channels: 'block' }, disturbingMedia: { channels: 'blur' } });
  await theirs({ 'a.png': png('maybe') });
  await waitFor(() => expect(seen).toHaveLength(1));
  await waitFor(() => expect(existsSync(seen[0]!)).toBe(false));
  expect(screen.queryByTestId('picture-a.png')).toBeNull();
  expect(screen.queryByTestId('reveal-media')).toBeNull();
  await prefer({ sensitiveMedia: { channels: 'show' }, disturbingMedia: { channels: 'block' } });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  // The verdict is remembered.
  expect(seen).toHaveLength(1);

  await prefer({ sensitiveMedia: { channels: 'show' }, disturbingMedia: { channels: 'blur' } });
  verdicts.bad = { sexual: 0, disturbing: [0.06, 0, 0.94] };
  await theirs({ 'b.png': png('bad') });
  await waitFor(() => expect(seen).toHaveLength(2));
  expect(await screen.findByTestId('reveal-media')).toBeTruthy();
  expect(screen.queryByTestId('picture-b.png')).toBeNull();
});

test('without the second model only the first kind is cleared', async () => {
  verdicts.half = { sexual: 0, disturbing: [] };
  await theirs({ 'a.png': png('half') });
  await waitFor(() => expect(seen).toHaveLength(1));
  await waits();
  await prefer({ disturbingMedia: { channels: 'show' } });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
});

test('a picture that cannot be looked at stays hidden, until another try or a tap', async () => {
  await theirs({ 'a.png': png('unreadable') });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  await waits();
  expect(existsSync(seen[0]!)).toBe(false);
  verdicts.unreadable = CLEAN;
  await fireEvent.press(screen.getByTestId('analyse-again'));
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();

  await theirs({ 'b.png': png('broken') });
  await screen.findByTestId('analyse-again');
  await fireEvent.press(screen.getByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-b.png')).toBeTruthy();
});

test('a look that never ends counts as failed', async () => {
  const timers = jest.spyOn(globalThis, 'setTimeout');
  classify.mockReturnValue(new Promise(() => {}));
  await theirs({ 'a.png': png('clean') });
  await waitFor(() => expect(classify).toHaveBeenCalled());
  expect(screen.queryByTestId('analyse-again')).toBeNull();
  await act(async () =>
    (timers.mock.calls.find(([, time]) => time === 45_000)![0] as () => void)(),
  );
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  await waits();
});

test('an emoji in the text and one in a reaction are looked at too', async () => {
  const [calm, wild] = ['a'.repeat(16), 'b'.repeat(16)];
  files[`emojis/${calm}.png`] = png('clean');
  verdicts.wild = { ...CLEAN, sexual: 0.9 };
  files[`emojis/${wild}.png`] = png('wild');
  useEmojiStore.setState({
    byId: { [calm!]: { name: 'kedi' }, [wild!]: { name: 'kedi' } } as never,
  });
  const reaction = (id: string) => ({ emoji: `<:${id}>`, count: 1, users: ['u2'] });
  await theirs({}, { content: `bak <:kedi:${calm}>`, reactions: [calm, wild].map(reaction) });
  // In the text and in the reaction; the other keeps its name instead.
  await waitFor(() => expect(screen.getAllByLabelText(':kedi:')).toHaveLength(2));
  await waitFor(() => expect(asked.some((url) => url.includes(wild))).toBe(true));
  await act(async () => new Promise((done) => setTimeout(done, 200)));
  expect(screen.getAllByLabelText(':kedi:')).toHaveLength(2);
});

test('numbers that make no sense clear nothing', async () => {
  verdicts.odd = { sexual: NaN, disturbing: CLEAN.disturbing };
  await theirs({ 'a.png': png('odd') });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  await waits();
});

test('an animation called a picture never reaches the models', async () => {
  await theirs({ 'a.png': png('clean', chunk('acTL', '12345678')) });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  await waits();
  await theirs({ 'b.png': Buffer.from('GIF89a clean') });
  await waitFor(() => expect(screen.getAllByTestId('analyse-again')).toHaveLength(2));
  expect(seen).toEqual([]);
});

const GIF = { mime_type: 'image/gif' };
const MP4 = { mime_type: 'video/mp4' };
const deleted = () => expect(seen.some((path) => existsSync(path))).toBe(false);

test('a short animation is shown once every frame of it is cleared', async () => {
  await theirs({ 'a.gif': gif(2) }, {}, GIF);
  expect(await screen.findByTestId('picture-a.gif')).toBeTruthy();
  expect(screen.getByText(/2 karenin 2 tanesi/)).toBeTruthy();
  expect(frames).toEqual([
    [0, 2, 1, 1],
    [1, 2, 1, 1],
  ]);
  deleted();

  frame = (at) => (at === 1 ? { ...CLEAN, sexual: 0.9 } : CLEAN);
  await theirs({ 'b.gif': gif(5) }, {}, GIF);
  expect(await screen.findByText(/5 karenin 5 tanesi/)).toBeTruthy();
  expect(screen.getByTestId('reveal-media')).toBeTruthy();
  expect(screen.queryByTestId('picture-b.gif')).toBeNull();
});

test('five clean frames do not clear a longer animation', async () => {
  await theirs({ 'a.gif': gif(9) }, {}, GIF);
  expect(await screen.findByText(/9 karenin 5 tanesi/)).toBeTruthy();
  expect(frames.map(([at]) => at)).toEqual([0, 2, 4, 6, 8]);
  expect(screen.getByTestId('reveal-media')).toBeTruthy();
  expect(screen.queryByTestId('picture-a.gif')).toBeNull();
  await fireEvent.press(screen.getByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-a.gif')).toBeTruthy();
  expect(screen.getByText(/9 karenin 5 tanesi/)).toBeTruthy();
});

test('an animation with a frame that cannot be decoded stays hidden', async () => {
  frame = (at) => (at === 1 ? null : CLEAN);
  await theirs({ 'a.gif': gif(3) }, {}, GIF);
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  expect(screen.queryByTestId('picture-a.gif')).toBeNull();
  expect(frames).toHaveLength(2);
  deleted();
});

test('Android looks at the frames of a GIF and a WebP', async () => {
  jest.replaceProperty(Platform, 'OS', 'android');
  await theirs({ 'a.gif': gif(2) }, {}, GIF);
  expect(await screen.findByTestId('picture-a.gif')).toBeTruthy();
  await theirs({ 'b.webp': webp(3) }, {}, { mime_type: 'image/webp' });
  expect(await screen.findByTestId('picture-b.webp')).toBeTruthy();
  expect(frames).toEqual([
    [0, 2, 1, 1],
    [1, 2, 1, 1],
    [0, 3, 1, 1],
    [1, 3, 1, 1],
    [2, 3, 1, 1],
  ]);
  deleted();
});

test('Android cannot decode the frames of a moving PNG, so it stays hidden there', async () => {
  jest.replaceProperty(Platform, 'OS', 'android');
  const size = '\0\0\0\x01';
  const frameControl = chunk('fcTL', `${size}${size}${size}\0\0\0\0\0\0\0\0`.padEnd(26, '\0'));
  const moving = Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', `${size}${size}`.padEnd(13, '\0')),
    chunk('acTL', '\0\0\0\x02\0\0\0\0'),
    frameControl,
    chunk('IDAT', 'clean'),
    frameControl,
    chunk('fdAT', 'clean'),
    chunk('IEND', ''),
  ]);
  await theirs({ 'b.png': moving });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  expect(frames).toEqual([]);

  // The same file is looked at where that is possible.
  jest.replaceProperty(Platform, 'OS', 'ios');
  await fireEvent.press(screen.getByTestId('analyse-again'));
  expect(await screen.findByTestId('picture-b.png')).toBeTruthy();
  expect(frames).toHaveLength(2);
});

test('a video is looked at in five places, but never cleared', async () => {
  await theirs({ 'a.mp4': Buffer.from('video') }, {}, MP4);
  expect(await screen.findByText(/8 saniyelik videoda 5 kare/)).toBeTruthy();
  expect(frames).toEqual([0, 1.99975, 3.9995, 5.99925, 7.999].map((at) => [at, 640, 360]));
  expect(screen.getByTestId('reveal-media')).toBeTruthy();
  expect(seen.every((path) => path.endsWith('/video.mp4'))).toBe(true);
  deleted();
});

test('a clean picture beside a video does not clear both', async () => {
  files['x.png'] = png('clean');
  files['x.mp4'] = Buffer.from('video');
  await theirs(
    {},
    {
      attachments: ['png', 'mp4'].map((kind) => ({
        id: kind,
        filename: `x.${kind}`,
        file_url: `/api/uploads/x.${kind}`,
        file_size: 5,
        mime_type: kind === 'png' ? 'image/png' : 'video/mp4',
      })),
    },
  );
  expect(await screen.findByText(/8 saniyelik videoda 5 kare/)).toBeTruthy();
  expect(screen.queryByTestId('picture-x.png')).toBeNull();
});

test('a video that is too long, too large or unreadable stays hidden', async () => {
  const wrong = [
    { duration: 120.5, width: 640, height: 360 },
    { duration: 0, width: 640, height: 360 },
    { duration: NaN, width: 640, height: 360 },
    { duration: 8, width: 4000, height: 1001 },
    { duration: 8, width: 0, height: 360 },
  ];
  for (const about of wrong) videoInfo.mockResolvedValueOnce(about);
  for (const [at] of wrong.entries()) {
    await theirs({ 'a.mp4': Buffer.from('video') }, {}, MP4);
    await waitFor(() => expect(screen.getAllByTestId('analyse-again')).toHaveLength(at + 1));
  }
  expect(frames).toEqual([]);
  frame = (at) => (at > 5 ? null : CLEAN);
  await theirs({ 'a.mp4': Buffer.from('video') }, {}, MP4);
  await waitFor(() =>
    expect(screen.getAllByTestId('analyse-again')).toHaveLength(wrong.length + 1),
  );
  expect(frames).toHaveLength(4);
  deleted();
});

test('frames that take more than half a minute count as failed', async () => {
  let now = 1_000_000;
  frame = () => {
    now += 16_000;
    return CLEAN;
  };
  jest.spyOn(Date, 'now').mockImplementation(() => now);
  await theirs({ 'a.gif': gif(2) }, {}, GIF);
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  expect(frames).toHaveLength(2);
  expect(screen.queryByTestId('picture-a.gif')).toBeNull();
});

test('an iPhone does not fetch a video in a format it cannot decode', async () => {
  await theirs({ 'a.webm': Buffer.from('video') }, {}, { mime_type: 'video/webm' });
  await screen.findByTestId('reveal-media');
  await act(async () => new Promise((done) => setTimeout(done, 300)));
  expect(asked).toEqual([]);
  jest.replaceProperty(Platform, 'OS', 'android');
  await theirs({ 'b.webm': Buffer.from('video') }, {}, { mime_type: 'video/webm' });
  expect((await screen.findAllByText(/8 saniyelik videoda 5 kare/)).length).toBeGreaterThan(0);
  expect(seen[0]!.endsWith('/video.webm')).toBe(true);
});

/** Files of one encrypted message, in the given types. */
const sealed = async (some: Record<string, [type: string, content: Buffer]>) => {
  const keys: object[] = [];
  const bytes: Record<string, Buffer> = {};
  for (const [name, [type, content]] of Object.entries(some)) {
    const file = new File([new Uint8Array(content)], name, { type });
    const { encryptedBlob, meta } = await encryptFile(file);
    keys.push(meta);
    bytes[`${name}.bin`] = Buffer.from(await encryptedBlob.arrayBuffer());
  }
  await theirs(
    bytes,
    { encryption_version: 1, content: '', e2ee_file_keys: keys },
    { mime_type: 'application/octet-stream' },
  );
};
const VIDEO: [string, Buffer] = ['video/mp4', Buffer.from('video')];

test('an encrypted video waits hidden, and its decrypted copy is deleted', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  await sealed({ 'a.avi': VIDEO });
  expect(await screen.findByText(/8 saniyelik videoda 5 kare/)).toBeTruthy();
  expect(screen.queryByText('a.avi')).toBeNull();
  expect(seen.every((path) => path.endsWith('/video.mp4'))).toBe(true);
  deleted();
  await fireEvent.press(screen.getByTestId('reveal-media'));
  expect(await screen.findByText('a.avi')).toBeTruthy();

  frame = () => null;
  await sealed({ 'b.mp4': VIDEO });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  expect(screen.queryByText('b.mp4')).toBeNull();
  deleted();
});

test('a clean picture sent with an encrypted video stays hidden with it', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  await sealed({ 'a.png': ['image/png', png('clean')], 'a.mp4': VIDEO });
  expect(await screen.findByText(/8 saniyelik videoda 5 kare/)).toBeTruthy();
  await waits();
  expect(screen.queryByText('a.mp4')).toBeNull();
  deleted();
});

test('an encrypted file called a picture or video waits even if it cannot be decoded', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  await sealed({ 'a.mov': ['video/quicktime', Buffer.from('video')] });
  expect(await screen.findByTestId('reveal-media')).toBeTruthy();
  await sealed({ 'b.svg': ['image/svg+xml', Buffer.from('<svg/>')] });
  await waitFor(() => expect(screen.getAllByTestId('reveal-media')).toHaveLength(2));
  await sealed({ 'c.pdf': ['application/pdf', Buffer.from('text')] });
  expect(await screen.findByText('c.pdf')).toBeTruthy();
  expect(asked).toEqual([]);
});

test('the decrypted copy of an animation is deleted, also on failure', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  await sealed({ 'a.gif': ['image/gif', gif(2)] });
  expect(await screen.findByTestId('picture-a.gif')).toBeTruthy();
  frame = () => null;
  await sealed({ 'b.gif': ['image/gif', gif(3)] });
  expect(await screen.findByTestId('analyse-again')).toBeTruthy();
  expect(new Set(seen).size).toBe(2);
  deleted();
});

test('one clean picture does not clear what stands beside it', async () => {
  verdicts.bad = { ...CLEAN, sexual: 0.9 };
  await theirs({ 'a.png': png('clean'), 'b.png': png('bad') });
  await waitFor(() => expect(seen).toHaveLength(2));
  await waits();
  expect(screen.queryByTestId('picture-b.png')).toBeNull();
});

test('nothing is fetched to look at it from another place, or that could not be cleared', async () => {
  const clean = { 'a.png': png('clean') };
  await theirs({}, { content: 'https://static.klipy.com/ii/a.gif' });
  await theirs({}, { content: 'https://example.com/page' });
  await theirs(clean, {}, { file_url: 'https://example.com/api/uploads/a.png' });
  await theirs(clean, {}, { file_url: '/api/uploads/../servers' });
  await theirs(clean, {}, { mime_type: 'video/quicktime' });
  await theirs(clean, {}, { file_size: 12 * 1024 * 1024 + 1 });
  await theirs(Object.fromEntries([1, 2, 3, 4, 5].map((name) => [`${name}.png`, png('clean')])));
  await waitFor(() => expect(screen.getAllByTestId('reveal-media').length).toBeGreaterThan(4));
  // Until every label is known, nothing would be looked at anyway.
  await act(async () => new Promise((done) => setTimeout(done, 300)));
  expect(screen.queryByTestId('picture-a.png')).toBeNull();
  expect(asked).toEqual([]);
  expect(seen).toEqual([]);
});

test('an encrypted picture is looked at once it is decrypted, on this device only', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  const file = new File([png('clean')], 'a.png', { type: 'image/png' });
  const { encryptedBlob, meta } = await encryptFile(file);
  const sealed = Buffer.from(await encryptedBlob.arrayBuffer());
  expect(sealed.includes('clean')).toBe(false);
  await theirs(
    { 'sealed.bin': sealed },
    { encryption_version: 1, content: '', e2ee_file_keys: [meta] },
    { mime_type: 'application/octet-stream' },
  );
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  expect(seen).toHaveLength(1);
  expect(existsSync(seen[0]!)).toBe(false);
  expect(asked.every((url) => url.endsWith('-sealed.bin'))).toBe(true);
});

test('where everything may be shown, nothing is looked at', async () => {
  await prefer({ sensitiveMedia: { channels: 'show' }, disturbingMedia: { channels: 'show' } });
  await theirs({ 'a.png': png('clean') });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  expect(seen).toEqual([]);
});

test('a tap while it is looked at does not hold for another try', async () => {
  const ends: (() => void)[] = [];
  classify.mockImplementation(
    () => new Promise((_, fail) => ends.push(() => fail(new Error('E_PICTURE')))),
  );
  await theirs({ 'a.png': png('clean') });
  await waitFor(() => expect(ends).toHaveLength(1));
  await fireEvent.press(screen.getByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  await act(async () => ends[0]!());
  await fireEvent.press(await screen.findByTestId('analyse-again'));
  await waitFor(() => expect(ends).toHaveLength(2));
  await waits();
});
