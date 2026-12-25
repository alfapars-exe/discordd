import { existsSync, readFileSync } from 'node:fs';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import BlobUtil from 'react-native-blob-util';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useEmojiStore } from '../../../client/src/stores/emojiStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { message, openChannel, push, server, signIn } from '../../test/app';
import { encryptFile } from '../client/crypto/fileEncryption';
import Classifier from './NativeClassifier';

jest.mock('./NativeClassifier', () => ({ __esModule: true, default: { classify: jest.fn() } }));

const classify = Classifier!.classify as jest.Mock;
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
const CLEAN = { sexual: 0.01, disturbing: [0.01, 0.01, 0.98] };

/** What lies on the server, what was asked for, and what the models were given. */
let files: Record<string, Buffer>;
let asked: string[];
let seen: string[];
/** What the models say of a picture that holds this word. */
let verdicts: Record<string, typeof CLEAN>;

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
  await theirs(clean, {}, { mime_type: 'video/mp4' });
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
