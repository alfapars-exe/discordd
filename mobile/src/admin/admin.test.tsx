import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { navigation } from '../navigation';
import { sent, server, signIn, user } from '../../test/app';

const token = `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 'session', user_id: 'u1' }))}.x`;
const created_at = '2026-12-24T09:00:00Z';
const down = () => [500, 'down'];
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const write = async (id: string, text: string) =>
  fireEvent.changeText(await screen.findByTestId(id), text);
const body = (method: string, path: string) => JSON.parse(sent(method, path).at(-1)!.body);

/** Signs in as a platform admin and opens a section of the Admin page. */
async function openAdmin(section: string) {
  const admin = { ...user, is_platform_admin: true };
  server.answers['GET /users/me'] = admin;
  server.answers['POST /auth/login'] = { access_token: token, refresh_token: '', user: admin };
  await signIn();
  await act(async () => navigation.navigate('Admin'));
  await press(`section-${section}`);
}

const person = (id: string, username: string, more = {}) => ({
  id,
  username,
  display_name: null,
  avatar_url: null,
  is_platform_admin: false,
  created_at,
  status: 'online',
  last_activity: null,
  message_count: 3,
  storage_mb: 2,
  owned_self_servers: 0,
  owned_mqvi_servers: 1,
  member_server_count: 2,
  ban_count: 0,
  is_platform_banned: false,
  ...more,
});

test('only a platform admin sees the page, and only while they are one', async () => {
  await signIn();
  await act(async () => navigation.navigate('Admin', { section: 'platform-users' }));
  expect(await screen.findByTestId('admin-no-access')).toBeTruthy();
  expect(sent('GET', '/admin/users')).toHaveLength(0);
});

test('people: search, sort, ban with a reason, unban, make admin, delete', async () => {
  server.answers['GET /admin/users'] = down;
  await openAdmin('platform-users');
  expect(await screen.findByText('Kullanıcılar yüklenemedi')).toBeTruthy();
  let people = [person('u2', 'can'), person('u3', 'ece'), person('u1', 'ada')];
  server.answers['GET /admin/users'] = () => [200, people];
  await press('retry');
  await write('admin-search', 'CAN');
  expect(await screen.findByTestId('user-u2')).toBeTruthy();
  expect(screen.queryByTestId('user-u3')).toBeNull();
  await write('admin-search', 'yok');
  expect(screen.getByText('Aramanızla eşleşen kullanıcı bulunamadı')).toBeTruthy();
  await write('admin-search', '');

  await press('user-u2');
  await press('user-ban');
  await write('reason', '  reklam ');
  await fireEvent(screen.getByTestId('reason-option'), 'valueChange', true);
  people = [person('u2', 'can', { is_platform_banned: true, ban_count: 1 })];
  await press('reason-confirm');
  await waitFor(() => expect(sent('POST', '/admin/users/u2/ban')).toHaveLength(1));
  expect(body('POST', '/admin/users/u2/ban')).toEqual({ reason: 'reklam', delete_messages: true });

  await press('user-unban');
  await press('confirm-no');
  expect(sent('DELETE', '/admin/users/u2/ban')).toHaveLength(0);
  await press('user-unban');
  people = [person('u2', 'can')];
  await press('confirm-yes');
  await waitFor(() => expect(sent('DELETE', '/admin/users/u2/ban')).toHaveLength(1));

  server.answers['PATCH /admin/users/u2/platform-admin'] = () => [403, 'forbidden'];
  await press('user-admin');
  await press('confirm-yes');
  expect(await screen.findByText('Admin durumu güncellenirken hata oluştu')).toBeTruthy();
  expect(body('PATCH', '/admin/users/u2/platform-admin')).toEqual({ is_admin: true });

  people = [];
  await press('user-delete');
  await press('reason-confirm');
  await waitFor(() => expect(sent('DELETE', '/admin/users/u2')).toHaveLength(1));
  expect(await screen.findByText('Platformda kullanıcı bulunmuyor')).toBeTruthy();
});

