import { launchImageLibrary } from 'react-native-image-picker';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { navigation } from '../navigation';
import { text } from '../servers/testing';
import { sent, server, signIn, user } from '../../test/app';
import { adminSections } from './sections';

const token = `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 'session', user_id: 'u1' }))}.x`;
const created_at = '2026-12-24T09:00:00Z';
const down = () => [500, 'down'];
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const write = async (id: string, words: string) =>
  fireEvent.changeText(await screen.findByTestId(id), words);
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

test.each(adminSections.map((section) => section.id))(
  'only a platform admin sees %s',
  async (section) => {
    await signIn();
    const before = server.calls.length;
    await act(async () => navigation.navigate('Admin', { section }));
    expect(await screen.findByTestId('admin-no-access')).toBeTruthy();
    const asked = server.calls.slice(before).map((call) => call.path);
    expect(asked.filter((path) => /admin|badges|feedback/.test(path))).toEqual([]);
  },
);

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

test('reports past the newest hundred are loaded, filtered and opened', async () => {
  const report = (id: string, more = {}) => ({
    id,
    reporter_id: 'u3',
    reported_user_id: 'u2',
    reason: 'other',
    description: `eski ${id}`,
    status: 'pending',
    created_at,
    reporter_username: 'ece',
    reported_username: 'can',
    attachments: [],
    ...more,
  });
  const all = Array.from({ length: 150 }, (_, i) =>
    report(`r${i}`, i === 149 && { status: 'resolved', reported_username: 'son' }),
  );
  let isDown = false;
  // As the server does it: no more than a hundred, and only the pending ones apart.
  server.answers['GET /admin/reports'] = ({ path }: { path: string }) => {
    const asked = new URLSearchParams(path.split('?')[1]);
    const offset = Number(asked.get('offset'));
    if (isDown && offset) return [500, 'down'];
    const found = all.filter(
      (one) => asked.get('status') !== 'pending' || one.status === 'pending',
    );
    return [200, { reports: found.slice(offset, offset + 100), total: found.length }];
  };
  const asked = () => sent('GET', '/admin/reports').at(-1)!.path;
  await openAdmin('platform-reports');
  await fireEvent.changeText(await screen.findByTestId('admin-search'), 'son');
  await screen.findByTestId('admin-more');
  expect(screen.queryByTestId('report-r149')).toBeNull();
  await press('admin-more');
  await press('report-r149');
  // Its page looks through the parts for it.
  expect(await screen.findByText('eski r149')).toBeTruthy();
  expect(asked()).toContain('offset=100');
  await act(async () => navigation.goBack());
  await waitFor(() => expect(screen.getByTestId('report-r149')).toBeTruthy());
  expect(screen.queryByTestId('admin-more')).toBeNull();

  await fireEvent.changeText(screen.getByTestId('admin-search'), '');
  await press('report-filter');
  // A part that fails is told under the ones already here.
  await press('report-filter-pending');
  await screen.findByTestId('admin-more');
  isDown = true;
  await press('admin-more');
  await press('retry');
  expect(screen.getByTestId('report-r0')).toBeTruthy();
  isDown = false;
  await press('retry');
  await waitFor(() => expect(screen.queryByTestId('retry')).toBeNull());

  await press('report-filter');
  await press('report-filter-resolved');
  await waitFor(() => expect(asked()).toContain('status=resolved'));
  await waitFor(() => expect(screen.queryByTestId('report-r0')).toBeNull());
  // None among the newest, but there are older ones.
  expect(screen.getByText(text('settings:platformReportNoResults'))).toBeTruthy();
  await press('admin-more');
  expect(await screen.findByTestId('report-r149')).toBeTruthy();
  expect(screen.queryByTestId('admin-more')).toBeNull();
});

