import { AppState } from 'react-native';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { channel, message, openChannel, push, sent, server, signIn } from '../../test/app';

const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const byBora = (id: string, content: string | null, more: object = {}) => ({
  ...message(id, ''),
  content,
  user_id: 'u2',
  author: bora,
  ...more,
});
const GIF = 'https://static.klipy.com/ii/a.gif';
const prefer = (data: object) =>
  act(async () => usePreferencesStore.setState((s) => ({ data: { ...s.data, ...data } })));

afterEach(() => {
  useComposerDraftStore.setState({ drafts: {} });
  usePreferencesStore.setState({ data: {} });
  jest.restoreAllMocks();
});

test('words of an ignored person wait for a tap', async () => {
  await signIn();
  await openChannel();
  await prefer({ privacy: { ignoredUsers: { u2: true } } });
  await push('message_create', byBora('m2', 'gürültü'));
  await fireEvent.press(await screen.findByTestId('show-message'));
  expect(await screen.findByText('gürültü')).toBeTruthy();
});

test('a GIF of someone else stays closed until it is asked for, and always where it is blocked', async () => {
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', GIF));
  expect(screen.queryByTestId('gif')).toBeNull();
  await fireEvent.press(await screen.findByTestId('reveal-media'));
  expect(await screen.findByTestId('gif')).toBeTruthy();
  await prefer({
    privacy: { sensitiveMedia: { channels: 'block' }, disturbingMedia: { channels: 'block' } },
  });
  expect(screen.queryByTestId('gif')).toBeNull();
  expect(screen.queryByTestId('reveal-media')).toBeNull();
});

test('a message that cannot be decrypted has nothing to copy, and its file is not forwarded', async () => {
  server.encrypted = true;
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: '', name: '', position: 0 },
      channels: [{ ...channel, effective_permissions: 0x7fffff }],
    },
  ];
  await signIn();
  await openChannel();
  await push(
    'message_create',
    byBora('m2', null, {
      encryption_version: 1,
      attachments: [
        { id: 'a1', filename: 'x', file_url: '/api/uploads/x', file_size: 9, mime_type: null },
      ],
    }),
  );
  await fireEvent(await screen.findByTestId('message-row-m2'), 'longPress');
  expect(await screen.findByTestId('message-reply')).toBeTruthy();
  expect(screen.queryByTestId('message-copy')).toBeNull();
  await fireEvent.press(screen.getByTestId('message-forward'));
  await fireEvent.press(await screen.findByTestId('forward-channel-c1'));
  await waitFor(() => expect(useToastStore.getState().toasts.at(-1)?.type).toBe('error'));
  expect(sent('POST', '/servers/s1/channels/c1/messages')).toHaveLength(0);
});

test('nothing counts as read while the app is in the background', async () => {
  let change: (state: 'active' | 'background') => void = () => {};
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_, listener) => {
    const before = change;
    change = (state) => {
      before(state);
      listener(state);
    };
    return { remove: () => {} } as ReturnType<typeof AppState.addEventListener>;
  });
  await signIn();
  await openChannel();
  const read = jest.fn();
  await act(async () => {
    useReadStateStore.setState({ markAsRead: read });
    change('background');
  });
  await push('message_create', byBora('m2', 'geç geldi'));
  expect(await screen.findByText('geç geldi')).toBeTruthy();
  expect(read).not.toHaveBeenCalled();
  expect(useReadStateStore.getState().unreadCounts.c1).toBe(1);
  await act(async () => change('active'));
  expect(read).toHaveBeenCalledWith('c1', 'm2');
});
