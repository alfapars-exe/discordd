import { act, fireEvent, screen, waitFor, within } from '@testing-library/react-native';
import { launchImageLibrary } from 'react-native-image-picker';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { navigation } from '../navigation';
import { message, sent, server, signIn, user } from '../../test/app';

const can = { ...user, id: 'u2', username: 'can', display_name: 'Can' };
const created_at = '2026-12-24T09:00:00Z';
const notice = (id: string, more: object) => ({
  id,
  user_id: 'u1',
  kind: 'system',
  actor_id: 'u2',
  actor: can,
  server_id: null,
  channel_id: null,
  message_id: null,
  dm_channel_id: null,
  payload: {},
  read_at: null,
  created_at,
  ...more,
});
const feed = (...notifications: object[]) => {
  server.answers['GET /users/me/notifications'] = { notifications, has_more: false };
  server.answers['GET /users/me/notifications/count'] = {
    unread_count: notifications.length,
    badge_unread_count: notifications.length,
  };
};
const tab = async (view?: string) => {
  await fireEvent.press(screen.getByTestId('tab-inbox'));
  if (view) await fireEvent.press(await screen.findByTestId(`inbox-view-${view}`));
};
const around = (id: string) => ({
  messages: [message(id, 'eski söz')],
  has_more: false,
  has_more_before: false,
  has_more_after: false,
});

test('says what happened and opens the message that was meant', async () => {
  feed(
    notice('n1', {
      kind: 'mention',
      server_id: 's1',
      channel_id: 'c1',
      message_id: 'm9',
      payload: { channel_name: 'genel', preview: 'bakar mısın' },
    }),
    notice('n2', { payload: { action: 'stream_start' } }),
    notice('n3', { payload: { action: 'friend_anniversary', years: 2 } }),
    notice('n4', {
      payload: { action: 'friend_online', title: 'Friend is online', body: 'Can is now online.' },
    }),
    notice('n5', { payload: { action: 'profile_update' } }),
    notice('n6', {
      server_id: 's1',
      payload: {
        action: 'server_event_upcoming',
        title: 'Film gecesi',
        body: 'Az sonra',
        event_id: 'e1',
      },
    }),
  );
  await signIn();
  await waitFor(() => expect(sent('GET', '/servers/s1/channels')).not.toHaveLength(0));
  await tab();
  expect(await screen.findByText('Can yayın yapmaya başladı')).toBeTruthy();
  expect(screen.getByText('Can ile arkadaşlığınızın 2. yıl dönümü!')).toBeTruthy();
  expect(screen.getByText('Can is now online.')).toBeTruthy();
  expect(screen.getByText('Can profilini güncelledi')).toBeTruthy();
  expect(screen.getByText('bakar mısın')).toBeTruthy();

  await fireEvent.press(screen.getByTestId('notification-n5'));
  await waitFor(() => expect(screen.queryByTestId('unread-n5')).toBeNull());
  expect(server.calls.some(({ path }) => path === '/users/me/notifications/n5/read')).toBe(true);

  await fireEvent.press(screen.getByTestId('notification-n6'));
  await waitFor(() =>
    expect(useUIStore.getState().serverEventsTarget).toMatchObject({
      serverId: 's1',
      eventId: 'e1',
    }),
  );
  await act(async () => useUIStore.setState({ serverEventsTarget: null }));

  await tab();
  await fireEvent.press(await screen.findByTestId('notification-n1'));
  await waitFor(() =>
    expect(navigation.getCurrentRoute()).toMatchObject({
      name: 'Chat',
      params: { channelId: 'c1', serverId: 's1' },
    }),
  );
});

test('a feed that fails can be asked again; unread only and all read', async () => {
  let works = false;
  server.answers['GET /users/me/notifications'] = () =>
    works
      ? [
          200,
          {
            notifications: [notice('n1', { payload: { action: 'profile_update' } })],
            has_more: false,
          },
        ]
      : [500, 'down'];
  server.answers['GET /users/me/notifications/count'] = { unread_count: 1, badge_unread_count: 1 };
  await signIn();
  await tab();
  expect(await screen.findByText('Yüklenemedi')).toBeTruthy();
  works = true;
  await fireEvent.press(screen.getByTestId('retry'));
  expect(await screen.findByTestId('notification-n1')).toBeTruthy();

  await fireEvent(screen.getByTestId('unread-only'), 'valueChange', true);
  await waitFor(() =>
    expect(sent('GET', '/users/me/notifications').at(-1)?.path).toContain('unread'),
  );
  await fireEvent.press(screen.getByTestId('mark-all-read'));
  await waitFor(() =>
    expect(server.calls.some(({ path }) => path === '/users/me/notifications/read-all')).toBe(true),
  );
  await fireEvent(screen.getByTestId('unread-only'), 'valueChange', false);
});

