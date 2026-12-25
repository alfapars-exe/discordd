import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import App from './App';
import { useAuthStore } from '../../client/src/stores/authStore';

const user = { id: 'u1', username: 'ada', display_name: 'Ada', avatar_url: null, status: 'online' };
const channel = { id: 'c1', name: 'genel', type: 'text', category_id: null, position: 0 };
const message = (id: string, content: string) => ({
  id,
  channel_id: 'c1',
  server_id: 's1',
  user_id: 'u1',
  content,
  created_at: '2026-12-25T09:00:00Z',
  edited_at: null,
  reply_to_id: null,
  referenced_message: null,
  author: user,
  attachments: [],
  mentions: [],
  role_mentions: [],
  reactions: [],
  encryption_version: 0,
});
const token = `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 'session', user_id: 'u1' }))}.x`;

type Call = { method: string; path: string; headers: Record<string, string>; body: string };
const calls: Call[] = [];
let encrypted = false;

/** A HiChat server that knows one account, one server and one channel. */
function answer({ method, path, body }: Call): [number, unknown] {
  if (path === '/auth/refresh') return [401, { success: false, error: 'no session' }];
  if (path === '/auth/login') {
    const { password } = JSON.parse(body);
    return password === 'correct horse'
      ? [200, { success: true, data: { access_token: token, refresh_token: '', user } }]
      : [401, { success: false, error: 'invalid username or password' }];
  }
  if (path === '/users/me') return [200, { success: true, data: user }];
  if (path === '/auth/ws-ticket') return [200, { success: true, data: { ticket: 'once' } }];
  if (path === '/servers/s1')
    return [200, { success: true, data: { id: 's1', name: 'Ev', e2ee_enabled: encrypted } }];
  if (path === '/servers/s1/channels')
    return [
      200,
      {
        success: true,
        data: [{ category: { id: '', name: '', position: 0 }, channels: [channel] }],
      },
    ];
  if (path.startsWith('/servers/s1/channels/c1/messages')) {
    if (method === 'POST') {
      const data = encrypted
        ? { ...message('m2', ''), content: null, ...JSON.parse(body) }
        : message('m2', 'selam');
      return [201, { success: true, data }];
    }
    return [
      200,
      { success: true, data: { messages: [message('m1', 'merhaba')], has_more: false } },
    ];
  }
  if (path.includes('/sender-key-recipients')) return [200, { success: true, data: [] }];
  return [200, { success: true, data: null }];
}

async function openChannel() {
  await waitFor(() => expect(Socket.last?.url).toMatch(/^wss:.*\/ws\?ticket=once$/));
  await act(async () => {
    Socket.last.onopen?.();
    Socket.last.onmessage?.({
      data: JSON.stringify({
        op: 'ready',
        seq: 1,
        d: { servers: [{ id: 's1', name: 'Ev', icon_url: null }], online_user_ids: ['u1'] },
      }),
    });
  });
  await fireEvent.press(await screen.findByTestId('channel-genel'));
  expect(await screen.findByText('merhaba')).toBeTruthy();
}

const posted = () =>
  calls.filter((call) => call.method === 'POST' && /\/channels\/c1\/messages/.test(call.path));

class Socket {
  static readonly OPEN = 1;
  static last: Socket;
  readyState = 1;
  onopen?: () => void;
  onmessage?: (event: { data: string }) => void;
  onclose?: () => void;
  constructor(readonly url: string) {
    Socket.last = this;
  }
  send() {}
  close() {
    this.readyState = 3;
  }
}

beforeAll(() => {
  globalThis.WebSocket = Socket as unknown as typeof WebSocket;
  globalThis.fetch = (async (url: string, init: RequestInit = {}) => {
    const call = {
      method: init.method ?? 'GET',
      path: String(url).replace(/^.*?\/api/, ''),
      headers: init.headers as Record<string, string>,
      body: String(init.body ?? ''),
    };
    calls.push(call);
    const [status, body] = answer(call);
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }) as typeof fetch;
});

afterEach(async () => {
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
});

test('signs in, opens a channel, reads and writes', async () => {
  await render(<App />);
  await fireEvent.changeText(await screen.findByTestId('login-name'), 'ada');
  await fireEvent.changeText(screen.getByTestId('login-password'), 'wrong');
  await fireEvent.press(screen.getByTestId('login-submit'));
  expect(await screen.findByTestId('login-error')).toBeTruthy();

  await fireEvent.changeText(screen.getByTestId('login-password'), 'correct horse');
  await fireEvent.press(screen.getByTestId('login-submit'));
  await screen.findByTestId('connection');
  const login = calls.filter((call) => call.path === '/auth/login').at(-1);
  expect(new Headers(login?.headers).get('X-HiChat-Client')).toBe('capacitor');

  await openChannel();

  await act(async () => {
    Socket.last.onmessage?.({
      data: JSON.stringify({ op: 'message_create', seq: 2, d: message('m3', 'canlı mesaj') }),
    });
  });
  expect(await screen.findByText('canlı mesaj')).toBeTruthy();

  await fireEvent.changeText(screen.getByTestId('composer'), 'selam');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(posted()).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
});

test('an encrypted channel shows what it sends, the server gets only ciphertext', async () => {
  encrypted = true;
  calls.length = 0;
  await render(<App />);
  await fireEvent.changeText(await screen.findByTestId('login-name'), 'ada');
  await fireEvent.changeText(screen.getByTestId('login-password'), 'correct horse');
  await fireEvent.press(screen.getByTestId('login-submit'));
  await openChannel();

  await fireEvent.changeText(await screen.findByTestId('composer'), 'gizli söz');
  await fireEvent.press(screen.getByTestId('send'));
  expect(await screen.findByText('gizli söz')).toBeTruthy();
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
  const [{ body }] = posted();
  expect(JSON.parse(body)).toMatchObject({ encryption_version: 1 });
  expect(calls.some((call) => call.body.includes('gizli'))).toBe(false);
});
