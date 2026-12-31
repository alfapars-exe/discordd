import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { Image } from 'react-native';
import ImageEditor from '@react-native-community/image-editor';
import { launchImageLibrary } from 'react-native-image-picker';
import BlobUtil from 'react-native-blob-util';
import i18n from '../../../client/src/i18n';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { sent, server, signIn, user } from '../../test/app';
import { answerWithCodes, fails } from './codedErrors';
import { navigation } from '../navigation';
import { bodies, openSettings, press, turn, type } from './testHelp';

jest.mock('@react-native-community/image-editor', () => ({
  __esModule: true,
  default: { cropImage: jest.fn() },
}));

beforeAll(answerWithCodes);
afterEach(() => i18n.changeLanguage('tr'));

const PROFILE = '/users/me/profile';
const SHOWCASE = '/users/me/profile-showcase';

/** What the person picks from their photos; `head` is how the file begins. */
async function pick(name: string, head: string, size = 1000) {
  const path = `${BlobUtil.fs.dirs.CacheDir}/${name}`;
  await BlobUtil.fs.writeFile(path, new TextEncoder().encode(head) as never);
  jest.mocked(launchImageLibrary).mockResolvedValueOnce({
    assets: [{ uri: `file://${path}`, fileName: name, type: 'image/png', fileSize: size }],
  });
}

test('keeps what was typed when saving fails, then saves only what changed', async () => {
  server.answers[`PATCH ${PROFILE}`] = () => [500, 'internal'];
  await signIn();
  await openSettings('profile');
  await type('profile-display_name', 'Ada L.');
  await type('profile-bio', ' merhaba\r\n');
  await type('profile-username', 'ada');
  expect(screen.getByTestId('profile-card')).toHaveTextContent(/Ada L\..*@ada.*merhaba/s);
  await press('profile-save');
  await waitFor(() => expect(sent('PATCH', PROFILE)).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('profile-save')).toBeEnabled());
  expect(screen.getByTestId('profile-display_name').props.value).toBe('Ada L.');

  server.answers[`PATCH ${PROFILE}`] = { ...user, display_name: 'Ada L.', bio: 'merhaba' };
  await press('profile-save');
  expect(await screen.findByText('Profil başarıyla güncellendi')).toBeTruthy();
  expect(bodies('PATCH', PROFILE)[1]).toEqual({ display_name: 'Ada L.', bio: 'merhaba' });
  expect(useAuthStore.getState().user?.display_name).toBe('Ada L.');
  expect(screen.getByTestId('profile-save')).toBeDisabled();
});

test('asks before leaving a profile that was not saved', async () => {
  await signIn();
  await openSettings('profile');
  await type('profile-pronouns', 'o/onun');
  await act(async () => navigation.goBack());
  await press('confirm-no');
  expect(screen.getByTestId('profile-pronouns').props.value).toBe('o/onun');
  await act(async () => navigation.goBack());
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('profile-pronouns')).toBeNull());
});

test('takes a colour only when it is one, and changes the language with the profile', async () => {
  server.answers[`PATCH ${PROFILE}`] = { ...user, accent_color: '#1abc9c' };
  await signIn();
  await openSettings('profile');
  await type('accent', '#12');
  expect(screen.getByTestId('profile-save')).toBeDisabled();
  await press('accent-1abc9c');
  await press('profile-language');
  await press('profile-language-en');
  await press('profile-save');
  expect(await screen.findByText('Profile updated successfully')).toBeTruthy();
  expect(bodies('PATCH', PROFILE)).toEqual([{ accent_color: '#1abc9c', language: 'en' }]);
});

test('cuts an avatar, sends a GIF whole and refuses what is too large', async () => {
  jest.spyOn(Image, 'getSize').mockResolvedValue({ width: 1000, height: 2000 } as never);
  jest.mocked(ImageEditor.cropImage).mockResolvedValue({
    uri: 'file:///cache/cut.png',
    size: 500,
  } as Awaited<ReturnType<typeof ImageEditor.cropImage>>);
  server.answers['POST /users/me/avatar'] = { ...user, avatar_url: '/api/uploads/a.png' };
  await signIn();
  await openSettings('profile');

  await pick('big.png', 'PNG', 9 * 1024 * 1024);
  await press('change-avatar');
  expect(await screen.findByText(/^Maksimum 8MB/)).toBeTruthy();

  await pick('me.png', 'PNG');
  jest.mocked(ImageEditor.cropImage).mockRejectedValueOnce(new Error('no memory'));
  await press('change-avatar');
  await waitFor(() => expect(screen.getByTestId('crop-apply')).toBeEnabled());
  await press('crop-apply');
  await waitFor(() => expect(screen.queryByTestId('crop-area')).toBeNull());
  expect(screen.getByText('Avatar yüklenirken hata oluştu')).toBeTruthy();

  await pick('me.png', 'PNG');
  await press('change-avatar');
  const area = await screen.findByTestId('crop-area');
  await waitFor(() => expect(screen.getByTestId('crop-apply')).toBeEnabled());
  const touch = (pageY: number) => ({ nativeEvent: { touches: [{ pageX: 0, pageY }] } });
  await fireEvent(area, 'responderGrant', touch(0));
  // Further than the picture goes: it stops at its upper edge.
  await fireEvent(area, 'responderMove', touch(5000));
  await press('crop-apply');
  await waitFor(() => expect(screen.queryByTestId('crop-area')).toBeNull());
  expect(ImageEditor.cropImage).toHaveBeenCalledWith(
    expect.stringContaining('me.png'),
    expect.objectContaining({ offset: { x: 0, y: 0 }, size: { width: 1000, height: 1000 } }),
  );
  await press('profile-save');
  await waitFor(() => expect(sent('POST', '/users/me/avatar')).toHaveLength(1));
  await waitFor(() =>
    expect(useAuthStore.getState().user?.avatar_url).toMatch(/^\/api\/uploads\/a\.png\?t=\d+$/),
  );

  await pick('moving.gif', 'GIF89a');
  await press('change-avatar');
  await waitFor(() => expect(screen.getByTestId('profile-save')).toBeEnabled());
  expect(screen.queryByTestId('crop-area')).toBeNull();
});

