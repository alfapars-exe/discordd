import { Text } from 'react-native';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { NavigationContainer } from '@react-navigation/native';
import { HeaderHeightContext } from '@react-navigation/elements';
import { fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import { ChatContext, type ChatContextValue } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { message, user } from '../../test/app';
import { Conversation } from './Conversation';

jest.mock('../Session', () => ({ useSocket: () => ({ connectionStatus: 'connected' }) }));

afterEach(() => {
  useComposerDraftStore.setState({ drafts: {} });
  useAuthStore.setState({ user: null });
});

const chat = (more: Partial<ChatContextValue>): ChatContextValue => ({
  mode: 'dm',
  channelId: 'd1',
  channelName: 'Bora',
  messages: [message('m1', 'selam') as never],
  isLoading: false,
  isLoadingMore: false,
  hasMore: false,
  hasMoreAfter: false,
  replyingTo: null,
  scrollToMessageId: null,
  typingUsers: [],
  sendMessage: jest.fn(async () => true),
  editMessage: jest.fn(async () => true),
  deleteMessage: jest.fn(async () => true),
  fetchMessages: jest.fn(async () => {}),
  fetchOlderMessages: jest.fn(async () => {}),
  fetchNewerMessages: jest.fn(async () => {}),
  jumpToPresent: jest.fn(),
  toggleReaction: jest.fn(),
  setReplyingTo: jest.fn(),
  setScrollToMessageId: jest.fn(),
  sendTyping: jest.fn(),
  pinMessage: jest.fn(async () => {}),
  unpinMessage: jest.fn(async () => {}),
  isMessagePinned: () => false,
  addFilesRef: { current: null },
  canSend: true,
  canManageMessages: false,
  showRoleColors: false,
  members: [{ ...user, roles: [] } as never],
  ...more,
});
const show = (value: ChatContextValue, more: object = {}) =>
  render(
    <SafeAreaProvider
      initialMetrics={{
        frame: { x: 0, y: 0, width: 390, height: 800 },
        insets: { top: 0, bottom: 0, left: 0, right: 0 },
      }}
    >
      <NavigationContainer>
        <HeaderHeightContext.Provider value={56}>
          <ChatContext.Provider value={value}>
            <Conversation encrypted={false} welcome="" placeholder="yaz" kind="group" {...more} />
          </ChatContext.Provider>
        </HeaderHeightContext.Provider>
      </NavigationContainer>
    </SafeAreaProvider>,
  );

test('a conversation without a server hides, replaces and sends through its context', async () => {
  const forward = jest.fn();
  const value = chat({});
  await show(value, { actions: { pin: false, report: false, forward } });
  await fireEvent(await screen.findByTestId('message-row-m1'), 'longPress');
  expect(await screen.findByTestId('message-reply')).toBeTruthy();
  for (const hidden of ['pin', 'report', 'thread', 'applications'])
    expect(screen.queryByTestId(`message-${hidden}`)).toBeNull();
  await fireEvent.press(screen.getByTestId('message-forward'));
  await waitFor(() => expect(forward).toHaveBeenCalledWith(value.messages[0]));
  await fireEvent.changeText(screen.getByTestId('composer'), 'merhaba');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(value.sendMessage).toHaveBeenCalledWith('merhaba', [], undefined));
});

test('a notice takes the place of the composer; a jump is cleared once made', async () => {
  const value = chat({ scrollToMessageId: 'm1', hasMoreAfter: true });
  const onRead = jest.fn();
  await show(value, { notice: <Text>kapalı</Text>, onRead });
  expect(await screen.findByText('kapalı')).toBeTruthy();
  expect(screen.queryByTestId('composer')).toBeNull();
  await waitFor(() => expect(value.setScrollToMessageId).toHaveBeenCalledWith(null));
  expect(onRead).not.toHaveBeenCalled();
  await fireEvent.press(screen.getByTestId('jump-to-present'));
  expect(value.jumpToPresent).toHaveBeenCalled();
});

test('in a DM only own messages can be deleted, though everyone may pin', async () => {
  useAuthStore.setState({ user: user as never });
  const theirs = { ...message('m2', 'naber'), user_id: 'u2' };
  await show(
    chat({ canManageMessages: true, messages: [message('m1', 'selam'), theirs] as never }),
  );
  await fireEvent(await screen.findByTestId('message-row-m2'), 'longPress');
  expect(await screen.findByTestId('message-pin')).toBeTruthy();
  expect(screen.queryByTestId('message-delete')).toBeNull();
  await fireEvent.press(screen.getByTestId('message-reply'));
  await fireEvent(screen.getByTestId('message-row-m1'), 'longPress');
  expect(await screen.findByTestId('message-delete')).toBeTruthy();
});

test('an encrypted message whose version is gone says so', async () => {
  const sealed = { ...message('m1', ''), content: null, encryption_version: 1 };
  const outdated = { ...sealed, id: 'm2', decryption_error: 'version_unavailable' };
  await show(chat({ messages: [sealed, outdated] as never }));
  expect(await screen.findByText('Şifreli mesaj bu cihazda kullanılamıyor')).toBeTruthy();
  expect(screen.getByText(/^Şifreli mesajın bu sürümü bu cihazda açılamıyor/)).toBeTruthy();
});
