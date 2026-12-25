import { Platform } from 'react-native';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react-native';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { navigation } from '../navigation';
import { channel, message, openChannel, push, sent, server, signIn, user } from '../../test/app';
import { messageLink } from './links';

const BASE = '/servers/s1/channels/c1';
const WRITE = 0x7fffff;
const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const byBora = (id: string, content: string, more: object = {}) => ({
  ...message(id, content),
  user_id: 'u2',
  author: bora,
  ...more,
});
const picture = (id: string, filename: string) => ({
  id,
  filename,
  file_url: `/api/uploads/${id}.png`,
  file_size: 9,
  mime_type: 'image/png',
});
const isThread = ({ params }: { params?: object }) =>
  (params as { channelId?: string } | undefined)?.channelId === 't1';
const other = { ...channel, id: 'c2', name: 'duyuru', effective_permissions: WRITE };

const open = async (...list: object[]) => {
  server.answers['GET /servers/s1/members'] = [
    { ...user, roles: [], effective_permissions: WRITE },
    { ...bora, roles: [], effective_permissions: 0 },
  ];
  server.answers[`GET ${BASE}/permissions`] = [];
  server.answers['GET /servers/s1/channels'] = [
    { category: { id: '', name: '', position: 0 }, channels: [channel, other] },
  ];
  if (list.length)
    server.answers[`GET ${BASE}/messages`] = {
      messages: [message('m1', 'merhaba'), ...list],
      has_more: false,
    };
  await signIn();
  await openChannel();
};
const choose = async (id: string, action: string) => {
  await fireEvent(screen.getByTestId(`message-row-${id}`), 'longPress');
  await fireEvent.press(await screen.findByTestId(`message-${action}`));
};
const type = async (text: string) => {
  await fireEvent.changeText(screen.getByTestId('composer'), text);
};

afterEach(() => {
  useComposerDraftStore.setState({ drafts: {} });
  jest.restoreAllMocks();
});

test('a message is forwarded to another channel; a refusal says so and stays open', async () => {
  await open(byBora('m2', 'haber'));
  await choose('m2', 'forward');
  server.answers['POST /servers/s1/channels/c2/messages'] = () => [403, 'no'];
  await fireEvent.press(await screen.findByTestId('forward-channel-c2'));
  await waitFor(() => expect(sent('POST', '/servers/s1/channels/c2/messages')).toHaveLength(1));
  expect(sent('POST', '/servers/s1/channels/c2/messages')[0]!.body).toContain('haber');
  expect(await screen.findByTestId('forward')).toBeTruthy();
  server.answers['POST /servers/s1/channels/c2/messages'] = {
    ...message('m9', 'haber'),
    channel_id: 'c2',
  };
  await waitFor(() =>
    expect(screen.getByTestId('forward-channel-c2').props.accessibilityState?.disabled).toBeFalsy(),
  );
  await fireEvent.press(screen.getByTestId('forward-channel-c2'));
  await waitFor(() => expect(screen.queryByTestId('forward')).toBeNull());
});

test('from an encrypted channel only ciphertext is forwarded and nothing is searched outside', async () => {
  server.encrypted = true;
  await open();
  await type('gizli söz');
  await fireEvent.press(await screen.findByTestId('send'));
  await waitFor(() => expect(sent('POST', `${BASE}/messages`)).toHaveLength(1));
  expect(await screen.findByText('gizli söz')).toBeTruthy();

  await choose('m2', 'forward');
  await fireEvent.press(await screen.findByTestId('forward-channel-c2'));
  await waitFor(() => expect(sent('POST', '/servers/s1/channels/c2/messages')).toHaveLength(1));
  const [forwarded] = sent('POST', '/servers/s1/channels/c2/messages');
  expect(JSON.parse(forwarded!.body).encryption_version).toBe(1);

  await act(async () => navigation.navigate('Search', { serverId: 's1', channelId: 'c1' }));
  await fireEvent.changeText(await screen.findByTestId('search'), 'GİZLİ'.toLocaleLowerCase('tr'));
  expect(await screen.findByTestId('found-m2')).toBeTruthy();
  expect(sent('GET', '/servers/s1/search')).toHaveLength(0);
  expect(
    server.calls.some((call) => /gizli/i.test(decodeURIComponent(call.path) + call.body)),
  ).toBe(false);
});

