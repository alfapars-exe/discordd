import { Platform } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { launchImageLibrary } from 'react-native-image-picker';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { navigation } from '../navigation';
import { sent, server, signIn, type Call } from '../../test/app';
import { choose, open, press, storePreferences } from './testing';

const ticket = {
  id: 't1',
  user_id: 'u1',
  type: 'bug',
  subject: 'Ses gelmiyor',
  content: 'Görüşmede ses gelmiyor.',
  status: 'open',
  created_at: '2026-12-01T09:00:00Z',
  updated_at: '2026-12-01T09:00:00Z',
  reply_count: 1,
};
const reply = {
  id: 'y1',
  ticket_id: 't1',
  user_id: 'u9',
  is_admin: true,
  content: 'Bakıyoruz.',
  created_at: '2026-12-02T09:00:00Z',
  username: 'destek',
};
const list = '/feedback';
const type = async (id: string, text: string) =>
  fireEvent.changeText(await screen.findByTestId(id), text);
const goBack = () => act(async () => navigation.goBack());

beforeEach(() => {
  storePreferences();
  server.answers[`GET ${list}`] = { tickets: [ticket], total: 1 };
  server.answers['GET /feedback/t1'] = { ticket, replies: [reply] };
});

test('feedback: a new one is written, guarded against leaving, and sent', async () => {
  server.answers['POST /feedback'] = () => [500, 'down'];
  await signIn();
  await open('feedback');
  await screen.findByTestId('feedback-t1');
  await press('feedback-new');
  await choose('feedback-type', 'suggestion');
  await type('feedback-subject', ' Koyu tema ');
  await type('feedback-content', 'kısa');
  expect(screen.getByTestId('feedback-send')).toBeDisabled();
  await type('feedback-content', 'Biraz daha koyu olsun.');
  await goBack();
  await press('confirm-no');
  await press('feedback-send');
  expect(await screen.findByTestId('feedback-problem')).toBeTruthy();
  server.answers['POST /feedback'] = ticket;
  await press('feedback-send');
  expect(await screen.findByTestId('feedback-notice')).toBeTruthy();
  expect(screen.queryByTestId('feedback-subject')).toBeNull();
  expect(JSON.parse(sent('POST', '/feedback').at(-1)!.body)).toEqual({
    type: 'suggestion',
    subject: 'Koyu tema',
    content: 'Biraz daha koyu olsun.',
  });
});

test('feedback: read, answered and deleted; back leads to the list first', async () => {
  server.answers['POST /feedback/t1/reply'] = {
    ...reply,
    id: 'y2',
    is_admin: false,
    content: 'Sağ olun.',
  };
  server.answers['DELETE /feedback/t1'] = { message: 'ok' };
  await signIn();
  await open('feedback');
  await press('feedback-t1');
  expect(await screen.findByText('Bakıyoruz.')).toBeTruthy();
  await goBack();
  expect(await screen.findByTestId('feedback-new')).toBeTruthy();
  await press('feedback-t1');
  await type('feedback-reply', 'Sağ olun.');
  await press('feedback-reply-send');
  expect(await screen.findByTestId('feedback-reply-y2')).toBeTruthy();
  server.answers[`GET ${list}`] = { tickets: [], total: 0 };
  await waitFor(() => expect(screen.getByTestId('feedback-delete')).toBeEnabled());
  await press('feedback-delete');
  await press('confirm-yes');
  expect(await screen.findByTestId('feedback-empty')).toBeTruthy();
});

test('feedback: a closed one takes no answer', async () => {
  server.answers['GET /feedback/t1'] = { ticket: { ...ticket, status: 'closed' }, replies: [] };
  await signIn();
  await open('feedback');
  await press('feedback-t1');
  expect(await screen.findByTestId('feedback-delete')).toBeTruthy();
  expect(screen.queryByTestId('feedback-reply')).toBeNull();
});

