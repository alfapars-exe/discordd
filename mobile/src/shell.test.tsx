import { AppState } from 'react-native';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { usePreferencesStore } from '../../client/src/stores/preferencesStore';
import { useUIStore } from '../../client/src/stores/uiStore';
import { message, openChannel, push, signIn, Socket, user } from '../test/app';
import { navigation } from './navigation';
import { press } from './account/testHelp';

const fromBob = (id: string, channelId: string) =>
  push('message_create', {
    ...message(id, 'selam'),
    channel_id: channelId,
    user_id: 'u2',
    author: { ...user, id: 'u2', username: 'bob', display_name: 'Bob' },
  });

test('the tabs count what is unread, unless that is switched off', async () => {
  await signIn();
  await screen.findByTestId('channel-genel');
  expect(screen.queryByText('1+')).toBeNull();
  await fromBob('n1', 'c2');
  expect(await screen.findByText('1+')).toBeTruthy();
  await fromBob('n2', 'c2');
  expect(await screen.findByText('2+')).toBeTruthy();
  const shown = usePreferencesStore.getState().data;
  await act(async () =>
    usePreferencesStore.setState({ data: { ...shown, notifications: { unreadBadge: false } } }),
  );
  expect(screen.queryByText('2+')).toBeNull();
});

test('one page at a time: the bar changes places, back returns to where one was', async () => {
  await signIn();
  await openChannel();
  expect(useUIStore.getState().destination.channelId).toBe('c1');
  await act(async () => navigation.goBack());
  expect(useUIStore.getState().destination.channelId).not.toBe('c1');
  for (const [tab, name] of [
    ['tab-messages', 'Messages'],
    ['tab-inbox', 'Inbox'],
    ['tab-you', 'You'],
  ]) {
    await press(tab);
    await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe(name));
  }
  // The same channel asked for twice is still one page.
  const server = { serverId: 's1', serverName: 'Ev', serverIconUrl: null };
  await act(async () => useUIStore.getState().openTab('c1', 'text', 'genel', server));
  await act(async () => useUIStore.getState().openTab('c1', 'text', 'genel', server));
  expect(navigation.getRootState()?.routes.map((route) => route.name)).toEqual(['Tabs', 'Chat']);
});

test('coming back to the app connects again without a new sign-in', async () => {
  const listen = jest.spyOn(AppState, 'addEventListener');
  await signIn();
  await screen.findByTestId('channel-genel');
  const old = Socket.last;
  const change = (state: 'background' | 'active') =>
    act(async () => {
      for (const [name, handler] of listen.mock.calls) if (name === 'change') handler(state);
    });
  await change('background');
  await act(async () => {
    old.readyState = 3;
    (old.onclose as unknown as (event: object) => void)({ code: 1006, wasClean: false });
  });
  await change('active');
  await waitFor(() => expect(Socket.last).not.toBe(old));
  expect(screen.queryByTestId('login-name')).toBeNull();
  await fireEvent.press(screen.getByTestId('channel-genel'));
  expect(await screen.findByText('merhaba')).toBeTruthy();
});
