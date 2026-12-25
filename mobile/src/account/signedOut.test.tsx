import { BackHandler } from 'react-native';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import App from '../App';
import { sent, server, user } from '../../test/app';
import { answerWithCodes, fails } from './codedErrors';

beforeAll(answerWithCodes);

const type = (id: string, text: string) => fireEvent.changeText(screen.getByTestId(id), text);
const press = (id: string) => fireEvent.press(screen.getByTestId(id));
const bodies = (path: string) => sent('POST', path).map(({ body }) => JSON.parse(body));
const session = () => ({
  access_token: `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 's', user_id: 'u1' }))}.x`,
  refresh_token: '',
  user,
});

async function start() {
  await render(<App />);
  await screen.findByTestId('login-name');
}
async function logIn() {
  await start();
  await type('login-name', 'ada');
  await type('login-password', 'correct horse');
  await press('login-submit');
}

test('asks for the second factor and takes a recovery code', async () => {
  server.answers['POST /auth/login'] = ({ body }: { body: string }) => {
    const { mfa_code } = JSON.parse(body);
    if (!mfa_code) return fails(401, 'MFA_REQUIRED');
    if (mfa_code !== 'ABCD-EFGH')
      return fails(401, 'MFA_INVALID', 'invalid or already used verification code');
    return [200, session()];
  };
  await logIn();
  await screen.findByTestId('login-code');
  expect(screen.queryByTestId('login-error')).toBeNull();
  await type('login-code', '000000');
  await press('login-submit');
  expect(await screen.findByTestId('login-error')).toHaveTextContent(/geçersiz veya kullanılmış/);
  await type('login-code', 'ABCD-EFGH');
  await press('login-submit');
  expect(await screen.findByTestId('tab-you')).toBeTruthy();
});

test('a disabled account comes back only when the person says so', async () => {
  server.answers['POST /auth/login'] = ({ body }: { body: string }) =>
    JSON.parse(body).reactivate ? [200, session()] : fails(403, 'ACCOUNT_DISABLED');
  await logIn();
  const restore = await screen.findByTestId('login-restore');
  await press('login-submit');
  expect(bodies('/auth/login')).toHaveLength(1);
  await fireEvent(restore, 'valueChange', true);
  await press('login-submit');
  expect(await screen.findByTestId('tab-you')).toBeTruthy();
  expect(bodies('/auth/login')[1]).toMatchObject({ reactivate: true });
});

test('registers after checking the form, and says when a name is taken', async () => {
  let taken = true;
  server.answers['POST /auth/register'] = () =>
    taken ? [409, 'already exists: username already taken'] : [201, session()];
  await start();
  await press('login-register');
  await type('register-name', 'ada');
  await type('register-email', 'ada@example.com');
  await type('register-password', 'long enough');
  await type('register-again', 'something else');
  await press('register-submit');
  expect(bodies('/auth/register')).toHaveLength(0);
  await fireEvent(screen.getByTestId('register-agree'), 'valueChange', true);
  await press('register-submit');
  expect(await screen.findByTestId('register-error')).toHaveTextContent('Şifreler eşleşmiyor');
  await type('register-again', 'long enough');
  await press('register-submit');
  await waitFor(() =>
    expect(screen.getByTestId('register-error')).toHaveTextContent(/zaten alınmış/),
  );
  taken = false;
  await press('register-submit');
  expect(await screen.findByTestId('tab-you')).toBeTruthy();
  expect(bodies('/auth/register')[1]).toEqual({
    username: 'ada',
    password: 'long enough',
    email: 'ada@example.com',
  });
});

test('shows the terms before registering', async () => {
  await start();
  await press('login-register');
  await press('register-terms');
  expect(await screen.findByText('Koşulların Kabulü')).toBeTruthy();
});

test('resets a forgotten password with the link from the email', async () => {
  server.answers['POST /auth/reset-password'] = ({ body }: { body: string }) =>
    JSON.parse(body).token === 'a+b' ? [200, {}] : [400, 'invalid or expired token'];
  await start();
  await press('login-forgot');
  await type('forgot-name', 'ada');
  await press('forgot-submit');
  expect(await screen.findByText('E-postanı kontrol et!')).toBeTruthy();
  expect(bodies('/auth/forgot-password')).toEqual([{ identifier: 'ada' }]);

  await press('forgot-have-link');
  await type('reset-link', 'old');
  await type('reset-password', 'long enough');
  await type('reset-again', 'long enough');
  await press('reset-submit');
  expect(await screen.findByTestId('reset-error')).toHaveTextContent(/süresi dolmuş/);
  await type('reset-link', 'https://hichat.example/reset-password?token=a%2Bb');
  await press('reset-submit');
  expect(await screen.findByText('Şifre başarıyla sıfırlandı!')).toBeTruthy();
  await press('back-to-login');
  expect(screen.getByTestId('login-name')).toBeTruthy();
});

test('verifies an address with the link from the email', async () => {
  const token = 'ab'.repeat(32);
  server.answers['POST /auth/verify-email'] = () => fails(400, 'EMAIL_VERIFICATION_INVALID');
  await start();
  await press('login-verify');
  await type('verify-link', 'nonsense');
  await press('verify-submit');
  expect(sent('POST', '/auth/verify-email')).toHaveLength(0);
  await type('verify-link', `https://hichat.example/verify-email#token=${token}`);
  await press('verify-submit');
  await waitFor(() => expect(bodies('/auth/verify-email')).toEqual([{ token }]));
  expect(await screen.findByTestId('verify-error')).toBeTruthy();
  server.answers['POST /auth/verify-email'] = { verified: true };
  await press('verify-submit');
  expect(await screen.findByTestId('verify-done')).toBeTruthy();
});

test('the back button of the phone goes back to signing in', async () => {
  let back: () => unknown = () => {};
  const listen = jest.spyOn(BackHandler, 'addEventListener').mockImplementation((_, handler) => {
    back = () => handler({} as never);
    return { remove() {} };
  });
  await start();
  await press('login-forgot');
  await press('forgot-have-link');
  await act(async () => void back());
  expect(screen.getByTestId('forgot-name')).toBeTruthy();
  await act(async () => void back());
  expect(screen.getByTestId('login-name')).toBeTruthy();
  listen.mockRestore();
});

test('waits for a sleeping server and signs in when it is up', async () => {
  let asleep = true;
  server.answers['POST /auth/login'] = () =>
    asleep ? [503, 'service_unavailable: HTTP 503'] : [200, session()];
  server.answers['GET /health'] = () => {
    asleep = false;
    return [200, { status: 'ok' }];
  };
  await logIn();
  expect(await screen.findByTestId('tab-you')).toBeTruthy();
  expect(bodies('/auth/login').length).toBeGreaterThan(1);
});