test('keeps a banner the server refused, and takes a saved one away', async () => {
  server.answers['POST /users/me/banner'] = () => [500, 'internal'];
  await signIn();
  await openSettings('profile');
  await pick('wide.png', 'PNG');
  await press('change-banner');
  expect(await screen.findByTestId('profile-card-banner')).toBeTruthy();
  await press('profile-save');
  await waitFor(() => expect(sent('POST', '/users/me/banner')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('profile-save')).toBeEnabled());
  server.answers['POST /users/me/banner'] = { ...user, banner_url: '/api/uploads/b.png' };
  await press('profile-save');
  await waitFor(() => expect(useAuthStore.getState().user?.banner_url).toBe('/api/uploads/b.png'));

  server.answers['DELETE /users/me/banner'] = { ...user, banner_url: null };
  await press('remove-banner');
  expect(screen.queryByTestId('profile-card-banner')).toBeNull();
  await press('profile-save');
  await waitFor(() => expect(useAuthStore.getState().user?.banner_url).toBeNull());
});

test('chooses who sees the profile and hears of its changes', async () => {
  server.answers['GET /users/me/preferences'] = {
    user_id: 'u1',
    updated_at: '',
    data: { privacy: { spamFilter: 'all' } },
  };
  await signIn();
  await openSettings('profile');
  await press('profile-audience');
  await press('profile-audience-friends_only');
  await turn('share-profile-updates', false);
  await waitFor(() => expect(sent('PATCH', '/users/me/preferences')).toHaveLength(1), {
    timeout: 3000,
  });
  expect(bodies('PATCH', '/users/me/preferences')[0].data.privacy).toMatchObject({
    profileAudience: 'friends_only',
    shareProfileUpdates: false,
  });
});

const showcase = (part = {}) => ({
  theme: { primary: '', secondary: '' },
  watching: '',
  widgets: [],
  links: [],
  version: 1,
  ...part,
});

test('builds a board of widgets and links for one server', async () => {
  server.answers[`GET ${SHOWCASE}`] = showcase();
  server.answers[`PUT ${SHOWCASE}`] = ({ body }: { body: string }) => [
    200,
    { ...JSON.parse(body).showcase, version: 2 },
  ];
  await signIn();
  await openSettings('profile');
  await press('open-showcase');
  await press('showcase-scope');
  await press('showcase-scope-s1');
  await waitFor(() => expect(sent('GET', SHOWCASE).at(-1)?.path).toContain('server_id=s1'));
  await press('add-liked_games');
  await press('add-wishlist');
  await type('widget-items-0', 'Go,  Satranç, ');
  await press('widget-down-0');
  await type('watching', 'Belgesel');
  await press('theme-primary-3498db');
  await press('add-link');
  expect(screen.getByTestId('showcase-scope')).toBeDisabled();
  await type('link-label-0', 'Site');
  await type('link-url-0', 'ftp://example.com');
  await press('showcase-save');
  expect(await screen.findByText(/^Bağlantı http/)).toBeTruthy();
  expect(sent('PUT', SHOWCASE)).toHaveLength(0);

  await type('link-url-0', 'https://example.com');
  await press('showcase-save');
  expect(await screen.findByText('Profil vitrini kaydedildi')).toBeTruthy();
  expect(sent('PUT', SHOWCASE)[0]?.path).toContain('server_id=s1');
  expect(bodies('PUT', SHOWCASE)[0]).toMatchObject({
    expected_version: 1,
    showcase: {
      theme: { primary: '#3498db' },
      watching: 'Belgesel',
      widgets: [{ type: 'wishlist' }, { type: 'liked_games', items: ['Go', 'Satranç'] }],
      links: [{ label: 'Site', url: 'https://example.com', visible: true }],
    },
  });
  await press('showcase-tab-activity');
  expect(screen.getByTestId('showcase-preview')).toHaveTextContent(/Belgesel/);
});

test('a board changed elsewhere is overwritten only when the person says so', async () => {
  server.answers[`GET ${SHOWCASE}`] = () => [500, 'internal'];
  server.answers[`PUT ${SHOWCASE}`] = () => fails(409, 'VERSION_CONFLICT');
  await signIn();
  await openSettings('profile-showcase');
  await screen.findByTestId('showcase-error');
  server.answers[`GET ${SHOWCASE}`] = showcase();
  await press('showcase-retry');
  await screen.findByTestId('watching');
  await type('watching', 'benim');
  server.answers[`GET ${SHOWCASE}`] = showcase({ watching: 'başka', version: 5 });
  await press('showcase-save');
  await screen.findByTestId('showcase-overwrite');
  expect(screen.getByTestId('watching').props.value).toBe('benim');
  server.answers[`PUT ${SHOWCASE}`] = showcase({ watching: 'benim', version: 6 });
  await press('showcase-overwrite');
  await waitFor(() => expect(screen.queryByTestId('showcase-conflict')).toBeNull());
  expect(bodies('PUT', SHOWCASE).map((body) => body.expected_version)).toEqual([1, 5]);
});
