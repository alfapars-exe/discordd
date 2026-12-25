/**
 * The whole app against a pretend HiChat server, for the tests of every area:
 *
 *   server.answers['GET /friends'] = [friend];         // or (call) => [status, data]
 *   await signIn();
 *   await push('friend_request_create', request);      // a live event
 *   expect(sent('POST', '/friends/requests')).toHaveLength(1);
 */
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import App from '../src/App';
import { useAuthStore } from '../../client/src/stores/authStore';

export const user = {
  id: 'u1',
  username: 'ada',
  display_name: 'Ada',
  avatar_url: null,
  status: 'online',
  has_seen_welcome: true,
};
export const channel = { id: 'c1', name: 'genel', type: 'text', category_id: null, position: 0 };
export const message = (id: string, content: string) => ({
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

export type Call = { method: string; path: string; headers: Record<string, string>; body: string };
type Answer = unknown | ((call: Call) => [number, unknown]);
export const server = {
  /** Every request so far, oldest first. */
  calls: [] as Call[],
  encrypted: false,
  /** By "METHOD /path" without the query; anything not listed is answered with null. */
  answers: {} as Record<string, Answer>,
};
export const sent = (method: string, path: string) =>
  server.calls.filter((call) => call.method === method && call.path.split('?')[0] === path);

/** A HiChat server that knows one account, one server and one channel. */
function answer(call: Call): [number, unknown] {
  const { method, path, body } = call;
  const key = `${method} ${path.split('?')[0]}`;
  if (key in server.answers) {
    const known = server.answers[key];
    const [status, data] = typeof known === 'function' ? known(call) : [200, known];
    return [status, status < 400 ? { success: true, data } : { success: false, error: data }];
  }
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
    return [200, { success: true, data: { id: 's1', name: 'Ev', e2ee_enabled: server.encrypted } }];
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
      const data = server.encrypted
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

/** Signs in and waits for the first live event, with one server chosen. */
export async function signIn() {
  await render(<App />);
  await fireEvent.changeText(await screen.findByTestId('login-name'), 'ada');
  await fireEvent.changeText(screen.getByTestId('login-password'), 'correct horse');
  await fireEvent.press(screen.getByTestId('login-submit'));
  await connect();
}

let seq = 0;
/** A live event from the server. */
export async function push(op: string, d: unknown) {
  await act(async () => {
    Socket.last.onmessage?.({ data: JSON.stringify({ op, seq: ++seq, d }) });
  });
}

export async function connect() {
  await waitFor(() => expect(Socket.last?.url).toMatch(/^wss:.*\/ws\?ticket=once$/));
  await act(async () => Socket.last.onopen?.());
  seq = 0;
  await push('ready', {
    servers: [{ id: 's1', name: 'Ev', icon_url: null }],
    online_user_ids: ['u1'],
  });
}

export async function openChannel() {
  await fireEvent.press(await screen.findByTestId('channel-genel'));
  expect(await screen.findByText('merhaba')).toBeTruthy();
}

export class Socket {
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static last: Socket;
  readonly sent: string[] = [];
  readyState = 1;
  onopen?: () => void;
  onmessage?: (event: { data: string }) => void;
  onclose?: () => void;
  constructor(readonly url: string) {
    Socket.last = this;
  }
  send(data: string) {
    this.sent.push(data);
  }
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
    server.calls.push(call);
    const [status, body] = answer(call);
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }) as typeof fetch;
});

afterEach(async () => {
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
  server.calls.length = 0;
  server.encrypted = false;
  server.answers = {};
});