test('losing the right closes an open page and stops what was being confirmed', async () => {
  server.answers['GET /admin/users'] = [person('u2', 'can')];
  await openAdmin('platform-users');
  await press('user-u2');
  await press('user-admin');
  await act(async () =>
    useAuthStore.setState({ user: { ...user, is_platform_admin: false } as never }),
  );
  await press('confirm-yes');
  expect(await screen.findByTestId('admin-no-access')).toBeTruthy();
  expect(sent('PATCH', '/admin/users/u2/platform-admin')).toHaveLength(0);
});

test('servers: move to another instance, write to the owner, delete', async () => {
  const one = {
    id: 's7',
    name: 'Kedi',
    icon_url: null,
    owner_id: 'u2',
    owner_username: 'can',
    created_at,
    is_platform_managed: true,
    livekit_instance_id: 'k1',
    member_count: 4,
    channel_count: 2,
    message_count: 9,
    storage_mb: 1,
    last_activity: null,
  };
  server.answers['GET /admin/servers'] = [one];
  server.answers['GET /admin/livekit-instances'] = [
    { id: 'k1', url: 'wss://bir', is_platform_managed: true },
    { id: 'k2', url: 'wss://iki', is_platform_managed: false },
  ];
  server.answers['PATCH /admin/servers/s7/instance'] = down;
  await openAdmin('platform-servers');
  await press('server-s7');
  await press('server-instance');
  await press('server-instance-k2');
  expect(await screen.findByText('Sunucu bağlantısı güncellenemedi')).toBeTruthy();
  expect(sent('PATCH', '/admin/servers/s7/instance')[0]!.body).toContain('k2');

  await press('server-delete');
  await press('reason-confirm');
  await waitFor(() => expect(sent('DELETE', '/admin/servers/s7')).toHaveLength(1));
  await press('server-s7');
  server.answers['POST /dms'] = { id: 'd1', other_user: { ...user, id: 'u2' }, status: 'accepted' };
  await press('server-write');
  await waitFor(() =>
    expect(useUIStore.getState().destination).toMatchObject({ type: 'dm', channelId: 'd1' }),
  );
});

test('reports: filter, evidence only when shared, status, ban', async () => {
  const report = (id: string, more = {}) => ({
    id,
    reporter_id: 'u3',
    reported_user_id: 'u2',
    reason: 'spam',
    description: 'reklam atıyor',
    status: 'pending',
    resolved_by: null,
    resolved_at: null,
    created_at,
    reporter_username: 'ece',
    reporter_display_name: null,
    reported_username: 'can',
    reported_display_name: 'Can',
    attachments: [],
    source_kind: 'dm',
    source_channel_id: 'd1',
    source_message_id: 'm1',
    evidence_content: 'gizli söz',
    ...more,
  });
  const file = {
    id: 'f1',
    filename: 'kanıt.png',
    file_url: '/api/uploads/f1',
    mime_type: 'image/png',
  };
  server.answers['GET /admin/reports'] = {
    reports: [
      report('r1', { evidence_shared: false }),
      report('r2', { evidence_shared: true, attachments: [file] }),
    ],
    total: 2,
  };
  await openAdmin('platform-reports');
  await press('report-filter');
  await press('report-filter-pending');
  await waitFor(() =>
    expect(sent('GET', '/admin/reports').at(-1)!.path).toContain('status=pending'),
  );

  await press('report-r1');
  expect(await screen.findByText('Bu raporda mesaj metni paylaşılmadı.')).toBeTruthy();
  expect(screen.queryByText('gizli söz')).toBeNull();
  await act(async () => navigation.goBack());
  await press('report-r2');
  expect(await screen.findByText('gizli söz')).toBeTruthy();
  expect(screen.getByTestId('picture-kanıt.png')).toBeTruthy();

  server.answers['PATCH /admin/reports/r2/status'] = down;
  await press('report-status');
  await press('report-status-resolved');
  expect(sent('PATCH', '/admin/reports/r2/status')).toHaveLength(0);
  await press('report-status-save');
  expect(await screen.findByText('Rapor durumu güncellenemedi')).toBeTruthy();
  expect(body('PATCH', '/admin/reports/r2/status')).toEqual({ status: 'resolved' });

  await press('ban-reported');
  await press('reason-confirm');
  await waitFor(() => expect(sent('POST', '/admin/users/u2/ban')).toHaveLength(1));
});
