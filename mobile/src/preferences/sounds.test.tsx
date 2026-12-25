import { act, screen, waitFor } from '@testing-library/react-native';
import { AudioContext } from 'react-native-audio-api';
import '../client/audio';
import { message, openChannel, push, signIn, user } from '../../test/app';
import { navigation } from '../navigation';
import { openSettings, turn } from '../account/testHelp';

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
  await act(async () => new Promise((done) => setTimeout(done, 300)));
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