test('an open report stays when its new state takes it off the list', async () => {
  const old = {
    id: 'r9',
    reporter_id: 'u3',
    reported_user_id: 'u2',
    reason: 'other',
    description: 'eski',
    status: 'pending',
    created_at,
    reporter_username: 'ece',
    reported_username: 'can',
    attachments: [],
  };
  server.answers['GET /admin/reports'] = { reports: [old], total: 1 };
  await openAdmin('platform-reports');
  await press('report-r9');
  expect(await screen.findByText('eski')).toBeTruthy();
  server.answers['GET /admin/reports'] = { reports: [], total: 0 };
  await press('report-status');
  await press('report-status-dismissed');
  await press('report-status-save');
  expect(await screen.findByText('Rapor durumu güncellendi')).toBeTruthy();
  expect(screen.getByText('eski')).toBeTruthy();
  expect(screen.queryByTestId('report-status-save')).toBeNull();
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

const instance = (id: string, more = {}) => ({
  id,
  url: `wss://${id}`,
  is_platform_managed: true,
  server_count: 0,
  max_servers: 10,
  hetzner_server_id: null,
  created_at,
  priority: 1,
  monthly_quota_minutes: 600,
  quota_reset_day: 1,
  auto_switch_enabled: true,
  switch_threshold_minutes: 60,
  ...more,
});

test('LiveKit: an unreachable instance shows no numbers, only changes are sent, servers move before deletion', async () => {
  server.answers['GET /admin/livekit-instances'] = [
    instance('k1', { server_count: 2 }),
    instance('k2'),
  ];
  const numbers = { goroutines: 7, memory_used: 1048576, room_count: 3, participant_count: 42 };
  const rest = {
    track_publish_count: 0,
    track_subscribe_count: 0,
    bytes_in: 0,
    bytes_out: 0,
    packets_in: 0,
    packets_out: 0,
    nack_total: 0,
    cpu_pct: 0,
    bw_in_bps: 0,
    bw_out_bps: 0,
    hetzner_avail: false,
    screen_share_count: 0,
    screen_share_viewers: 0,
    fetched_at: created_at,
  };
  server.answers['GET /admin/livekit-instances/k1/metrics'] = {
    ...numbers,
    ...rest,
    available: false,
  };
  server.answers['GET /admin/livekit-instances/k1/metrics/history'] = {
    period: '24h',
    sample_count: 0,
  };
  server.answers['GET /admin/livekit-instances/k1/metrics/timeseries'] = [
    {
      ts: created_at,
      cpu_pct: 1,
      bw_in: 125,
      bw_out: 0,
      participants: 5,
      memory_bytes: 1,
      screen_shares: 0,
    },
    {
      ts: created_at,
      cpu_pct: 9,
      bw_in: 250,
      bw_out: 0,
      participants: 2,
      memory_bytes: 1,
      screen_shares: 0,
    },
  ];
  await openAdmin('platform');
  await press('instance-k1');
  expect(await screen.findByText(/Metrikler erişilemiyor/)).toBeTruthy();
  expect(screen.queryByText('42')).toBeNull();
  expect(await screen.findByText('Katılımcılar · son: 2 · en yüksek: 5')).toBeTruthy();
  expect(screen.getByText(/Gelen Bant Genişliği · son: 2.0 Kbps/)).toBeTruthy();
  server.answers['GET /admin/livekit-instances/k1/metrics'] = {
    ...numbers,
    ...rest,
    available: true,
  };
  await press('metrics-refresh');
  expect(await screen.findByText('42')).toBeTruthy();
  expect(screen.queryByText('Sunucu CPU')).toBeNull();
  await press('metrics-period-7d');
  await waitFor(() =>
    expect(sent('GET', '/admin/livekit-instances/k1/metrics/history').at(-1)!.path).toContain('7d'),
  );

  expect(screen.getByTestId('instance-key').props.value).toBe('');
  await press('instance-save');
  expect(screen.getByText('Kaydedilecek değişiklik yok')).toBeTruthy();
  await write('instance-key', 'yeni');
  await write('instance-max', '0');
  await press('instance-save');
  await waitFor(() => expect(sent('PATCH', '/admin/livekit-instances/k1')).toHaveLength(1));
  expect(body('PATCH', '/admin/livekit-instances/k1')).toEqual({ api_key: 'yeni', max_servers: 0 });
  await waitFor(() => expect(screen.getByTestId('instance-key').props.value).toBe(''));

  await press('instance-delete');
  expect(screen.getByText('Silmeden önce bir taşıma hedefi seçin')).toBeTruthy();
  await press('instance-target');
  await press('instance-target-k2');
  await press('instance-delete');
  await press('confirm-yes');
  await waitFor(() => expect(sent('DELETE', '/admin/livekit-instances/k1')).toHaveLength(1));
  expect(sent('DELETE', '/admin/livekit-instances/k1')[0]!.path).toContain('migrate_to=k2');
  expect(await screen.findByTestId('instance-add')).toBeTruthy();
});

test('a new LiveKit instance needs its key and is not lost by going back', async () => {
  server.answers['GET /admin/livekit-instances'] = [];
  server.answers['POST /admin/livekit-instances'] = down;
  await openAdmin('platform');
  await press('instance-add');
  await write('instance-url', 'wss://yeni');
  await press('instance-save');
  expect(screen.getByText('URL, API anahtarı ve API secret gerekli')).toBeTruthy();
  await act(async () => navigation.goBack());
  await press('confirm-no');
  await write('instance-key', 'a');
  await write('instance-secret', 'b');
  await press('instance-save');
  expect(await screen.findByText('Sunucu oluşturulamadı')).toBeTruthy();
  server.answers['POST /admin/livekit-instances'] = instance('k3');
  await press('instance-save');
  await waitFor(() => expect(screen.queryByTestId('instance-url')).toBeNull());
  expect(body('POST', '/admin/livekit-instances')).toEqual({
    url: 'wss://yeni',
    api_key: 'a',
    api_secret: 'b',
    max_servers: 0,
    is_platform_managed: true,
  });
});

test('quota: a changed number is saved on leaving the field and comes back when refused', async () => {
  const quota = { used_minutes: 90, remaining_minutes: 510, days_until_reset: 7 };
  server.answers['GET /admin/livekit/quota'] = [
    instance('k1', quota),
    instance('k2', { ...quota, is_platform_managed: false }),
  ];
  server.answers['PATCH /admin/livekit-instances/k1/quota'] = down;
  await openAdmin('platform-quota');
  await press('quota-k1');
  expect(await screen.findByText('1 sa 30 dk / 10 sa')).toBeTruthy();
  const leave = (id: string) => fireEvent(screen.getByTestId(id), 'endEditing');
  await write('quota-reset-day', '29');
  await leave('quota-reset-day');
  expect(screen.getByText('Geçerli bir sayı yaz')).toBeTruthy();
  expect(sent('PATCH', '/admin/livekit-instances/k1/quota')).toHaveLength(0);
  await write('quota-monthly', '1200');
  await leave('quota-monthly');
  await waitFor(() => expect(screen.getByTestId('quota-monthly').props.value).toBe('600'));
  server.answers['PATCH /admin/livekit-instances/k1/quota'] = instance('k1', {
    ...quota,
    monthly_quota_minutes: 1200,
  });
  await write('quota-monthly', '1200');
  await leave('quota-monthly');
  expect(await screen.findByText('1 sa 30 dk / 20 sa')).toBeTruthy();
  expect(body('PATCH', '/admin/livekit-instances/k1/quota')).toEqual({
    monthly_quota_minutes: 1200,
  });
  await act(async () => navigation.goBack());
  await press('quota-k2');
  expect(await screen.findByText(/Kotası yoktur/)).toBeTruthy();
  expect(screen.queryByTestId('quota-monthly')).toBeNull();
});

test('logs: filtered and paged by the server, details open, all cleared after a question', async () => {
  const log = (id: string) => ({
    id,
    level: 'error',
    category: 'voice',
    user_id: null,
    server_id: null,
    message: `olay ${id}`,
    metadata: '{"oda":"r1","deneme":2}',
    created_at: '2026-12-24 09:00:00',
    username: null,
    display_name: null,
  });
  server.answers['GET /admin/logs'] = down;
  server.answers['GET /admin/logs/health'] = {
    error_queue: 0,
    normal_queue: 0,
    error_capacity: 10,
    normal_capacity: 10,
    dropped_error: 2,
    dropped_warn: 0,
    dropped_info: 0,
    write_failures: 1,
    failed_events: 0,
    retention_days: 30,
  };
  await openAdmin('platform-logs');
  expect(await screen.findByText('Günlükler yüklenemedi')).toBeTruthy();
  expect(await screen.findByText(/Kaydedilemeyen olaylar — hata: 2/)).toBeTruthy();
  server.answers['GET /admin/logs'] = { logs: [log('l1')], total: 60 };
  await press('retry');
  await press('log-l1');
  expect(screen.getByText('oda')).toBeTruthy();
  expect(screen.getByText('2')).toBeTruthy();
  const asked = () => sent('GET', '/admin/logs').at(-1)!.path;
  await press('page-after');
  await waitFor(() => expect(asked()).toContain('offset=50'));
  await press('logs-level');
  await press('logs-level-warn');
  await press('logs-more-filters');
  await write('logs-event_code', 'join');
  await waitFor(() => expect(asked()).toMatch(/level=warn.*event_code=join.*offset=0/));

  await press('logs-clear');
  await press('confirm-no');
  expect(sent('DELETE', '/admin/logs')).toHaveLength(0);
  server.answers['GET /admin/logs'] = { logs: [], total: 0 };
  await press('logs-clear');
  await press('confirm-yes');
  expect(await screen.findByText('Günlük bulunamadı')).toBeTruthy();
  expect(sent('DELETE', '/admin/logs')).toHaveLength(1);
});

test('message delivery shows the queue, or that it cannot be read', async () => {
  server.answers['GET /admin/channel-delivery/health'] = () => [404, 'not available'];
  await openAdmin('platform-delivery');
  expect(await screen.findByText('Teslimat durumu alınamadı')).toBeTruthy();
  server.answers['GET /admin/channel-delivery/health'] = {
    pending: 14,
    preparing: 0,
    retrying: 0,
    oldest_pending_seconds: 75,
    max_attempts: 0,
  };
  await press('retry');
  expect(await screen.findByText('14')).toBeTruthy();
  expect(screen.getByText('75 sn')).toBeTruthy();
});

test('feedback: filtered, answered, its state changed, and a ticket written', async () => {
  const ticket = {
    id: 'f1',
    user_id: 'u2',
    type: 'bug',
    subject: 'Ses yok',
    content: 'Odada ses gelmiyor',
    status: 'open',
    created_at,
    updated_at: created_at,
    username: 'can',
    display_name: null,
    reply_count: 1,
  };
  const replies = [
    { id: 'a1', ticket_id: 'f1', user_id: 'u2', is_admin: false, content: 'Hâlâ yok', created_at },
  ];
  server.answers['GET /admin/feedback'] = { tickets: [ticket], total: 1 };
  server.answers['GET /admin/feedback/f1'] = { ticket, replies };
  await openAdmin('platform-feedback');
  await press('feedback-filter-type');
  await press('feedback-filter-type-bug');
  await waitFor(() => expect(sent('GET', '/admin/feedback').at(-1)!.path).toContain('type=bug'));
  await press('feedback-f1');
  expect(await screen.findByText('Hâlâ yok')).toBeTruthy();

  server.answers['POST /admin/feedback/f1/reply'] = down;
  await write('feedback-reply', ' Bakıyoruz ');
  await press('feedback-reply-send');
  expect(await screen.findByText('Yanıt gönderilemedi')).toBeTruthy();
  expect(screen.getByTestId('feedback-reply').props.value).toBe(' Bakıyoruz ');
  expect(body('POST', '/admin/feedback/f1/reply')).toEqual({ content: 'Bakıyoruz' });
  server.answers['POST /admin/feedback/f1/reply'] = replies[0];
  await press('feedback-reply-send');
  await waitFor(() => expect(screen.getByTestId('feedback-reply').props.value).toBe(''));

  await press('feedback-status');
  await press('feedback-status-resolved');
  await waitFor(() =>
    expect(body('PATCH', '/admin/feedback/f1/status')).toEqual({ status: 'resolved' }),
  );

  await act(async () => navigation.goBack());
  await press('feedback-new');
  await write('feedback-subject', 'Öneri');
  await write('feedback-content', 'kısa');
  await press('feedback-send');
  expect(sent('POST', '/feedback')).toHaveLength(0);
  await write('feedback-content', 'Yeterince uzun bir metin');
  await press('feedback-send');
  await waitFor(() => expect(screen.queryByTestId('feedback-subject')).toBeNull());
  expect(body('POST', '/feedback')).toMatchObject({ type: 'bug', subject: 'Öneri' });
});

test('badges: made, changed to an own picture, deleted, given to a person and taken back', async () => {
  const badge = (id: string, name = id) => ({
    id,
    name,
    icon: 'star',
    icon_type: 'builtin',
    color1: '#5865F2',
    color2: '#EB459E',
    created_by: 'u1',
    created_at,
  });
  const given = (id: string) => ({
    id: `ub-${id}`,
    user_id: 'u2',
    badge_id: id,
    assigned_by: 'u1',
    assigned_at: created_at,
    badge: badge(id),
  });
  server.answers['GET /badges'] = down;
  await openAdmin('platform-badges');
  expect(await screen.findByText('Rozetler yüklenemedi')).toBeTruthy();
  server.answers['GET /badges'] = ['b1', 'b2', 'b3', 'b4'].map((id) => badge(id));
  await press('retry');
  await screen.findByTestId('badge-b1');

  await press('badge-new');
  await write('badge-name', ' Usta ');
  await press('badge-icon-crown');
  await write('badge-color1', 'mavi');
  await press('badge-save');
  expect(sent('POST', '/badges')).toHaveLength(0);
  await press('badge-color1-#ED4245');
  server.answers['POST /badges'] = down;
  await press('badge-save');
  expect(await screen.findByText('Rozet değişikliği yapılamadı')).toBeTruthy();
  expect(body('POST', '/badges')).toEqual({
    name: 'Usta',
    icon: 'crown',
    icon_type: 'builtin',
    color1: '#ED4245',
    color2: null,
  });
  await act(async () => navigation.goBack());

  await press('badge-b2');
  await press('badge-kind-custom');
  jest.mocked(launchImageLibrary).mockResolvedValue({
    assets: [{ uri: 'file:///ikon.png', fileName: 'ikon.png', type: 'image/png', fileSize: 3 }],
  });
  server.answers['POST /badges/icon'] = { url: '/api/uploads/badges/ikon.png' };
  await press('badge-upload');
  await waitFor(() => expect(sent('POST', '/badges/icon')).toHaveLength(1));
  server.answers['PATCH /badges/b2'] = badge('b2');
  await waitFor(() => expect(screen.getByTestId('badge-save')).toBeEnabled());
  await press('badge-save');
  await waitFor(() => expect(sent('PATCH', '/badges/b2')).toHaveLength(1));
  expect(body('PATCH', '/badges/b2')).toMatchObject({
    icon: '/api/uploads/badges/ikon.png',
    icon_type: 'custom',
    color2: '#EB459E',
  });

  await press('badge-b4');
  await press('badge-delete');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('badge-b4')).toBeNull());
  expect(sent('DELETE', '/badges/b4')).toHaveLength(1);

  server.answers['GET /admin/users'] = [person('u2', 'can')];
  server.answers['GET /users/u2/badges'] = [given('b1'), given('b2'), given('b3')];
  await act(async () => navigation.navigate('Admin', { section: 'platform-users', id: 'u2' }));
  expect(await screen.findByText('3/3 rozet atandı')).toBeTruthy();
  await press('user-badge-b4');
  expect(sent('POST', '/badges/b4/assign')).toHaveLength(0);
  await press('user-badge-b1');
  expect(await screen.findByText('2/3 rozet atandı')).toBeTruthy();
  server.answers['POST /badges/b4/assign'] = given('b4');
  await press('user-badge-b4');
  expect(await screen.findByText('3/3 rozet atandı')).toBeTruthy();
  expect(body('POST', '/badges/b4/assign')).toEqual({ user_id: 'u2' });
});

