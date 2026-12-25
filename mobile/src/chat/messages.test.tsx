import { Linking } from 'react-native';
import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { message, openChannel, push, sent, server, signIn, user } from '../../test/app';

const BASE = '/servers/s1/channels/c1';
const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const byBora = (id: string, content: string, more: object = {}) => ({
  ...message(id, content),
  user_id: 'u2',
  author: bora,
  ...more,
});
const member = (person: object, permissions: number) => ({
  ...person,
  roles: [],
  joined_at: '2026-01-01T00:00:00Z',
  effective_permissions: permissions,
});
const READ = Permissions.ViewChannel | Permissions.ReadMessages;
const WRITE = READ | Permissions.SendMessages;
const allow = (permissions: number) => {
  server.answers['GET /servers/s1/members'] = [member(user, permissions), member(bora, WRITE)];
  server.answers[`GET ${BASE}/permissions`] = [];
};
const messages = (...list: object[]) => {
  server.answers[`GET ${BASE}/messages`] = {
    messages: [message('m1', 'merhaba'), ...list],
    has_more: false,
  };
};
const hold = async (id: string) => {
  await fireEvent(screen.getByTestId(`message-row-${id}`), 'longPress');
};
const choose = async (id: string, action: string) => {
  await hold(id);
  await fireEvent.press(await screen.findByTestId(`message-${action}`));
};
const open = async (...list: object[]) => {
  messages(...list);
  await signIn();
  await openChannel();
};

beforeEach(() => allow(WRITE));
afterEach(() => {
  useComposerDraftStore.setState({ drafts: {} });
  useDeveloperSettingsStore.setState({ developerMode: false });
  jest.restoreAllMocks();
});

test('words, code, spoilers, mentions and links are shown as the web shows them', async () => {
  const web = jest.spyOn(Linking, 'openURL').mockResolvedValue(true);
  await open(
    byBora('m2', '**kalın** ||sır|| <@u1> https://example.com/a javascript:alert(1)'),
    byBora('m3', '```\nlet a = 1;\n```'),
  );
  expect(screen.getByText('kalın')).toBeTruthy();
  expect(screen.getByText('@Ada')).toBeTruthy();
  expect(screen.getByTestId('code-block')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('spoiler'));
  expect(screen.getByText('sır')).toBeTruthy();
  await fireEvent.press(screen.getByText('https://example.com/a'));
  expect(web.mock.calls).toEqual([['https://example.com/a']]);
  expect(screen.queryByRole('link', { name: /javascript/ })).toBeNull();
});

test('a reply names its message, goes with the next one, and a failed one stays', async () => {
  await open(byBora('m2', 'nasılsın'));
  await choose('m2', 'reply');
  expect(await screen.findByTestId('cancel-reply')).toBeTruthy();
  server.answers[`POST ${BASE}/messages`] = () => [500, 'down'];
  await fireEvent.changeText(screen.getByTestId('composer'), 'iyiyim');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(sent('POST', `${BASE}/messages`)).toHaveLength(1));
  expect(sent('POST', `${BASE}/messages`)[0]!.body).toContain('m2');
  await waitFor(() => expect(screen.getByTestId('composer').props.editable).toBe(true));
  expect(screen.getByTestId('composer').props.value).toBe('iyiyim');
  expect(screen.getByTestId('cancel-reply')).toBeTruthy();
});

test('reactions are added from the menu and taken back with a press', async () => {
  const path = '/servers/s1/messages/m2/reactions';
  await open(byBora('m2', 'pasta', { reactions: [{ emoji: '👍', count: 1, users: ['u1'] }] }));
  await fireEvent.press(screen.getByTestId('reaction-👍'));
  await waitFor(() => expect(server.calls.some((c) => c.path.startsWith(path))).toBe(true));
  await choose('m2', 'reaction');
  await fireEvent.press(await screen.findByTestId('quick-❤️'));
  await waitFor(() => expect(server.calls.filter((c) => c.path.startsWith(path)).length).toBe(2));
  expect(server.calls.at(-1)!.body).toContain('❤️');
});