test('search asks the server, says when it fails, and goes to what it found', async () => {
  await open();
  server.answers['GET /servers/s1/search'] = () => [500, 'down'];
  await fireEvent.press(screen.getByTestId('chat-search'));
  await fireEvent.changeText(await screen.findByTestId('search'), 'mer');
  await fireEvent.press(await screen.findByTestId('retry'));
  server.answers['GET /servers/s1/search'] = {
    messages: [byBora('m0', 'eski mermer')],
    total_count: 1,
  };
  await fireEvent.changeText(screen.getByTestId('search'), 'merm');
  const found = await screen.findByTestId('found-m0');
  server.answers[`GET ${BASE}/messages`] = ({ path }: { path: string }) => [
    200,
    path.includes('around=m0')
      ? { messages: [byBora('m0', 'eski mermer')], has_more: false, has_more_after: true }
      : { messages: [byBora('m1', 'sonraki')], has_more: false, has_more_after: false },
  ];
  const newest = () =>
    sent('GET', `${BASE}/messages`).filter(({ path }) => !/around=|after=/.test(path)).length;
  const before = newest();
  await fireEvent.press(found);
  await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe('Chat'));
  const rows = await screen.findAllByTestId('message-row-m0');
  expect(rows.length).toBeGreaterThan(0);
  expect(screen.getByTestId('jump-to-present')).toBeTruthy();
  expect(newest()).toBe(before);

  await act(async () => useMessageStore.getState().fetchNewerMessages('c1'));
  expect(await screen.findByText('sonraki')).toBeTruthy();
});

test('a thread starts from a message, opens, and is read-only once archived', async () => {
  const thread = {
    ...channel,
    id: 't1',
    name: 'plan',
    type: 'thread',
    parent_channel_id: 'c1',
    starter_message_id: 'm2',
    archived_at: null,
    reply_count: 0,
  };
  await open(byBora('m2', 'plan yapalım'));
  server.answers[`GET ${BASE}/threads`] = { threads: [] };
  server.answers[`POST ${BASE}/threads`] = () => [403, 'no'];
  await choose('m2', 'thread');
  await fireEvent.changeText(await screen.findByTestId('thread-name'), 'plan');
  await fireEvent.press(screen.getByTestId('thread-create'));
  await waitFor(() => expect(sent('POST', `${BASE}/threads`)).toHaveLength(1));
  await waitFor(() =>
    expect(screen.getByTestId('thread-create').props.accessibilityState.busy).toBe(false),
  );
  expect(screen.getByTestId('thread-name').props.value).toBe('plan');

  server.answers[`POST ${BASE}/threads`] = thread;
  server.answers['GET /servers/s1/threads/t1'] = thread;
  server.answers['GET /servers/s1/channels/t1/messages'] = { messages: [], has_more: false };
  await fireEvent.press(screen.getByTestId('thread-create'));
  expect(await screen.findByTestId('thread-source')).toBeTruthy();

  // Threads are not in the list of channels, and stay open when it is loaded again.
  await act(async () => useChannelStore.getState().fetchChannels('s1'));
  const inThread = byBora('t1m', 'konu içinde', { channel_id: 't1' });
  await push('message_create', inThread);
  expect(await screen.findByText('konu içinde')).toBeTruthy();
  await waitFor(() => expect(useReadStateStore.getState().unreadCounts.t1 ?? 0).toBe(0));
  await waitFor(() =>
    expect(sent('POST', '/servers/s1/channels/t1/read').at(-1)?.body).toContain('t1m'),
  );

  server.answers['GET /servers/s1/channels/t1/messages'] = {
    messages: [inThread],
    has_more: false,
  };
  await push('message_create', {
    ...inThread,
    id: 't2m',
    content: messageLink({ kind: 'channel', serverId: 's1', channelId: 't1', messageId: 't1m' }),
  });
  await fireEvent.press(await screen.findByRole('link'));
  await waitFor(() =>
    expect(server.calls.some(({ path }) => /t1\/messages.*around=t1m/.test(path))).toBe(true),
  );
  expect(navigation.getRootState()!.routes.filter(isThread)).toHaveLength(1);
  expect(await screen.findByText('konu içinde')).toBeTruthy();

  await act(async () =>
    useThreadStore
      .getState()
      .remember({ ...thread, type: 'thread', archived_at: '2026-12-25T10:00:00Z' } as never, 's1'),
  );
  expect(await screen.findByTestId('thread-archived')).toBeTruthy();
});

