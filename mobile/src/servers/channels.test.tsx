/* eslint-disable no-bitwise -- permissions are bits */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { channel, connect, message, push, sent, server, signIn, user } from '../../test/app';
import { navigation } from '../navigation';
import { be, beOwner, body, everyone, guest, text, visit } from './testing';

const category = { id: 'k1', name: 'Oyun', position: 0 };
const voice = {
  ...channel,
  id: 'v1',
  name: 'Oda',
  type: 'voice',
  category_id: 'k1',
  user_limit: 5,
  bitrate: 64000,
};
const second = { ...channel, id: 'c2', name: 'duyuru', category_id: 'k1', position: 1 };
const lists = () => {
  server.answers['GET /servers/s1/channels'] = [
    { category: { id: '', name: '', position: 0 }, channels: [channel] },
    { category, channels: [voice, second] },
  ];
};
const ok = { message: 'ok' };

test('shows unread counts, folds categories and reads a channel from its menu', async () => {
  lists();
  be(0);
  server.answers['GET /servers/s1/channels/unread'] = [{ channel_id: 'c2', unread_count: 3 }];
  server.answers['GET /servers/s1/channels/c2/messages'] = {
    messages: [{ ...message('m9', 'son'), channel_id: 'c2' }],
    has_more: false,
  };
  await signIn();
  expect((await screen.findByTestId('channel-duyuru')).props.accessibilityLabel).toContain('3');
  await fireEvent.press(screen.getByTestId('category-Oyun'));
  expect(screen.queryByTestId('channel-duyuru')).toBeNull();
  expect(screen.getByTestId('category-Oyun')).toHaveTextContent(/3/);
  await fireEvent.press(screen.getByTestId('category-Oyun'));

  await fireEvent(screen.getByTestId('channel-duyuru'), 'longPress');
  expect(screen.queryByTestId('channel-edit')).toBeNull();
  await fireEvent.press(await screen.findByTestId('channel-read'));
  await waitFor(() =>
    expect(body(sent('POST', '/servers/s1/channels/c2/read')[0])).toEqual({ message_id: 'm9' }),
  );
  expect(screen.getByTestId('channel-duyuru').props.accessibilityLabel).toBe('duyuru');
});

test('lists the people in a voice channel, and opens it', async () => {
  lists();
  be(Permissions.ConnectVoice);
  await signIn();
  await push('voice_states_sync', {
    states: [
      {
        user_id: 'u2',
        channel_id: 'v1',
        username: 'grace',
        display_name: 'Grace',
        avatar_url: '',
        is_muted: true,
        is_deafened: false,
        is_streaming: false,
        is_server_muted: false,
        is_server_deafened: false,
      },
    ],
  });
  expect(await screen.findByText('Grace')).toBeTruthy();
  expect(screen.getByTestId('channel-Oda')).toHaveTextContent(/1\/5/);
  await fireEvent.press(screen.getByTestId('channel-Oda'));
  expect(useUIStore.getState().destination).toMatchObject({ type: 'voice', channelId: 'v1' });
});

test('mutes a channel for a while and moves it below the next one', async () => {
  lists();
  be(Permissions.ManageChannels);
  server.answers['POST /servers/s1/channels/c2/mute'] = ok;
  server.answers['PATCH /servers/s1/channels/reorder'] = () => [500, 'no'];
  await signIn();
  await fireEvent(await screen.findByTestId('channel-duyuru'), 'longPress');
  await fireEvent.press(await screen.findByTestId('channel-mute'));
  await fireEvent.press(await screen.findByTestId('channel-mute-8h'));
  await waitFor(() =>
    expect(body(sent('POST', '/servers/s1/channels/c2/mute')[0])).toEqual({ duration: '8h' }),
  );
  await fireEvent(screen.getByTestId('channel-duyuru'), 'longPress');
  await fireEvent.press(await screen.findByTestId('channel-up'));
  expect(body(sent('PATCH', '/servers/s1/channels/reorder')[0]).items).toEqual([
    { id: 'c2', position: 0 },
    { id: 'v1', position: 1 },
  ]);
  expect(await screen.findByText(text('channels:reorderError'))).toBeTruthy();
});

test('moves a category above the one before it', async () => {
  const other = { id: 'k2', name: 'Film', position: 1 };
  server.answers['GET /servers/s1/channels'] = [
    { category, channels: [voice] },
    { category: other, channels: [second] },
  ];
  server.answers['PATCH /servers/s1/categories/reorder'] = ok;
  be(Permissions.ManageChannels);
  await signIn();
  await fireEvent(await screen.findByTestId('category-Film'), 'longPress');
  await fireEvent.press(await screen.findByTestId('category-up'));
  await waitFor(() =>
    expect(body(sent('PATCH', '/servers/s1/categories/reorder')[0]).items).toEqual([
      { id: 'k2', position: 0 },
      { id: 'k1', position: 1 },
    ]),
  );
  // It is the first one now.
  expect(screen.getByTestId('category-up')).toBeDisabled();
  expect(screen.getByTestId('category-down')).toBeEnabled();
});

