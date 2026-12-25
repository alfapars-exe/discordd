import Clipboard from '@react-native-clipboard/clipboard';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { navigation } from '../navigation';
import { sent, server, signIn } from '../../test/app';
import { open, press, storePreferences, toggle } from './testing';

const bot = {
  id: 'b1',
  username: 'hava',
  display_name: 'Hava',
  created_at: '2026-12-01T09:00:00Z',
  is_bot: true,
};
const request = {
  id: 'r1',
  application_id: 'b2',
  application_username: 'zar',
  application_name: 'Zar',
  from_user_id: 'u2',
  from_name: 'Can',
  to_user_id: 'u1',
  created_at: '2026-12-01T09:00:00Z',
  expires_at: '2026-12-30T09:00:00Z',
};
const body = (method: string, path: string) => JSON.parse(sent(method, path).at(-1)!.body);
const type = async (id: string, text: string) =>
  fireEvent.changeText(await screen.findByTestId(id), text);

beforeEach(() => {
  storePreferences();
  server.answers['GET /bots'] = { bots: [bot] };
  server.answers['GET /application-transfer-requests'] = { requests: [] };
  server.answers['GET /application-manifests'] = { applications: [] };
});

async function openApplications() {
  await signIn();
  await open('applications');
  await waitFor(() => expect(screen.getByTestId('apps-refresh')).toBeEnabled());
}

test('a new bot: its token is shown once, can be copied and is not lost by leaving', async () => {
  server.answers['POST /bots'] = { bot: { ...bot, id: 'b9', username: 'yeni' }, token: 'gizli' };
  await openApplications();
  await type('app-username', 'yeni');
  await type('app-name', 'Yeni');
  await press('app-create');
  expect(await screen.findByText('gizli')).toBeTruthy();
  expect(body('POST', '/bots')).toEqual({ username: 'yeni', display_name: 'Yeni' });
  await press('app-token-copy');
  expect(Clipboard.setString).toHaveBeenCalledWith('gizli');
  await act(async () => navigation.goBack());
  await press('confirm-no');
  expect(screen.getByTestId('app-token')).toBeTruthy();
  await press('app-token-saved');
  expect(screen.queryByTestId('app-token')).toBeNull();
  expect(screen.getByTestId('app-b9')).toBeTruthy();
});

test('test mode and actions are saved, and a saved action can be tried', async () => {
  server.answers['PUT /bots/b1/manifest'] = {
    application_id: 'b1',
    description: 'Hava durumu',
    test_mode: true,
    updated_at: '2026-12-02T09:00:00Z',
    actions: [{ id: 'a1', application_id: 'b1', name: 'sor', label: 'Sor', context: 'message' }],
  };
  server.answers['POST /bots/b1/actions/a1/test'] = () => [409, 'offline'];
  await openApplications();
  await press('app-b1');
  await press('app-manifest');
  await type('app-description', 'Hava durumu');
  await toggle('app-test-mode', true);
  await type('app-action-name', 'so r');
  await type('app-action-label', 'Sor');
  expect(screen.getByTestId('app-action-add')).toBeDisabled();
  await type('app-action-name', 'SOR');
  await press('app-action-add');
  expect(screen.queryByTestId('app-test-sor')).toBeNull();
  await act(async () => navigation.goBack());
  await press('confirm-no');
  await press('app-manifest-save');
  expect(await screen.findByTestId('apps-notice')).toBeTruthy();
  expect(body('PUT', '/bots/b1/manifest')).toEqual({
    description: 'Hava durumu',
    test_mode: true,
    actions: [{ name: 'sor', label: 'Sor', context: 'message' }],
  });
  await press('app-manifest');
  await press('app-test-sor');
  expect(await screen.findByTestId('apps-problem')).toBeTruthy();
  expect(sent('POST', '/bots/b1/actions/a1/test')).toHaveLength(1);
});

test('tokens are taken back, a bot becomes a game, and is offered to someone', async () => {
  server.answers['POST /bots/b1/revoke'] = {};
  server.answers['POST /bots/b1/game-identity'] = { application_id: 'b1' };
  server.answers['POST /bots/b1/transfer-requests'] = request;
  await openApplications();
  await press('app-b1');
  await press('app-revoke');
  await press('confirm-yes');
  await waitFor(() => expect(sent('POST', '/bots/b1/revoke')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('app-register-game')).toBeEnabled());
  await press('app-register-game');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('app-register-game')).toBeNull());
  await waitFor(() => expect(screen.getByTestId('app-transfer')).toBeEnabled());
  await press('app-transfer');
  await type('app-recipient', 'can');
  await press('app-transfer-send');
  await waitFor(() => expect(screen.queryByTestId('app-recipient')).toBeNull());
  expect(body('POST', '/bots/b1/transfer-requests')).toEqual({ recipient_username: 'can' });
});

test('removing needs the password, the word and consent; a refusal keeps the bot', async () => {
  server.answers['POST /bots/b1/remove'] = () => [403, 'no'];
  await openApplications();
  await press('app-b1');
  await press('app-remove');
  await type('app-remove-password', 'parola');
  await type('app-remove-text', 'REMOVE');
  expect(screen.getByTestId('app-remove-now')).toBeDisabled();
  await toggle('app-remove-consent', true);
  await press('app-remove-now');
  await press('confirm-yes');
  expect(await screen.findByTestId('apps-problem')).toBeTruthy();
  expect(screen.getByTestId('app-b1')).toBeTruthy();
  server.answers['POST /bots/b1/remove'] = {
    removed: true,
    shared_history: 'retained',
    personal_asset_cleanup: 'queued',
  };
  await waitFor(() => expect(screen.getByTestId('app-remove-now')).toBeEnabled());
  await press('app-remove-now');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('app-b1')).toBeNull());
  expect(body('POST', '/bots/b1/remove')).toEqual({
    expected_user_id: 'u1',
    expected_application_id: 'b1',
    password: 'parola',
    code: '',
    confirm: true,
    confirm_text: 'REMOVE',
  });
});

test('a bot handed over by someone is accepted with a new token', async () => {
  server.answers['GET /application-transfer-requests'] = { requests: [request] };
  server.answers['POST /application-transfer-requests/r1/resolve'] = {
    accepted: true,
    token: 'taze',
  };
  await openApplications();
  // Taking over worked; only the list could not be loaded afterwards.
  server.answers['GET /bots'] = () => [500, 'down'];
  await press('transfer-accept-r1');
  expect(await screen.findByText('taze')).toBeTruthy();
  expect(screen.queryByTestId('transfer-accept-r1')).toBeNull();
  expect(screen.getByTestId('apps-notice')).toHaveTextContent(/Sahiplik kabul edildi/);
  expect(screen.getByTestId('apps-problem')).toHaveTextContent(/listesi alınamadı/);
});

test('a list that could not be loaded is not shown as empty', async () => {
  server.answers['GET /bots'] = () => [500, 'down'];
  await openApplications();
  expect(screen.getByTestId('apps-problem')).toBeTruthy();
  expect(screen.queryByText('Sahip olduğun uygulama yok.')).toBeNull();
});
