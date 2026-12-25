import { Linking, Share } from 'react-native';
import { act, screen, waitFor } from '@testing-library/react-native';
import { navigation } from '../navigation';
import { sent, server, signIn, user } from '../../test/app';
import { answerWithCodes, fails } from './codedErrors';
import { bodies, openSettings, press, session, turn, type } from './testHelp';

beforeAll(answerWithCodes);

const at = 1766600000;
const error = async () => screen.findByTestId('error');

async function open(section: string) {
  await signIn();
  await openSettings(section);
}

test('changes the address and keeps what was typed when the password is wrong', async () => {
  server.answers['PUT /users/me/email'] = () => [
    401,
    'unauthorized: current password is incorrect',
  ];
  await open('security-email');
  server.answers['POST /auth/refresh'] = session();
  await type('new-email', 'nope');
  await type('proof-password', 'wrong');
  await press('change-email');
  expect(sent('PUT', '/users/me/email')).toHaveLength(0);
  await type('new-email', ' ada@example.com ');
  await press('change-email');
  expect(await screen.findByText('Mevcut şifre hatalı')).toBeTruthy();
  expect(screen.getByTestId('new-email').props.value).toBe(' ada@example.com ');
  server.answers['PUT /users/me/email'] = { email: 'ada@example.com' };
  await press('change-email');
  await waitFor(() =>
    expect(screen.getByTestId('current-email')).toHaveTextContent(/ada@example.com/),
  );
  expect(bodies('PUT', '/users/me/email').at(-1)).toMatchObject({ new_email: 'ada@example.com' });
});

test('a new password ends this sign-in', async () => {
  server.answers['POST /users/me/password'] = { message: 'ok' };
  await open('security-password');
  await type('proof-password', 'correct horse');
  await type('new-password', 'short');
  await type('new-password-again', 'short');
  await press('change-password');
  expect(await error()).toBeTruthy();
  await type('new-password', 'long enough');
  await type('new-password-again', 'long enough');
  await press('change-password');
  expect(await screen.findByTestId('login-name')).toBeTruthy();
  expect(bodies('POST', '/users/me/password')).toHaveLength(1);
});

test('asks for a verification message once and then waits', async () => {
  const state = {
    email: 'ada@example.com',
    generation: 3,
    verified: false,
    verified_at: null,
    delivery_available: true,
    retry_after: 0,
  };
  server.answers['GET /users/me/email-verification'] = state;
  server.answers['POST /users/me/email-verification'] = () => {
    server.answers['GET /users/me/email-verification'] = { ...state, retry_after: 60 };
    return [202, { accepted: true }];
  };
  await open('security-email-verification');
  await press('send-verification');
  expect(await screen.findByText(/60 saniye sonra/)).toBeTruthy();
  expect(screen.getByTestId('send-verification')).toBeDisabled();
  expect(bodies('POST', '/users/me/email-verification')[0]).toMatchObject({ generation: 3 });
});

test('sets up the second factor, shows the recovery codes once and turns it off again', async () => {
  const uri = 'otpauth://totp/HiChat:ada?secret=TESTKEY';
  const opened = jest.spyOn(Linking, 'openURL').mockRejectedValue(new Error('no app'));
  server.answers['GET /users/me/mfa'] = { enabled: false, recovery_remaining: 0 };
  server.answers['POST /users/me/mfa/setup'] = {
    setup_id: 'x',
    secret: 'TESTKEY',
    uri,
    expires_at: at,
  };
  server.answers['POST /users/me/mfa/confirm'] = ({ body }: { body: string }) =>
    JSON.parse(body).code === '123456'
      ? [200, { recovery_codes: ['AAAA-1111', 'BBBB-2222'] }]
      : fails(401, 'MFA_INVALID');
  server.answers['POST /users/me/mfa/disable'] = { enabled: false, recovery_remaining: 0 };
  await open('security-mfa');
  await screen.findByTestId('proof-password');
  await type('proof-password', 'correct horse');
  await press('mfa-begin');
  expect(await screen.findByTestId('mfa-secret')).toHaveTextContent('TESTKEY');
  // The code is drawn on the phone, and its name does not give the key away.
  expect(screen.getByRole('image', { name: 'Doğrulayıcı uygulama için QR kodu' })).toBeTruthy();
  expect(server.calls.map((call) => JSON.stringify(call)).join()).not.toContain('TESTKEY');
  await press('open-authenticator');
  expect(opened).toHaveBeenCalledWith(uri);
  expect(await error()).toHaveTextContent(/doğrulayıcı uygulama yok/);
  await type('proof-code', '000000');
  await press('mfa-confirm');
  expect(await screen.findByText(/Kod geçersiz/)).toBeTruthy();
  await type('proof-code', '123456');
  await press('mfa-confirm');
  expect(await screen.findByTestId('recovery-codes')).toHaveTextContent(/BBBB-2222/);
  await press('codes-saved');
  expect(await screen.findByTestId('mfa-state')).toHaveTextContent(/2 kurtarma kodu/);
  expect(screen.queryByTestId('recovery-codes')).toBeNull();

  await type('proof-password', 'correct horse');
  await type('proof-code', '654321');
  await press('mfa-disable');
  await press('confirm-no');
  expect(sent('POST', '/users/me/mfa/disable')).toHaveLength(0);
  await press('mfa-disable');
  await press('confirm-yes');
  await waitFor(() => expect(screen.getByTestId('mfa-state')).toHaveTextContent('Etkin değil'));
  opened.mockRestore();
});

