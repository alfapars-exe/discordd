import Clipboard from '@react-native-clipboard/clipboard';
import { Platform } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { navigation } from '../navigation';
import { channel, message, openChannel, sent, server, signIn, user } from '../../test/app';
import { messageLink } from './links';

const native = BlobUtil as unknown as {
  saved: { name: string; content: Buffer }[];
  answer: () => { status: number; bytes: Uint8Array };
};
const BASE = '/servers/s1/channels/c1';
const WRITE = 0x7fffff;
const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const picture = {
  id: 'a1',
  filename: 'kedi.png',
  file_url: '/api/uploads/a1.png',
  file_size: 3,
  mime_type: 'image/png',
};
const fromBora = {
  ...message('m2', 'önemli söz'),
  user_id: 'u2',
  author: bora,
  attachments: [picture],
};
const copied = Clipboard.setString as jest.Mock;

const open = async () => {
  server.answers['GET /servers/s1/members'] = [
    { ...user, roles: [], effective_permissions: WRITE },
    { ...bora, roles: [], effective_permissions: 0 },
  ];
  server.answers[`GET ${BASE}/permissions`] = [];
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: '', name: '', position: 0 },
      channels: [{ ...channel, topic: 'Günün konusu', effective_permissions: WRITE }],
    },
  ];
  server.answers[`GET ${BASE}/messages`] = {
    messages: [message('m1', 'merhaba'), fromBora],
    has_more: false,
  };
  await signIn();
  await openChannel();
};
const choose = async (action: string) => {
  await fireEvent(screen.getByTestId('message-row-m2'), 'longPress');
  await fireEvent.press(await screen.findByTestId(`message-${action}`));
};
const mode = (value: string) =>
  act(async () =>
    usePreferencesStore.setState({
      data: {
        privacy: { sensitiveMedia: { channels: value }, disturbingMedia: { channels: 'show' } },
      },
    }),
  );

beforeEach(() => copied.mockClear());
afterEach(() => {
  jest.restoreAllMocks();
  usePreferencesStore.setState({ data: {} });
  useDeveloperSettingsStore.setState({ developerMode: false });
});

test.each([
  ['the text', 'copy', 'önemli söz'],
  [
    'an address the web opens too',
    'copy-link',
    messageLink({ kind: 'channel', serverId: 's1', channelId: 'c1', messageId: 'm2' }),
  ],
  ['the id', 'copy-id', 'm2'],
])('%s of a message goes to the clipboard', async (_, action, text) => {
  useDeveloperSettingsStore.setState({ developerMode: true });
  await open();
  await choose(action);
  await waitFor(() => expect(copied).toHaveBeenCalledWith(text));
});

test('a picture shows who sent it and when, is saved, and closes', async () => {
  await open();
  await mode('show');
  await fireEvent.press(await screen.findByTestId('picture-kedi.png'));
  expect(
    await screen.findByText(`Bora · ${formatFullDateTime(fromBora.created_at, 'tr')}`),
  ).toBeTruthy();
  jest.replaceProperty(Platform, 'OS', 'android');
  jest.spyOn(Platform, 'Version', 'get').mockReturnValue(36);
  native.answer = () => ({ status: 200, bytes: new Uint8Array([1, 2, 3]) });
  await fireEvent.press(screen.getByTestId('viewer-menu'));
  await fireEvent.press(await screen.findByTestId('viewer-save'));
  await waitFor(() =>
    expect(native.saved.at(-1)).toMatchObject({
      name: 'kedi.png',
      content: Buffer.from([1, 2, 3]),
    }),
  );
  await fireEvent.press(screen.getByTestId('viewer-close'));
  expect(screen.queryByTestId('viewer')).toBeNull();
});

test('a picture nothing could classify follows the strictest of the two settings', async () => {
  await open();
  await mode('block');
  expect(screen.queryByTestId('picture-kedi.png')).toBeNull();
  expect(screen.queryByTestId('reveal-media')).toBeNull();
  await mode('blur');
  expect(screen.queryByTestId('picture-kedi.png')).toBeNull();
  await fireEvent.press(await screen.findByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-kedi.png')).toBeTruthy();
});

test('the header leads to the topic, members, saved messages and channel options', async () => {
  await open();
  const more = async (entry: string) => {
    await fireEvent.press(screen.getByTestId('chat-more'));
    await fireEvent.press(await screen.findByTestId(entry));
  };
  const back = () => act(async () => navigation.goBack());
  await fireEvent.press(screen.getByTestId('chat-more'));
  expect(await screen.findByTestId('chat-topic')).toHaveTextContent('Günün konusu');
  await fireEvent.press(screen.getByTestId('chat-members'));
  await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe('Members'));
  await back();
  await more('chat-saved');
  await waitFor(() => expect(navigation.getCurrentRoute()?.name).toBe('Saved'));
  await back();
  await more('chat-channel');
  expect(await screen.findByTestId('channel-mute')).toBeTruthy();
});

test('a thread is archived and opened again; a refusal changes nothing', async () => {
  const thread = {
    ...channel,
    id: 't1',
    name: 'plan',
    type: 'thread',
    parent_channel_id: 'c1',
    starter_message_id: 'm2',
    archived_at: null as string | null,
  };
  server.answers[`GET ${BASE}/threads`] = () => [200, { threads: [thread] }];
  server.answers['PATCH /servers/s1/threads/t1'] = () => [403, 'no'];
  await open();
  await choose('thread');
  const patches = () => sent('PATCH', '/servers/s1/threads/t1').map(({ body }) => JSON.parse(body));
  const press = async (count: number) => {
    await fireEvent.press(await screen.findByTestId('thread-archive'));
    await waitFor(() => expect(patches()).toHaveLength(count));
    await waitFor(() =>
      expect(screen.getByTestId('thread-archive').props.accessibilityState.disabled).toBeFalsy(),
    );
  };
  await press(1);
  expect(useThreadStore.getState().byID.t1?.archived_at ?? null).toBeNull();
  server.answers['PATCH /servers/s1/threads/t1'] = ({ body }: { body: string }) => {
    thread.archived_at = JSON.parse(body).archived ? '2026-12-25T10:00:00Z' : null;
    return [200, { ...thread }];
  };
  await press(2);
  expect(useThreadStore.getState().byID.t1?.archived_at).toBeTruthy();
  await press(3);
  expect(useThreadStore.getState().byID.t1?.archived_at).toBeNull();
  expect(patches()).toEqual([{ archived: true }, { archived: true }, { archived: false }]);
});
