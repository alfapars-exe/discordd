import { fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import App from './App';
import { connect, message, openChannel, push, sent, server, signIn } from '../test/app';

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