const signedIn = (id: string, current: boolean) => ({
  id,
  client_type: current ? 'web' : 'electron',
  user_agent: 'Test',
  created_at: at,
  last_active_at: at,
  expires_at: at,
  current,
});

test('ends another sign-in only with the second factor, and this one signs out', async () => {
  server.answers['GET /users/me/sessions'] = {
    sessions: [signedIn('here', true), signedIn('there', false)],
    current_session_id: 'here',
  };
  server.answers['POST /users/me/sessions/there/revoke'] = ({ body }: { body: string }) => {
    if (!JSON.parse(body).code) return fails(401, 'MFA_REQUIRED');
    server.answers['GET /users/me/sessions'] = {
      sessions: [signedIn('here', true)],
      current_session_id: 'here',
    };
    return [200, { revoked_count: 1, current_revoked: false }];
  };
  server.answers['POST /users/me/sessions/here/revoke'] = {
    revoked_count: 1,
    current_revoked: true,
  };
  await open('security-sessions');
  expect(await screen.findByTestId('revoke-there')).toBeDisabled();
  await type('proof-password', 'correct horse');
  await press('revoke-there');
  await press('confirm-yes');
  expect(await screen.findByText(/doğrulayıcı veya kurtarma kodunu girin/)).toBeTruthy();
  await type('proof-code', '123456');
  await press('revoke-there');
  await press('confirm-yes');
  expect(await screen.findByTestId('revoked')).toBeTruthy();
  expect(screen.queryByTestId('revoke-there')).toBeNull();
  expect(screen.getByTestId('revoke-others')).toBeDisabled();
  await type('proof-password', 'correct horse');
  await press('revoke-here');
  await press('confirm-yes');
  expect(await screen.findByTestId('login-name')).toBeTruthy();
});

test('shows bans and timeouts page by page, and an error when they cannot be read', async () => {
  const ban = (id: string) => ({
    kind: 'ban',
    server_id: id,
    server_name: `Sunucu ${id}`,
    reason: '',
    created_at: at,
    expires_at: null,
  });
  server.answers['GET /users/me/account-status'] = ({ path }: { path: string }) => {
    const first = path.includes('offset=0');
    return [
      200,
      {
        platform_banned: false,
        checked_at: at,
        restrictions: [ban(first ? 'a' : 'b')],
        next_offset: first ? 1 : null,
      },
    ];
  };
  await open('security-account-status');
  await press('more');
  expect(await screen.findByTestId('restriction-b')).toBeTruthy();
  expect(screen.getByTestId('restriction-a')).toHaveTextContent(/Süresiz/);
  server.answers['GET /users/me/account-status'] = () => [503, 'down'];
  await press('refresh');
  expect(await screen.findByTestId('load-error')).toBeTruthy();
});

test('disables the account after a second question', async () => {
  server.answers['POST /users/me/disable'] = { disabled: true };
  await open('security-lifecycle');
  await type('proof-password', 'correct horse');
  await press('disable-account');
  await press('confirm-yes');
  expect(await screen.findByTestId('login-name')).toBeTruthy();
  expect(bodies('POST', '/users/me/disable')[0]).toMatchObject({ confirm: true });
});