test('feedback: a list that fails is not shown as empty; more is loaded on request', async () => {
  server.answers[`GET ${list}`] = () => [500, 'down'];
  await signIn();
  await open('feedback');
  expect(await screen.findByTestId('feedback-problem')).toBeTruthy();
  expect(screen.queryByTestId('feedback-empty')).toBeNull();
  server.answers[`GET ${list}`] = ({ path }: Call) => {
    const tickets = path.endsWith('offset=0') ? [ticket] : [ticket, { ...ticket, id: 't0' }];
    return [200, { tickets, total: 2 }];
  };
  await press('feedback-retry');
  await press('feedback-more');
  expect(await screen.findByTestId('feedback-t0')).toBeTruthy();
  expect(screen.getAllByTestId('feedback-t1')).toHaveLength(1);
});

test('feedback: without access to the photos the page says so; other files are left out', async () => {
  const library = jest.mocked(launchImageLibrary);
  library.mockResolvedValueOnce({ errorCode: 'permission' });
  await signIn();
  await open('feedback');
  await press('feedback-new');
  await press('picture-add');
  expect(await screen.findByTestId('pictures-problem')).toBeTruthy();
  library.mockResolvedValueOnce({
    assets: [
      { uri: 'file:///a.png', fileName: 'a.png', type: 'image/png', fileSize: 3 },
      { uri: 'file:///b.bmp', fileName: 'b.bmp', type: 'image/bmp', fileSize: 3 },
    ],
  });
  await press('picture-add');
  expect(await screen.findByText('a.png')).toBeTruthy();
  expect(screen.queryByText('b.bmp')).toBeNull();
  expect(screen.queryByTestId('pictures-problem')).toBeNull();
  await press('picture-drop-0');
  expect(screen.queryByText('a.png')).toBeNull();
});

test('diagnostics: the report keeps its text when it fails, and is sent with the log', async () => {
  server.answers['POST /feedback'] = () => [500, 'down'];
  await signIn();
  await open('diagnostics');
  await type('diagnostics-description', 'Ses yok');
  expect(screen.getByTestId('diagnostics-send')).toBeDisabled();
  await type('diagnostics-description', 'Hiç ses gelmiyor');
  await press('diagnostics-send');
  expect(await screen.findByTestId('diagnostics-problem')).toBeTruthy();
  expect(screen.getByTestId('diagnostics-description').props.value).toBe('Hiç ses gelmiyor');
  server.answers['POST /feedback'] = ticket;
  await waitFor(() => expect(screen.getByTestId('diagnostics-send')).toBeEnabled());
  await press('diagnostics-send');
  expect(await screen.findByTestId('diagnostics-notice')).toBeTruthy();
  expect(screen.getByTestId('diagnostics-description').props.value).toBe('');
  expect(sent('POST', '/diagnostics-report')).toHaveLength(2);
});

test('says what the phone can do and what only a computer can', async () => {
  await signIn();
  await open('diagnostics');
  const row = async (name: string) => screen.findByTestId(`capability-${name}`);
  for (const name of ['media', 'output'])
    expect(await row(name)).toHaveTextContent(/Destekleniyor/);
  // On an iPhone, which these tests stand for.
  expect(await row('screen')).toHaveTextContent(/kullanılamıyor.*henüz ekran paylaşamıyor/);
  for (const name of ['systemAudio', 'notifications', 'startup', 'tray', 'globalShortcuts'])
    expect(await row(name)).toHaveTextContent(/kullanılamıyor/);
  expect(await row('systemHelper')).toHaveTextContent(/Bilgisayardaki HiChat/);
});

test('diagnostics: the log is saved as a file', async () => {
  jest.replaceProperty(Platform, 'OS', 'android');
  await signIn();
  await open('diagnostics');
  await press('diagnostics-save');
  expect(await screen.findByTestId('diagnostics-notice')).toBeTruthy();
  const { saved } = BlobUtil as unknown as { saved: { name: string; content: Buffer }[] };
  await waitFor(() => expect(saved).toHaveLength(1));
  expect(saved[0]!.name).toMatch(/^hichat-diagnostics-.*\.json$/);
  expect(JSON.parse(String(saved[0]!.content)).kind).toBe('hichat-diagnostics');
});