test('message requests come before the conversations', async () => {
  const dm = (id: string, name: string, more: object) => ({
    id,
    other_user: { ...can, id: `u-${id}`, display_name: name },
    created_at,
    last_message_at: created_at,
    is_pinned: false,
    is_muted: false,
    status: 'accepted',
    initiated_by: null,
    last_message: null,
    ...more,
  });
  server.answers['GET /dms'] = [
    dm('d1', 'Deniz', {
      last_message: { id: 'x1', user_id: 'u1', content: 'geldim', encryption_version: 0 },
    }),
    dm('d2', 'Ece', { status: 'pending', initiated_by: 'u-d2' }),
  ];
  await signIn();
  await tab('inbox');
  expect(await screen.findByText('Mesaj istekleri (1)')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('inbox-d1'));
  await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe('Dm'));
});

const suspect = (id: string, more = {}) => ({
  source_kind: 'channel',
  server_id: 's1',
  channel_id: 'c1',
  message_id: id,
  revision: 'r1',
  author_id: 'u2',
  reasons: ['links'],
  status: 'suspected',
  created_at,
  ...more,
});

test('spam is paged, shown again, taken off and reported', async () => {
  server.answers['GET /users/me/spam/decisions'] = { entries: [] };
  server.answers['GET /users/me/spam'] = ({ path }: { path: string }) => [
    200,
    path.includes('cursor=next')
      ? { entries: [suspect('x3', { unavailable: true })] }
      : { entries: [suspect('x1'), suspect('x2')], next_cursor: 'next' },
  ];
  await signIn();
  await tab('spam');
  await fireEvent.press(await screen.findByTestId('spam-more'));
  const gone = await screen.findByTestId('spam-x3');
  expect(within(gone).getByText('Kaynak mesaj artık erişilebilir değil.')).toBeTruthy();
  expect(screen.getByTestId('spam-restore-x3').props.accessibilityState.disabled).toBe(true);

  expect(screen.queryByText(/Spam kutusu işlemi/)).toBeNull();
  server.answers['POST /users/me/spam/restore'] = () => [500, 'down'];
  await fireEvent.press(screen.getByTestId('spam-restore-x1'));
  expect(await screen.findByText(/Spam kutusu işlemi başarısız/)).toBeTruthy();
  server.answers['POST /users/me/spam/restore'] = {};
  await fireEvent.press(screen.getByTestId('spam-restore-x1'));
  await waitFor(() => expect(screen.queryByTestId('spam-x1')).toBeNull());

  jest.mocked(launchImageLibrary).mockResolvedValue({
    assets: [{ uri: 'file:///tmp/a.png', fileName: 'a.png', type: 'image/png', fileSize: 9 }],
  });
  server.answers['POST /users/u2/report'] = () => [403, 'forbidden'];
  await fireEvent.press(screen.getByTestId('spam-report-x2'));
  await fireEvent.changeText(await screen.findByTestId('report-text'), 'kısa');
  expect(screen.getByTestId('report-send').props.accessibilityState.disabled).toBe(true);
  await fireEvent.changeText(screen.getByTestId('report-text'), 'Durmadan reklam atıyor');
  await fireEvent.press(screen.getByTestId('report-send'));
  await waitFor(() => expect(sent('POST', '/users/u2/report')).toHaveLength(1));
  expect(JSON.parse(sent('POST', '/users/u2/report')[0]!.body)).toMatchObject({
    reason: 'spam',
    source_message_id: 'x2',
    evidence_consent: false,
  });
  expect(await screen.findByText('Bunu yapmaya yetkin yok.')).toBeTruthy();

  server.answers['POST /users/u2/report'] = {};
  await fireEvent.press(screen.getByTestId('report-pictures'));
  expect(await screen.findByText('a.png')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('report-send'));
  expect(await screen.findByText('Rapor gönderildi')).toBeTruthy();

  await fireEvent.press(screen.getByTestId('spam-dismiss-x2'));
  await waitFor(() => expect(screen.queryByTestId('spam-x2')).toBeNull());
});

