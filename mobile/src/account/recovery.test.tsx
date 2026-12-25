import { act, screen, waitFor } from '@testing-library/react-native';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { sent, server, signIn, user } from '../../test/app';
import { bodies, openSettings, press, type } from './testHelp';

const words = 'turuncu deniz feneri 47';
const ready = () => waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
const ask = () => act(() => useE2EEStore.setState({ showRecoveryPrompt: true }));

test('backs the keys up behind a password and gets them back with it', async () => {
  await signIn();
  await ready();
  await openSettings('encryption');
  await type('recovery-password', '123456');
  await type('recovery-password-again', '123456');
  await press('save-recovery-password');
  expect(await screen.findByTestId('recovery-error')).toBeTruthy();
  expect(sent('PUT', '/e2ee/key-backup')).toHaveLength(0);

  await type('recovery-password', words);
  await type('recovery-password-again', words);
  await press('save-recovery-password');
  await waitFor(() => expect(sent('PUT', '/e2ee/key-backup')).toHaveLength(1), { timeout: 60000 });
  const [backup] = bodies('PUT', '/e2ee/key-backup');
  expect(JSON.stringify(backup)).not.toContain(words);
  await waitFor(() => expect(useE2EEStore.getState().hasRecoveryBackup).toBe(true));
  server.answers['GET /e2ee/key-backup'] = backup;

  await ask();
  await press('recovery-restore');
  await type('restore-password', 'not the one');
  await press('restore-keys');
  await waitFor(() => expect(screen.getByTestId('restore-error')).toBeTruthy(), { timeout: 60000 });
  await type('restore-password', words);
  await press('restore-keys');
  await waitFor(() => expect(screen.queryByTestId('restore-keys')).toBeNull(), { timeout: 60000 });
  expect(useE2EEStore.getState().initStatus).toBe('ready');
}, 180000);

test('says so when the server does not keep the backup', async () => {
  server.answers['PUT /e2ee/key-backup'] = () => [500, 'no'];
  await signIn();
  await ready();
  await ask();
  await press('recovery-new');
  await type('recovery-password', words);
  await type('recovery-password-again', words);
  await press('save-recovery-password');
  await waitFor(() => expect(screen.getByTestId('recovery-error')).toBeTruthy(), {
    timeout: 60000,
  });
  expect(screen.getByTestId('recovery-password').props.value).toBe(words);
  await press('recovery-back');
  await press('recovery-later');
  await waitFor(() => expect(screen.queryByTestId('recovery-later')).toBeNull());
}, 90000);

test('welcomes a new account once, before anything about keys', async () => {
  const fresh = { ...user, has_seen_welcome: false };
  server.answers['GET /users/me'] = fresh;
  server.answers['POST /auth/login'] = {
    access_token: `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 's', user_id: 'u1' }))}.x`,
    refresh_token: '',
    user: fresh,
  };
  await signIn();
  await ask();
  expect(screen.queryByTestId('recovery-later')).toBeNull();
  await press('welcome-close');
  expect(await screen.findByTestId('recovery-later')).toBeTruthy();
  expect(screen.queryByTestId('welcome-close')).toBeNull();
  expect(server.calls.filter(({ path }) => /welcome/.test(path))).toHaveLength(1);
});