test('a link to a thread not seen yet opens it; a refused one ends at the server', async () => {
  const link = (channelId: string) =>
    messageLink({ kind: 'channel', serverId: 's1', channelId, messageId: 't1m' });
  server.answers['GET /servers/s1/threads/t1'] = {
    ...channel,
    id: 't1',
    name: 'plan',
    type: 'thread',
    parent_channel_id: 'c1',
    archived_at: null,
  };
  server.answers['GET /servers/s1/threads/t2'] = () => [403, 'no'];
  server.answers['GET /servers/s1/channels/t1/messages'] = {
    messages: [byBora('t1m', 'konu içinde', { channel_id: 't1' })],
    has_more: false,
  };
  await open(byBora('m2', link('t2')), byBora('m3', link('t1')));
  const linkIn = (id: string) => within(screen.getByTestId(`message-row-${id}`)).getByRole('link');
  const refused = linkIn('m2');
  await fireEvent.press(linkIn('m3'));
  expect(await screen.findByText('konu içinde')).toBeTruthy();
  expect(useUIStore.getState().destination).toMatchObject({ channelId: 't1', label: 'plan' });

  await fireEvent.press(refused);
  await waitFor(() => expect(navigation.getRootState()!.routes).toHaveLength(1));
  const tabs = navigation.getRootState()!.routes[0]!.state!;
  expect(tabs.routes[tabs.index!]!.name).toBe('Servers');
  expect(useServerStore.getState().activeServerId).toBe('s1');
  expect(screen.getByTestId('channel-genel')).toBeTruthy();
  expect(sent('GET', '/servers/s1/threads/t2')).toHaveLength(1);
  expect(sent('GET', '/servers/s1/channels/t2/messages')).toHaveLength(0);
});

test('a reminder is set and a message is reported', async () => {
  await open(byBora('m2', 'toplantı'));
  server.answers['POST /users/me/reminders'] = () => [500, 'down'];
  await choose('m2', 'reminder');
  await fireEvent.press(await screen.findByTestId('remind-tomorrow'));
  await fireEvent.press(screen.getByTestId('remind-save'));
  await waitFor(() => expect(sent('POST', '/users/me/reminders')).toHaveLength(1));
  expect(screen.getByTestId('remind-save')).toBeTruthy();
  server.answers['POST /users/me/reminders'] = { id: 'r1', status: 'scheduled' };
  await fireEvent.press(screen.getByTestId('remind-save'));
  await waitFor(() => expect(screen.queryByTestId('remind-save')).toBeNull());
  const [first, second] = sent('POST', '/users/me/reminders').map((call) => JSON.parse(call.body));
  expect(second.request_id).toBe(first.request_id);

  await choose('m2', 'report');
  await fireEvent.press(await screen.findByTestId('reason-spam'));
  await fireEvent.changeText(screen.getByTestId('report-text'), 'aynı bağlantıyı sürekli atıyor');
  await fireEvent.press(screen.getByTestId('report-send'));
  await waitFor(() =>
    expect(server.calls.some((c) => c.method === 'POST' && /report/.test(c.path))).toBe(true),
  );
});

test('a bot is asked to act on a message', async () => {
  server.answers['GET /servers/s1/application-actions'] = {
    actions: [{ id: 'a1', name: 'Çevir', application_id: 'app', application_name: 'Bot' }],
  };
  const path = `${BASE}/messages/m2/application-actions/a1`;
  server.answers[`POST ${path}`] = { id: 'i1', status: 'pending' };
  server.answers['GET /application-invocations/i1'] = {
    id: 'i1',
    status: 'succeeded',
    result_text: 'Çevrildi',
  };
  await open(byBora('m2', 'hello'));
  await choose('m2', 'applications');
  await fireEvent.press(await screen.findByTestId('application-0'));
  await waitFor(() => expect(sent('POST', path)).toHaveLength(1));
  expect(await screen.findByText('Çevrildi', {}, { timeout: 3000 })).toBeTruthy();
});

