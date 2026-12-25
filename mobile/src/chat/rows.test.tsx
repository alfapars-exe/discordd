import { AppState } from 'react-native';
import { act, fireEvent, screen } from '@testing-library/react-native';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { message, openChannel, push, server, signIn } from '../../test/app';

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

test('what cannot be decrypted says so and offers no copy', async () => {
  server.encrypted = true;
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', null, { encryption_version: 1 }));
  await fireEvent(await screen.findByTestId('message-row-m2'), 'longPress');
  expect(await screen.findByTestId('message-reply')).toBeTruthy();
  expect(screen.queryByTestId('message-copy')).toBeNull();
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
  const own = () => read.mock.calls.filter(([, id]) => id === 'm2').length;
  const before = own();
  await act(async () => change('active'));
  expect(own()).toBe(before + 1);
});
