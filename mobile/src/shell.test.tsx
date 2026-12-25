import { AppState, BackHandler, Keyboard, StatusBar, StyleSheet } from 'react-native';
import * as safeArea from 'react-native-safe-area-context';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { Permissions } from '../../client/src/utils/permissions';
import { usePreferencesStore } from '../../client/src/stores/preferencesStore';
import { useUIStore } from '../../client/src/stores/uiStore';
import { message, openChannel, push, sent, server, signIn, Socket, user } from '../test/app';
import { navigation } from './navigation';
import { press } from './account/testHelp';
import { be } from './servers/testing';

jest.mock('@react-navigation/elements', () => ({
  ...jest.requireActual('@react-navigation/elements'),
  useHeaderHeight: () => 100,
}));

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

const page = () => navigation.getCurrentRoute();
const back = () => act(async () => navigation.goBack());
/** The nearest view around the message field that `test` is true of. */
function around(test: (props: Record<string, any>) => boolean) {
  let view = screen.getByTestId('composer').parent;
  while (view && !test(view.props)) view = view.parent;
  return view!;
}
const paddingOf = (props: Record<string, any>) => StyleSheet.flatten(props.style) ?? {};

test('the page of a channel carries its name and leads to the channels and the members', async () => {
  await signIn();
  await openChannel();
  expect(navigation.getCurrentOptions()).toMatchObject({ title: '# genel' });
  await press('chat-more');
  await press('chat-members');
  await waitFor(() =>
    expect(page()).toMatchObject({ name: 'Members', params: { serverId: 's1' } }),
  );
  await back();
  expect(page()?.name).toBe('Chat');
  await back();
  expect(await screen.findByTestId('channel-genel')).toBeTruthy();
});

test('what a server and a channel offer acts on that server and that channel', async () => {
  be(Permissions.Admin);
  server.answers['POST /servers/s1/channels/c1/mute'] = { message: 'ok' };
  await signIn();
  for (const [button, name] of [
    ['server-invite', 'InviteFriends'],
    ['server-members', 'Members'],
    ['server-settings', 'ServerSettings'],
  ]) {
    await press('server-menu');
    await press(button);
    await waitFor(() => expect(page()).toMatchObject({ name, params: { serverId: 's1' } }));
    await back();
  }
  await openChannel();
  const here = { serverId: 's1', channelId: 'c1' };
  await press('chat-search');
  await waitFor(() => expect(page()).toMatchObject({ name: 'Search', params: here }));
  await back();
  await press('chat-more');
  await press('chat-pins');
  await waitFor(() => expect(page()).toMatchObject({ name: 'Pins', params: here }));
  await back();
  await press('chat-more');
  await press('chat-channel');
  await press('channel-edit');
  await waitFor(() => expect(page()).toMatchObject({ name: 'ChannelSettings', params: here }));
  await back();
  await press('chat-more');
  await press('chat-channel');
  await press('channel-mute');
  await press('channel-mute-1h');
  await waitFor(() => expect(sent('POST', '/servers/s1/channels/c1/mute')).toHaveLength(1));
});

test('the back button of the phone goes back, and on the first page is left to the phone', async () => {
  type Handler = Parameters<typeof BackHandler.addEventListener>[1];
  const handlers: Handler[] = [];
  jest.spyOn(BackHandler, 'addEventListener').mockImplementation((_, handler) => {
    handlers.push(handler);
    return { remove: () => void handlers.splice(handlers.indexOf(handler), 1) };
  });
  /** Whether the app has done something; if not, MainActivity puts it in the background. */
  const pressBack = async () => {
    let used = false;
    await act(async () => {
      used = [...handlers].reverse().some((handler) => handler({} as never));
    });
    return used;
  };
  await signIn();
  await press('tab-inbox');
  await waitFor(() => expect(page()?.name).toBe('Inbox'));
  const place = { serverId: 's1', serverName: 'Ev', serverIconUrl: null };
  await act(async () => useUIStore.getState().openTab('c1', 'text', 'genel', place));
  await waitFor(() => expect(page()?.name).toBe('Chat'));
  expect(await pressBack()).toBe(true);
  expect(page()?.name).toBe('Inbox');
  expect(await pressBack()).toBe(true);
  expect(page()?.name).toBe('Servers');
  expect(await pressBack()).toBe(false);
  expect(page()?.name).toBe('Servers');
  jest.restoreAllMocks();
});

test('the message field moves above the keyboard and down again', async () => {
  const insets = { top: 47, right: 0, bottom: 34, left: 0 };
  jest.spyOn(safeArea, 'useSafeAreaInsets').mockReturnValue(insets);
  const listen = jest.spyOn(Keyboard, 'addListener');
  await signIn();
  await openChannel();
  const area = () => around((props) => !!props.onLayout && 'paddingBottom' in paddingOf(props));
  const layout = { x: 0, y: 0, width: 390, height: 744 };
  await fireEvent(area(), 'layout', { nativeEvent: { layout }, persist: () => {} });
  const tell = (event: string, screenY: number) =>
    act(async () => {
      for (const [name, handler] of listen.mock.calls)
        if (name === event)
          handler({ endCoordinates: { screenX: 0, screenY, width: 390, height: 300 } } as never);
    });
  const room = () => paddingOf(area().props).paddingBottom;
  await tell('keyboardWillShow', 500);
  // The page starts below the header; exactly what the keyboard covers is left free.
  const covered = 100 + layout.height - 500;
  expect(room() + insets.bottom).toBe(covered);
  await tell('keyboardWillHide', 800);
  expect(room()).toBe(0);
  jest.restoreAllMocks();
});

test('nothing lies under the notch or the gesture bar, and the status bar can be read', async () => {
  const insets = { top: 47, right: 0, bottom: 34, left: 0 };
  jest.spyOn(safeArea, 'useSafeAreaInsets').mockReturnValue(insets);
  const statusBar = jest.spyOn(StatusBar, 'pushStackEntry');
  await signIn();
  let view = (await screen.findByTestId('server-menu')).parent;
  while (view && paddingOf(view.props).paddingTop !== insets.top) view = view.parent;
  expect(view).toBeTruthy();
  // Light signs on the dark background.
  expect(statusBar.mock.calls[0]![0]).toMatchObject({ barStyle: 'light-content' });
  await openChannel();
  expect(screen.getByTestId('below-composer')).toHaveStyle({ height: insets.bottom });
  await press('chat-more');
  let sheet = (await screen.findByTestId('chat-members')).parent;
  while (sheet && !sheet.props.contentContainerStyle) sheet = sheet.parent;
  expect(sheet!.props.contentContainerStyle.paddingBottom).toBeGreaterThan(insets.bottom);
  jest.restoreAllMocks();
});