test('reorders, mutes and leaves servers', async () => {
  be(0);
  server.answers['POST /servers/s2/mute'] = ok;
  server.answers['DELETE /servers/s2/leave'] = ok;
  server.answers['POST /servers/s2/leave'] = ok;
  server.answers['PATCH /servers/reorder'] = [
    { id: 's2', name: 'İş', icon_url: null },
    { id: 's1', name: 'Ev', icon_url: null },
  ];
  await signIn();
  await push('server_create', { id: 's2', name: 'İş', icon_url: null });
  await fireEvent(await screen.findByTestId('server-s2'), 'longPress');
  await fireEvent.press(await screen.findByTestId('server-up'));
  await waitFor(() =>
    expect(body(sent('PATCH', '/servers/reorder')[0]).items[0]).toEqual({ id: 's2', position: 0 }),
  );
  await fireEvent.press(screen.getByTestId('server-mute'));
  await fireEvent.press(await screen.findByTestId('server-mute-forever'));
  await waitFor(() => expect(sent('POST', '/servers/s2/mute')).toHaveLength(1));
  await fireEvent.press(screen.getByTestId('server-menu'));
  await fireEvent.press(await screen.findByTestId('server-leave'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(screen.queryByTestId('server-s2')).toBeNull());
});

test('the owner cannot leave, others see no settings', async () => {
  beOwner();
  await signIn();
  await fireEvent.press(await screen.findByTestId('server-menu'));
  expect(await screen.findByText(text('servers:ownerCannotLeave'))).toBeTruthy();
  expect(screen.getByTestId('server-settings')).toBeTruthy();
  be(0);
  await act(async () => navigation.isReady());
  await connect();
  await waitFor(() => expect(screen.queryByTestId('server-settings')).toBeNull());
});

test('makes a channel, renames it and denies a role one permission', async () => {
  lists();
  be(Permissions.ManageChannels | Permissions.ManageRoles);
  server.answers['GET /servers/s1/roles'] = [guest, everyone];
  server.answers['GET /servers/s1/channels/c2/permissions'] = [
    { channel_id: 'c2', role_id: 'r2', allow: Permissions.SendMessages, deny: 0 },
  ];
  server.answers['PUT /servers/s1/channels/c2/permissions/r2'] = ok;
  server.answers['POST /servers/s1/channels'] = { ...second };
  let refused = true;
  server.answers['PATCH /servers/s1/channels/c2'] = () =>
    refused ? [403, 'missing permissions'] : [200, { ...second, name: 'haber' }];
  await visit('NewChannel', { serverId: 's1', categoryId: 'k1' });
  await fireEvent.changeText(await screen.findByTestId('new-name'), 'duyuru');
  await fireEvent.press(screen.getByTestId('create'));
  await waitFor(() =>
    expect(body(sent('POST', '/servers/s1/channels')[0])).toMatchObject({
      name: 'duyuru',
      type: 'text',
      category_id: 'k1',
    }),
  );

  // The new channel's own page follows.
  await fireEvent.changeText(await screen.findByTestId('name'), 'haber');
  await fireEvent.press(screen.getByTestId('save-name'));
  expect(await screen.findByText(text('channels:channelUpdateError'))).toBeTruthy();
  expect(screen.getByTestId('name').props.value).toBe('haber');
  refused = false;
  await fireEvent.press(screen.getByTestId('save-name'));
  expect(await screen.findByText(text('channels:channelUpdated'))).toBeTruthy();

  await fireEvent.press(await screen.findByTestId('permSendMessages-deny'));
  await waitFor(() =>
    expect(body(sent('PUT', '/servers/s1/channels/c2/permissions/r2')[0])).toEqual({
      allow: 0,
      deny: Permissions.SendMessages,
    }),
  );
});

test('deletes a category after a question', async () => {
  lists();
  be(Permissions.ManageChannels);
  server.answers['DELETE /servers/s1/categories/k1'] = ok;
  await signIn();
  await fireEvent(await screen.findByTestId('category-Oyun'), 'longPress');
  await fireEvent.press(await screen.findByTestId('category-delete'));
  await fireEvent.press(await screen.findByTestId('confirm-no'));
  expect(sent('DELETE', '/servers/s1/categories/k1')).toHaveLength(0);
  await fireEvent(screen.getByTestId('category-Oyun'), 'longPress');
  await fireEvent.press(await screen.findByTestId('category-delete'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(sent('DELETE', '/servers/s1/categories/k1')).toHaveLength(1));
});

test('a page about another server chooses that server', async () => {
  be(Permissions.ManageChannels);
  server.answers['GET /servers/s2/members'] = [
    { ...user, roles: [everyone], effective_permissions: 0 },
  ];
  await signIn();
  await push('server_create', { id: 's2', name: 'İş', icon_url: null });
  await act(async () => navigation.navigate('NewChannel', { serverId: 's2' }));
  expect(await screen.findByText(text('settings:noPermission'))).toBeTruthy();
  expect(screen.queryByTestId('create')).toBeNull();
});