test('saved messages keep a note, open their source and can be taken off', async () => {
  const saved = (id: string, more: object) => ({
    id,
    user_id: 'u1',
    note: null,
    created_at,
    message_id: 'm9',
    dm_message_id: null,
    dm_message: null,
    unavailable: false,
    ...more,
  });
  server.answers['GET /users/me/saved'] = {
    saved: [
      saved('b1', {
        message: {
          ...message('m9', 'eski söz'),
          channel_name: 'genel',
          server_name: 'Ev',
          attachment_count: 2,
        },
      }),
      saved('b2', { message: null, unavailable: true }),
    ],
    has_more: false,
    next_before: null,
  };
  server.answers['GET /servers/s1/channels/c1/messages'] = around('m9');
  await signIn();
  await tab();
  await fireEvent.press(screen.getByTestId('open-saved'));
  expect(await screen.findByText('eski söz')).toBeTruthy();
  expect(screen.getByText('2 ek')).toBeTruthy();
  expect(screen.getByText('Artık erişilemiyor')).toBeTruthy();
  expect(screen.queryByTestId('saved-open-b2')).toBeNull();

  await fireEvent.changeText(screen.getByTestId('note-b1'), 'önemli');
  await fireEvent(screen.getByTestId('note-b1'), 'blur');
  await waitFor(() =>
    expect(
      server.calls.some((call) => call.method === 'PATCH' && call.body.includes('önemli')),
    ).toBe(true),
  );

  server.answers['DELETE /users/me/saved/b2'] = () => [500, 'down'];
  await fireEvent.press(screen.getByTestId('unsave-b2'));
  await waitFor(() => expect(sent('DELETE', '/users/me/saved/b2')).toHaveLength(1));
  expect(screen.getByTestId('unsave-b2')).toBeTruthy();
  server.answers['DELETE /users/me/saved/b2'] = {};
  await fireEvent.press(screen.getByTestId('unsave-b2'));
  await waitFor(() => expect(screen.queryByTestId('unsave-b2')).toBeNull());

  await fireEvent.press(screen.getByTestId('saved-open-b1'));
  await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe('Chat'));
});

test('a reminder can be moved and cancelled, but not into the past', async () => {
  server.answers['GET /users/me/reminders'] = {
    reminders: [
      {
        id: 'r1',
        source_kind: 'channel',
        server_id: 's1',
        channel_id: 'c1',
        message_id: 'm9',
        due_at: '2099-01-02T10:00:00Z',
        status: 'scheduled',
      },
    ],
  };
  await signIn();
  await act(async () => navigation.navigate('Saved'));
  await fireEvent.press(await screen.findByTestId('saved-view-reminders'));
  await fireEvent.press(await screen.findByTestId('reminder-edit-r1'));
  await fireEvent.changeText(screen.getByTestId('reminder-due-date'), '31022099');
  expect(screen.getByText('Geçerli bir tarih ve saat yaz')).toBeTruthy();
  await fireEvent.changeText(screen.getByTestId('reminder-due-date'), '01022020');
  await fireEvent.press(screen.getByTestId('reminder-save'));
  expect(await screen.findByText('Gelecekte bir zaman seçin')).toBeTruthy();
  expect(sent('PATCH', '/users/me/reminders/r1')).toHaveLength(0);

  await fireEvent.changeText(screen.getByTestId('reminder-due-date'), '05032099');
  await fireEvent.changeText(screen.getByTestId('reminder-due-time'), '0930');
  await fireEvent.press(screen.getByTestId('reminder-save'));
  await waitFor(() => expect(sent('PATCH', '/users/me/reminders/r1')).toHaveLength(1));
  const { due_at } = JSON.parse(sent('PATCH', '/users/me/reminders/r1')[0]!.body);
  expect(new Date(due_at).getTime()).toBe(new Date(2099, 2, 5, 9, 30).getTime());

  server.answers['GET /users/me/reminders'] = { reminders: [] };
  await fireEvent.press(await screen.findByTestId('reminder-cancel-r1'));
  expect(await screen.findByText('Yaklaşan hatırlatıcı yok.')).toBeTruthy();
  expect(sent('DELETE', '/users/me/reminders/r1')).toHaveLength(1);
});