test('an unsent text is there again after leaving, with its mention', async () => {
  await open();
  await type('selam @bo');
  await fireEvent.press(await screen.findByTestId('suggest-bora'));
  expect(screen.getByTestId('composer').props.value).toBe('selam @bora ');
  await act(async () => navigation.goBack());
  await openChannel();
  expect(screen.getByTestId('composer').props.value).toBe('selam @bora ');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(sent('POST', `${BASE}/messages`)).toHaveLength(1));
  expect(sent('POST', `${BASE}/messages`)[0]!.body).toContain('<@u2>');
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
});

test('a message still on its way leaves the draft of another channel alone', async () => {
  await open();
  server.answers['GET /servers/s1/channels/c2/messages'] = { messages: [], has_more: false };
  const { fetch } = globalThis;
  let arrive = () => {};
  const arrived = new Promise<void>((done) => (arrive = done));
  globalThis.fetch = (async (url: string, init?: RequestInit) => {
    if (init?.method === 'POST' && String(url).endsWith(`${BASE}/messages`)) await arrived;
    return fetch(url, init);
  }) as typeof globalThis.fetch;
  try {
    await type('bir');
    await fireEvent.press(screen.getByTestId('send'));
    await act(async () => navigation.goBack());
    await fireEvent.press(await screen.findByTestId('channel-duyuru'));
    await fireEvent.changeText(await screen.findByTestId('composer'), 'iki');
    await act(async () => arrive());
    await waitFor(() => expect(sent('POST', `${BASE}/messages`)).toHaveLength(1));
  } finally {
    globalThis.fetch = fetch;
  }
  expect(screen.getByTestId('composer').props.value).toBe('iki');
  await act(async () => navigation.goBack());
  await openChannel();
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
});

test('a GIF goes out by itself and leaves the draft', async () => {
  const gif = (kind: string) => `https://static.klipy.com/ii/${kind}.gif`;
  server.answers['GET /gifs/trending'] = {
    results: [
      { id: 'g1', title: 'dans', preview_url: gif('xs'), url: gif('md'), width: 1, height: 1 },
    ],
    has_next: false,
  };
  await open();
  await type('taslak');
  await fireEvent.press(screen.getByTestId('open-expressions'));
  await fireEvent.press(await screen.findByTestId('expression-gif'));
  await fireEvent.press(await screen.findByTestId('gif-g1'));
  await waitFor(() => expect(sent('POST', `${BASE}/messages`)).toHaveLength(1));
  expect(sent('POST', `${BASE}/messages`)[0]!.body).toContain(gif('md'));
  expect(screen.getByTestId('composer').props.value).toBe('taslak');
});

test('who is timed out cannot write until it is over', async () => {
  await open();
  await push('member_timeout', {
    server_id: 's1',
    user_id: 'u1',
    expires_at: new Date(Date.now() + 600_000).toISOString(),
  });
  expect(await screen.findByTestId('timed-out')).toBeTruthy();
  expect(screen.getByTestId('composer').props.editable).toBe(false);
  await push('member_timeout_remove', { server_id: 's1', user_id: 'u1' });
  await waitFor(() => expect(screen.getByTestId('composer').props.editable).toBe(true));
});

test('the pictures of a message open as a gallery, a video plays in its place', async () => {
  await open();
  await push('message_create', {
    ...message('m4', ''),
    attachments: [
      picture('a1', 'bir.png'),
      picture('a2', 'iki.png'),
      { ...picture('a3', 'film.mp4'), file_url: '/api/uploads/a3.mp4', mime_type: 'video/mp4' },
    ],
  });
  await fireEvent.press(await screen.findByTestId('picture-bir.png'));
  expect(await screen.findByTestId('viewer')).toBeTruthy();
  await fireEvent.press(await screen.findByTestId('viewer-next'));
  jest.replaceProperty(Platform, 'OS', 'android');
  await fireEvent.press(screen.getByTestId('viewer-menu'));
  await fireEvent.press(await screen.findByTestId('viewer-forward'));
  expect(await screen.findByTestId('forward')).toBeTruthy();
  expect(screen.queryByTestId('viewer')).toBeNull();
  await fireEvent.press(await screen.findByTestId('play-film.mp4'));
  expect(await screen.findByTestId('player-film.mp4')).toBeTruthy();
});
