import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import { launchImageLibrary } from 'react-native-image-picker';
import { useE2EEStore } from '../../client/src/stores/e2eeStore';
import { useUIStore } from '../../client/src/stores/uiStore';
import App from './App';
import { navigation } from './navigation';
import { connect, message, openChannel, push, sent, server, signIn, user } from '../test/app';

const posted = () => sent('POST', '/servers/s1/channels/c1/messages');

test('signs in, opens a channel, reads and writes', async () => {
  await render(<App />);
  await fireEvent.changeText(await screen.findByTestId('login-name'), 'ada');
  await fireEvent.changeText(screen.getByTestId('login-password'), 'wrong');
  await fireEvent.press(screen.getByTestId('login-submit'));
  expect(await screen.findByTestId('login-error')).toBeTruthy();

  await fireEvent.changeText(screen.getByTestId('login-password'), 'correct horse');
  await fireEvent.press(screen.getByTestId('login-submit'));
  await screen.findByTestId('connection');
  const login = sent('POST', '/auth/login').at(-1);
  expect(new Headers(login?.headers).get('X-HiChat-Client')).toBe('capacitor');

  await connect();
  await openChannel();

  await push('message_create', message('m3', 'canlı mesaj'));
  expect(await screen.findByText('canlı mesaj')).toBeTruthy();

  await fireEvent.changeText(screen.getByTestId('composer'), 'selam');
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(posted()).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
});

test('an encrypted channel shows what it sends, the server gets only ciphertext', async () => {
  server.encrypted = true;
  await signIn();
  await openChannel();

  await fireEvent.changeText(await screen.findByTestId('composer'), 'gizli söz');
  await fireEvent.press(screen.getByTestId('send'));
  expect(await screen.findByText('gizli söz')).toBeTruthy();
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
  const [{ body }] = posted();
  expect(JSON.parse(body)).toMatchObject({ encryption_version: 1 });
  expect(server.calls.some((call) => call.body.includes('gizli'))).toBe(false);
});

test('files are chosen, sent and shown', async () => {
  jest.mocked(launchImageLibrary).mockResolvedValue({
    assets: [{ uri: 'file:///tmp/kedi.png', fileName: 'kedi.png', type: 'image/png', fileSize: 9 }],
  });
  await signIn();
  await openChannel();
  await fireEvent.press(screen.getByTestId('attach'));
  await fireEvent.press(await screen.findByTestId('attach-photos'));
  expect(await screen.findByText(/kedi\.png/)).toBeTruthy();
  await fireEvent.press(screen.getByTestId('send'));
  await waitFor(() => expect(posted()).toHaveLength(1));
  await waitFor(() => expect(screen.queryByText(/kedi\.png/)).toBeNull());

  const file = {
    id: 'a1',
    filename: 'köpek.png',
    file_url: '/api/uploads/a1.png',
    file_size: 9,
    mime_type: 'image/png',
  };
  await push('message_create', { ...message('m4', ''), attachments: [file] });
  const picture = await screen.findByTestId('picture-köpek.png');
  expect(picture).toBeTruthy();
  // Someone else's picture waits for a tap.
  // A tap counts for this device only, so its keys have to be there first.
  await waitFor(() => expect(useE2EEStore.getState().localDeviceId).toBeTruthy(), {
    timeout: 15_000,
  });
  await push('message_create', {
    ...message('m5', ''),
    user_id: 'u2',
    author: { ...user, id: 'u2', username: 'can' },
    attachments: [{ ...file, id: 'a2', filename: 'kuş.png' }],
  });
  await fireEvent.press(await screen.findByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-kuş.png')).toBeTruthy();
}, 30_000);

test('the shared code knows which conversation is open, and can open one', async () => {
  const open = () => useUIStore.getState().destination;
  await signIn();
  expect(open().type).toBe('friends');
  await openChannel();
  expect(open()).toMatchObject({ type: 'text', channelId: 'c1' });
  await act(async () => navigation.goBack());
  await waitFor(() => expect(open().type).toBe('friends'));

  await act(async () => useUIStore.getState().openTab('c1', 'text', 'genel'));
  expect(await screen.findByText('merhaba')).toBeTruthy();
  await act(async () => useUIStore.getState().closeDestination('c1'));
  expect(await screen.findByTestId('channel-genel')).toBeTruthy();
  expect(navigation.getCurrentRoute()?.name).toBe('Servers');
});
