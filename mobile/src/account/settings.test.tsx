import { screen, waitFor } from '@testing-library/react-native';
import { server, signIn, Socket, user } from '../../test/app';
import { bodies, openSettings, press, type } from './testHelp';
import texts from './texts.json';

test('finds a setting by the name of a part of it and opens that page', async () => {
  server.answers['GET /users/me/mfa'] = { enabled: false, recovery_remaining: 0 };
  await signIn();
  await press('tab-you');
  await press('settings');
  await type('settings-search', 'iki aşamalı');
  await press('found-security-mfa');
  expect(await screen.findByTestId('mfa-state')).toBeTruthy();
});

test('says so when no setting matches, and shows the list for an unknown section', async () => {
  await signIn();
  await openSettings('no-such-section');
  expect(await screen.findByTestId('section-security')).toBeTruthy();
  await type('settings-search', 'qqqq');
  expect(screen.getByText('Sonuç bulunamadı')).toBeTruthy();
  expect(screen.queryByTestId('section-security')).toBeNull();
});

test('tells the others the chosen presence', async () => {
  await signIn();
  await press('tab-you');
  await press('presence');
  await press('presence-dnd');
  const last = JSON.parse(Socket.last.sent.at(-1)!);
  expect(last).toMatchObject({ op: 'presence_update', d: { status: 'dnd' } });
  expect(last.d.is_auto).toBeFalsy();
});

test('keeps a custom status that could not be saved, then saves and clears it', async () => {
  server.answers['PATCH /users/me/profile'] = () => [500, 'internal'];
  await signIn();
  await press('tab-you');
  await press('custom-status');
  await type('custom-status-text', 'kitap okuyor');
  await press('custom-status-save');
  await waitFor(() => expect(bodies('PATCH', '/users/me/profile')).toHaveLength(1));
  expect(screen.getByTestId('custom-status-text').props.value).toBe('kitap okuyor');

  server.answers['PATCH /users/me/profile'] = ({ body }: { body: string }) => [
    200,
    { ...user, custom_status: JSON.parse(body).custom_status || null },
  ];
  await press('custom-status-save');
  expect(await screen.findByText('kitap okuyor')).toBeTruthy();
  await press('custom-status');
  await press('custom-status-clear');
  await waitFor(() => expect(screen.queryByText('kitap okuyor')).toBeNull());
  expect(bodies('PATCH', '/users/me/profile')[2]).toEqual({ custom_status: '' });
});

test('signs out', async () => {
  await signIn();
  await press('tab-you');
  await press('logout');
  expect(await screen.findByTestId('login-name')).toBeTruthy();
});

test('every text of these pages is there in both languages', () => {
  expect(Object.keys(texts.tr).sort()).toEqual(Object.keys(texts.en).sort());
  expect([...Object.values(texts.tr), ...Object.values(texts.en)].every(Boolean)).toBe(true);
});