test('an owned server has to be handed over before the account can go', async () => {
  const status = (owned: boolean) => ({
    platform_admin: false,
    owned_count: owned ? 1 : 0,
    resources: owned ? [{ kind: 'server', id: 's1', name: 'Ev' }] : [],
    next_offset: null,
    checked_at: at,
  });
  const other = { ...user, id: 'u2', username: 'bob', display_name: 'Bob', roles: [] };
  const ev = { id: 's1', name: 'Ev', owner_id: 'u1', e2ee_enabled: false };
  server.answers['GET /users/me/deletion-status'] = status(true);
  server.answers['GET /servers/s1'] = ev;
  server.answers['GET /servers/s1/members'] = [{ ...user, roles: [] }, other];
  server.answers['POST /servers/s1/transfer-ownership'] = () => {
    server.answers['GET /users/me/deletion-status'] = status(false);
    return [200, { ...ev, owner_id: 'u2' }];
  };
  server.answers['POST /users/me/delete'] = () => fails(409, 'ACCOUNT_OWNS_SERVERS');

  await open('security-deletion');
  await press('owned-s1');
  await press('transfer-target');
  expect(screen.queryByTestId('member-u1')).toBeNull();
  await press('member-u2');
  await type('proof-password', 'correct horse');
  await type('type-transfer', 'TRANSFER');
  await turn('agree-transfer', true);
  await press('transfer');
  await press('confirm-yes');

  await screen.findByTestId('type-delete');
  expect(bodies('POST', '/servers/s1/transfer-ownership')[0]).toMatchObject({
    target_user_id: 'u2',
    confirm_text: 'TRANSFER',
  });
  await type('proof-password', 'correct horse');
  await type('type-delete', 'DELETE');
  expect(screen.getByTestId('delete-account')).toBeDisabled();
  await turn('agree-delete', true);
  await press('delete-account');
  await press('confirm-yes');
  expect(await screen.findByText(/Sahiplik veya yöneticilik değişti/)).toBeTruthy();
  expect(screen.getByTestId('delete-account')).toBeDisabled();

  server.answers['POST /users/me/delete'] = {
    deleted: true,
    shared_history: 'retained',
    personal_asset_cleanup: 'queued',
  };
  await press('refresh');
  await waitFor(() => expect(screen.getByTestId('delete-account')).toBeEnabled());
  await press('delete-account');
  await press('confirm-yes');
  expect(await screen.findByTestId('login-name')).toBeTruthy();
});

test('someone who no longer owns the server cannot give it away', async () => {
  server.answers['GET /servers/s1'] = { id: 's1', name: 'Ev', owner_id: 'u2' };
  server.answers['GET /servers/s1/members'] = [];
  await signIn();
  await act(async () => navigation.navigate('TransferServer', { serverId: 's1' }));
  expect(await screen.findByTestId('load-error')).toBeTruthy();
  expect(screen.queryByTestId('proof-password')).toBeNull();
  expect(screen.getByTestId('transfer')).toBeDisabled();
});

test('exports the data, saves it, and says when the export has gone', async () => {
  const share = jest.spyOn(Share, 'share').mockResolvedValue({
    action: 'sharedAction',
    activityType: undefined,
  });
  const job = {
    id: 'job-1',
    status: 'ready',
    created_at: '2026-12-25T09:00:00Z',
    expires_at: '2026-12-26T09:00:00Z',
    attachments_ready: false,
    attachments_status: 'pending',
  };
  server.answers['POST /users/me/data-exports'] = () => [500, 'failed'];
  await open('security-export');
  await press('create-export');
  expect(await screen.findByText('Dışa aktarım hazırlanamadı.')).toBeTruthy();
  server.answers['POST /users/me/data-exports'] = job;
  server.answers['GET /users/me/data-exports/job-1'] = {
    ...job,
    attachments_ready: true,
    attachments_status: 'ready',
  };
  await press('create-export');
  await press('download-export');
  expect(await screen.findByText('Dışa aktarım indirilmeye hazır.')).toBeTruthy();
  await waitFor(() => expect(sent('GET', '/users/me/data-exports/job-1/download')).toHaveLength(1));
  await waitFor(() => expect(share).toHaveBeenCalledTimes(1));
  await screen.findByTestId('download-attachments', {}, { timeout: 3000 });
  server.answers['GET /users/me/data-exports/job-1/attachments'] = () => [404, 'gone'];
  server.answers['GET /users/me/data-exports/job-1'] = () => [404, 'gone'];
  await press('download-attachments');
  await waitFor(() => expect(screen.queryByTestId('download-export')).toBeNull());
});

test('recording of one’s voice in clips is off until it is allowed', async () => {
  server.answers['GET /users/me/preferences'] = {
    user_id: 'u1',
    updated_at: '',
    data: { privacy: { ignoredUsers: { u9: true } } },
  };
  await open('security');
  expect(screen.getByTestId('clip-consent').props.value).toBe(false);
  await turn('clip-consent', true);
  await waitFor(() => expect(sent('PATCH', '/users/me/preferences')).toHaveLength(1), {
    timeout: 3000,
  });
  expect(bodies('PATCH', '/users/me/preferences')[0]).toMatchObject({
    data: { privacy: { clipVoiceConsent: true } },
  });
});
