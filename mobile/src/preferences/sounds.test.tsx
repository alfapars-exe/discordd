import { act, screen, waitFor } from '@testing-library/react-native';
import { AudioContext } from 'react-native-audio-api';
import '../client/audio';
import { message, openChannel, push, signIn, user } from '../../test/app';
import { navigation } from '../navigation';
import { openSettings, press, turn } from '../account/testHelp';
import { changes, choose as pick, storePreferences } from './testing';
import { useAuthStore } from '../../../client/src/stores/authStore';

const wait = (ms: number) => act(async () => new Promise((done) => setTimeout(done, ms)));
const tones = jest.spyOn(AudioContext.prototype, 'createOscillator');
const other = { ...user, id: 'u2', username: 'bob', display_name: 'Bob' };
let count = 0;
/** A message of someone else: how many tones it made. */
async function tonesOf(channelId: string) {
  tones.mockClear();
  const id = `n${++count}`;
  await push('message_create', {
    ...message(id, 'selam'),
    channel_id: channelId,
    user_id: 'u2',
    author: other,
  });
  await wait(300);
  return tones.mock.calls.length;
}
async function choose(name: string, on: boolean) {
  await openSettings('notifications');
  await screen.findByTestId(`notify-${name}`);
  await turn(`notify-${name}`, on);
  await waitFor(() => expect(screen.getByTestId(`notify-${name}`).props.value).toBe(on));
  await act(async () => navigation.goBack());
}

test('a new message sounds as chosen: elsewhere, in the open channel, or not at all', async () => {
  await signIn();
  expect(await tonesOf('c2')).toBeGreaterThan(0);
  await openChannel();
  await choose('currentChannelSound', false);
  expect(await tonesOf('c1')).toBe(0);
  expect(await tonesOf('c2')).toBeGreaterThan(0);
  await choose('currentChannelSound', true);
  expect(await tonesOf('c1')).toBeGreaterThan(0);

  await choose('messageSound', false);
  expect(await tonesOf('c2')).toBe(0);
  await choose('messageSound', true);
  await choose('muteAllSounds', true);
  expect(await tonesOf('c2')).toBe(0);
  await choose('muteAllSounds', false);
  expect(await tonesOf('c2')).toBeGreaterThan(0);
});

/** The notes made since the last question. */
const notes = () => {
  const made = tones.mock.results.map(({ value }) => value);
  tones.mockClear();
  return made;
};

test('a sound pack changes how messages sound, and stays chosen', async () => {
  storePreferences();
  await signIn();
  await tonesOf('c2');
  expect(notes().map((note) => note.type)).toEqual(['sine', 'sine']);
  await openSettings('notifications');
  await pick('notify-soundPack', 'soft');
  await tonesOf('c2');
  expect(notes().map((note) => note.type)).toEqual(['triangle', 'triangle']);
  await pick('notify-soundPack', 'minimal');
  expect(await tonesOf('c2')).toBe(1);
  const sentChoices = await changes();
  expect(sentChoices[0]).toMatchObject({ notifications: { soundPack: 'minimal' } });
});

test('each sound pack can be heard, and the choice is there again after signing in anew', async () => {
  storePreferences({ notifications: { messageSound: false } });
  await signIn();
  await openSettings('notifications');
  const heard = async () => {
    notes();
    await press('notify-soundPack-preview');
    await wait(300);
    return notes().map((note) => [note.type, note.frequency.value]);
  };
  // Heard on purpose, so also where messages make no sound.
  expect(await heard()).toEqual([
    ['sine', 900],
    ['sine', 1000],
  ]);
  await pick('notify-soundPack', 'minimal');
  expect(await heard()).toEqual([['sine', 760]]);
  await pick('notify-soundPack', 'soft');
  const soft = [
    ['triangle', 720],
    ['triangle', 720],
  ];
  expect(await heard()).toEqual(soft);
  await turn('notify-muteAllSounds', true);
  expect(await screen.findByTestId('notify-soundPack-preview')).toBeDisabled();
  expect(await heard()).toEqual([]);
  await turn('notify-muteAllSounds', false);

  const kept = (await changes()).at(-1)!;
  expect(kept).toMatchObject({ notifications: { soundPack: 'soft' } });
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
  await screen.unmount();
  localStorage.clear();
  storePreferences(kept);
  await signIn();
  await openSettings('notifications');
  await waitFor(async () => expect(await heard()).toEqual(soft));
}, 15_000);

test('a call rings as chosen until it is accepted or declined', async () => {
  await signIn();
  const call = (id: string) =>
    push('p2p_call_initiate', {
      id,
      caller_id: 'u2',
      caller_username: 'bob',
      caller_display_name: 'Bob',
      caller_avatar: null,
      receiver_id: user.id,
      receiver_username: user.username,
      receiver_display_name: null,
      receiver_avatar: null,
      call_type: 'voice',
      status: 'ringing',
      created_at: '2026-12-25T10:00:00Z',
    });
  notes();
  for (const answer of ['decline', 'accept']) {
    await call(answer);
    await screen.findByTestId('incoming-call');
    expect(notes()).toHaveLength(2);
    // It goes on by itself.
    await wait(2100);
    expect(notes()).toHaveLength(2);
    await press(`incoming-${answer}`);
    if (answer === 'accept') await push('p2p_call_accept', { call_id: answer });
    await waitFor(() => expect(screen.queryByTestId('incoming-call')).toBeNull());
    notes();
    await wait(2100);
    expect(notes()).toHaveLength(0);
    if (answer === 'accept') await push('p2p_call_end', { call_id: answer });
  }
  await choose('incomingCallSound', false);
  await call('quiet');
  await screen.findByTestId('incoming-call');
  expect(notes()).toHaveLength(0);
  await press('incoming-decline');
  await choose('incomingCallSound', true);
}, 15_000);
