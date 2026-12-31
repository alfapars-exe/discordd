import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { countEmoji, frequentEmoji } from './frequentEmoji';
import { linesOf } from './emoji';
import { message, openChannel, server, signIn } from '../../test/app';

const custom = { id: '0123456789abcdef', name: 'kedi', animated: false };
const cellsOf = (keys: string[], query = '') => {
  const servers = [{ id: 's1', name: 'Ev', emojis: [custom] }] as never;
  const lines = linesOf(servers, query, 8, (id) => id, keys);
  return lines.flatMap((line) =>
    'cells' in line && line.key.startsWith('frequent') ? line.cells.map(({ key }) => key) : [],
  );
};

afterEach(() => localStorage.clear());

test('the emoji used most, in the text or as a reaction, come first next time', async () => {
  server.answers['GET /servers/s1/channels/c1/messages'] = {
    messages: [
      message('m1', 'merhaba'),
      { ...message('m2', 'pasta'), reactions: [{ emoji: '🎂', count: 1, users: ['u2'] }] },
    ],
    has_more: false,
  };
  await signIn();
  await openChannel();
  await fireEvent.press(screen.getByTestId('open-expressions'));
  await screen.findByTestId('emoji-grinning');
  expect(screen.queryByText('Sık Kullanılanlar')).toBeNull();
  await fireEvent.press(screen.getByTestId('emoji-grinning'));
  await fireEvent.press(screen.getByTestId('reaction-🎂'));
  await fireEvent(screen.getByTestId('message-row-m2'), 'longPress');
  await fireEvent.press(await screen.findByTestId('message-reaction'));
  await fireEvent.press(await screen.findByTestId('quick-🙏'));
  await act(async () => countEmoji('🙏'));

  await fireEvent(screen.getByTestId('message-row-m2'), 'longPress');
  await fireEvent.press(await screen.findByTestId('message-reaction'));
  expect(await screen.findByText('Sık Kullanılanlar')).toBeTruthy();
  expect(screen.getAllByTestId(/^frequent-/).map(({ props }) => props.testID)).toEqual([
    'frequent-🙏',
    'frequent-🎂',
    'frequent-😀',
  ]);
  await fireEvent.changeText(screen.getAllByTestId('emoji-search').at(-1)!, 'grin');
  await waitFor(() => expect(screen.queryByText('Sık Kullanılanlar')).toBeNull());
});

test('each account has its own list, of which only what the reader still has is shown', () => {
  const as = (id: string) => useAuthStore.setState({ user: { id } as never });
  as('u1');
  countEmoji('👍🏽');
  countEmoji('<:kedi:0123456789abcdef>');
  countEmoji('<:gitti:fedcba9876543210>');
  expect(cellsOf(frequentEmoji())).toEqual([custom.id, '👍🏽']);
  expect(cellsOf(frequentEmoji(), 'kedi')).toEqual([]);
  as('u2');
  expect(frequentEmoji()).toEqual([]);
  localStorage.setItem('chat.frequentEmoji.u2', '{broken');
  expect(frequentEmoji()).toEqual([]);
});

test('the list stays small and keeps the latest', () => {
  useAuthStore.setState({ user: { id: 'u1' } as never });
  for (let at = 0; at < 60; at++) countEmoji(`e${at}`);
  expect(frequentEmoji()).toHaveLength(40);
  expect(frequentEmoji()[0]).toBe('e59');
});