test('a campaign is checked, kept while closed, and published once', async () => {
  const id = `ec_${'a'.repeat(32)}`;
  const path = `/admin/email-campaigns/${id}`;
  const campaign = {
    id,
    category: 'announcements',
    subject: 'Yenilikler',
    body: 'Merhaba',
    status: 'draft',
    expires_at: new Date(Date.now() + 86_400_000).toISOString(),
    created_by: 'u1',
    created_at,
    recipient_count: 0,
  };
  const preview = { campaign, body_html: '<b>html</b>', eligible_recipients: 12 };
  await openAdmin('platform-campaigns');
  await write('campaign-subject', ' Yenilikler');
  await write('campaign-body', 'Merhaba');
  await press('campaign-create');
  expect(screen.getByText(/en çok 120 karakterlik konu/)).toBeTruthy();
  expect(sent('POST', '/admin/email-campaigns')).toHaveLength(0);
  await write('campaign-subject', 'Yenilikler');
  await act(async () => navigation.goBack());
  await press('section-platform-campaigns');
  expect((await screen.findByTestId('campaign-body')).props.value).toBe('Merhaba');

  server.answers['POST /admin/email-campaigns'] = campaign;
  server.answers[`GET ${path}`] = preview;
  await press('campaign-create');
  expect(await screen.findByText('Uygun alıcı sayısı: 12')).toBeTruthy();
  expect(body('POST', '/admin/email-campaigns')).toMatchObject({
    category: 'announcements',
    subject: 'Yenilikler',
    body: 'Merhaba',
  });
  expect(screen.queryByText(/html/)).toBeNull();

  server.answers[`POST ${path}/publish`] = down;
  await press('campaign-publish');
  await press('confirm-yes');
  expect(await screen.findByText(/İşlem başarısız/)).toBeTruthy();
  server.answers[`GET ${path}`] = { ...preview, campaign: { ...campaign, status: 'published' } };
  await press('campaign-publish');
  await press('confirm-yes');
  expect(await screen.findByText(/Kampanya kuyruğa alındı/)).toBeTruthy();
  expect(screen.queryByTestId('campaign-publish')).toBeNull();
});

test('losing the right while a campaign waits for the answer publishes nothing', async () => {
  const id = `ec_${'b'.repeat(32)}`;
  const campaign = {
    id,
    category: 'tips',
    subject: 'İpucu',
    body: 'Metin',
    status: 'draft',
    expires_at: new Date(Date.now() + 86_400_000).toISOString(),
    created_by: 'u1',
    created_at,
    recipient_count: 0,
  };
  server.answers['POST /admin/email-campaigns'] = campaign;
  server.answers[`GET /admin/email-campaigns/${id}`] = {
    campaign,
    body_html: '',
    eligible_recipients: 1,
  };
  await openAdmin('platform-campaigns');
  await write('campaign-subject', 'İpucu');
  await write('campaign-body', 'Metin');
  await press('campaign-create');
  await press('campaign-publish');
  await act(async () =>
    useAuthStore.setState({ user: { ...user, is_platform_admin: false } as never }),
  );
  await press('confirm-yes');
  expect(await screen.findByTestId('admin-no-access')).toBeTruthy();
  expect(sent('POST', `/admin/email-campaigns/${id}/publish`)).toHaveLength(0);
});