test('own messages are edited and deleted, others only by who may', async () => {
  await open(byBora('m2', 'benim'));
  await hold('m2');
  expect(await screen.findByTestId('message-reply')).toBeTruthy();
  expect(screen.queryByTestId('message-edit')).toBeNull();
  expect(screen.queryByTestId('message-delete')).toBeNull();
  expect(screen.queryByTestId('message-pin')).toBeNull();
  expect(screen.queryByTestId('message-copy-id')).toBeNull();

  await choose('m1', 'edit');
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe('merhaba'));
  server.answers[`PATCH /servers/s1/messages/m1`] = () => [500, 'down'];
  await fireEvent.changeText(screen.getByTestId('composer'), 'merhabalar');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(sent('PATCH', '/servers/s1/messages/m1')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('composer').props.editable).toBe(true));
  expect(screen.getByTestId('composer').props.value).toBe('merhabalar');
  await fireEvent.press(screen.getByTestId('cancel-edit'));
  expect(screen.getByTestId('composer').props.value).toBe('');

  await choose('m1', 'delete');
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(sent('DELETE', '/servers/s1/messages/m1')).toHaveLength(1));
  await push('message_delete', { id: 'm1', channel_id: 'c1' });
  expect(screen.queryByText('merhaba')).toBeNull();
});

test('a moderator pins, saves and copies the id; the pin is on the pins page', async () => {
  allow(WRITE | Permissions.ManageMessages);
  useDeveloperSettingsStore.setState({ developerMode: true });
  const pin = {
    id: 'p1',
    message_id: 'm2',
    channel_id: 'c1',
    created_at: '2026-12-25T10:00:00Z',
    message: byBora('m2', 'önemli'),
  };
  await open(byBora('m2', 'önemli'));
  await choose('m2', 'pin');
  await waitFor(() => expect(sent('POST', `${BASE}/messages/m2/pin`)).toHaveLength(1));
  server.answers[`GET ${BASE}/pins`] = [pin];
  await push('message_pin', pin);
  expect(await screen.findByTestId('pinned-mark')).toBeTruthy();
  await choose('m2', 'copy-id');
  await choose('m2', 'save');
  await waitFor(() =>
    expect(server.calls.some((c) => c.method === 'POST' && /saved/.test(c.path))).toBe(true),
  );

  await fireEvent.press(screen.getByTestId('chat-more'));
  await fireEvent.press(await screen.findByTestId('chat-pins'));
  expect(await screen.findByTestId('found-m2')).toBeTruthy();
  await fireEvent.press(await screen.findByTestId('unpin-m2'));
  await waitFor(() => expect(sent('DELETE', `${BASE}/messages/m2/pin`)).toHaveLength(1));
});

test('reading waits for the newest message, and marking unread is not undone', async () => {
  const read = jest.spyOn(useReadStateStore.getState(), 'markAsRead');
  await open(byBora('m2', 'yeni'));
  await waitFor(() => expect(sent('POST', `${BASE}/read`).length).toBeGreaterThan(0));
  server.answers[`POST ${BASE}/unread`] = { unread_count: 1 };
  await choose('m2', 'mark-unread');
  await waitFor(() => expect(useReadStateStore.getState().unreadCounts.c1).toBe(1));
  read.mockClear();
  await fireEvent.changeText(screen.getByTestId('composer'), 'a');
  expect(read).not.toHaveBeenCalled();
});

test('a line stands above what was unread', async () => {
  messages(byBora('m2', 'yeni'));
  await signIn();
  await screen.findByTestId('channel-genel');
  useReadStateStore.setState({ unreadCounts: { c1: 1 } });
  await openChannel();
  expect(await screen.findByTestId('unread-line')).toBeTruthy();
});

test('without the right to write there are no files and messages are not sent', async () => {
  allow(READ);
  await open();
  await waitFor(() =>
    expect(screen.getByTestId('attach').props.accessibilityState?.disabled).toBe(true),
  );
  await fireEvent.changeText(screen.getByTestId('composer'), 'olmaz');
  await fireEvent.press(screen.getByTestId('send'));
  expect(sent('POST', `${BASE}/messages`)).toHaveLength(0);
});

test('a channel that may no longer be read closes', async () => {
  await open();
  const everyone = { id: 'r1', name: 'everyone', position: 0, permissions: 0 };
  await push('member_update', { ...member(user, 0), server_id: 's1', roles: [everyone] });
  expect(await screen.findByTestId('retry')).toBeTruthy();
  expect(screen.queryByText('merhaba')).toBeNull();
});
