import { screen, waitFor } from '@testing-library/react-native';
import i18n from '../../../client/src/i18n';
import { useSettingsStore } from '../../../client/src/stores/settingsStore';
import { sent, server, signIn, user } from '../../test/app';
import { changes, choose, open, press, step, storePreferences, toggle } from './testing';

const styleOf = (id: string) =>
  Object.assign({}, ...[screen.getAllByTestId(id)[0]!.props.style].flat(Infinity));

beforeEach(() => storePreferences());

test('a theme, the time format and moving avatars are kept on the account', async () => {
  await signIn();
  await open('appearance');
  await press('theme-crispLight');
  expect(useSettingsStore.getState().themeId).toBe('crispLight');
  await choose('time-format', '12');
  expect(screen.getAllByTestId('preview-time')[0]).toHaveTextContent(/9:38/);
  await toggle('avatar-animation', true);
  expect(await changes()).toEqual([
    {
      theme: 'crispLight',
      locale: { timeFormat: '12' },
      appearance: { avatarAnimation: 'always' },
    },
  ]);
  await press('related-accessibility');
  expect(await screen.findByTestId('acc-chatFontSize')).toBeTruthy();
});

test('the language changes only once the server has taken it', async () => {
  server.answers['PATCH /users/me/profile'] = () => [500, 'down'];
  await signIn();
  await open('appearance');
  await choose('language', 'en');
  await waitFor(() => expect(sent('PATCH', '/users/me/profile')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('language')).toBeEnabled());
  expect(i18n.language).toBe('tr');

  server.answers['PATCH /users/me/profile'] = { ...user, language: 'en' };
  await choose('language', 'en');
  expect(await screen.findByText('Choose a color palette for the interface')).toBeTruthy();
  expect(JSON.parse(sent('PATCH', '/users/me/profile').at(-1)!.body)).toEqual({ language: 'en' });

  await choose('language', 'tr');
  await waitFor(() => expect(i18n.language).toBe('tr'));
});

test('accessibility choices show in the preview and are stored', async () => {
  await signIn();
  await open('accessibility');
  const before = styleOf('preview').padding;
  await step('acc-chatFontSize', 'increment');
  expect(styleOf('preview-text').fontSize).toBe(17);
  await toggle('acc-alwaysUnderlineLinks', true);
  expect(styleOf('preview-link').textDecorationLine).toBe('underline');
  await choose('acc-density', 'cozy');
  expect(styleOf('preview').padding).toBeGreaterThan(before);
  await step('acc-messageGroupGap', 'decrement');
  expect(styleOf('preview').gap).toBe(15);
  expect(styleOf('preview-author').color).toBe('#57f287');
  await choose('acc-roleColors', 'dots');
  expect(screen.getAllByTestId('preview-dot')).toHaveLength(2);
  await choose('acc-officialMessages', 'prominent');
  expect(styleOf('preview-official').borderLeftWidth).toBe(3);
  await choose('acc-messageStyle', 'compact');
  await toggle('acc-showDisplayNameStyles', false);
  await step('acc-saturation', 'decrement');
  await toggle('acc-saturateCustom', true);
  await toggle('acc-highContrast', true);
  await toggle('acc-syncHighContrast', false);
  await toggle('acc-showSwitchIndicators', true);
  await toggle('acc-reduceMotion', true);
  await toggle('acc-syncReducedMotion', false);
  await toggle('acc-disableAnimatedEmoji', true);
  await toggle('acc-autoplayGifs', false);
  await choose('acc-stickerAnimation', 'never');
  await choose('acc-notificationDuration', '10');
  await step('acc-notificationVolume', 'decrement');
  await toggle('acc-ttsEnabled', true);
  await step('acc-ttsRate', 'increment');
  expect(screen.getByTestId('acc-ttsPreview')).toBeDisabled();
  await toggle('acc-showImageDescriptions', true);
  await toggle('acc-legacyComposer', true);
  const stored = Object.assign({}, ...(await changes()).map((data) => data.accessibility));
  expect(stored).toEqual({
    chatFontSize: 17,
    alwaysUnderlineLinks: true,
    density: 'cozy',
    messageGroupGapPx: 15,
    roleColorMode: 'dots',
    officialMessageStyle: 'prominent',
    messageStyle: 'compact',
    showDisplayNameStyles: false,
    saturation: 95,
    saturateCustomColors: true,
    highContrast: true,
    syncHighContrast: false,
    showSwitchIndicators: true,
    reduceMotion: true,
    syncReducedMotion: false,
    disableAnimatedEmoji: true,
    autoplayGifs: false,
    stickerAnimation: 'never',
    notificationDuration: 10,
    notificationSoundVolume: 75,
    ttsEnabled: true,
    ttsRate: 1.1,
    showImageDescriptions: true,
    legacyComposer: true,
  });
});

test('a choice the server did not take is said and sent again on request', async () => {
  server.answers['PATCH /users/me/preferences'] = () => [500, 'down'];
  await signIn();
  await open('accessibility');
  await toggle('acc-reduceMotion', true);
  await screen.findByTestId('sync-retry', {}, { timeout: 4000 });
  storePreferences();
  await press('sync-retry');
  await waitFor(() => expect(screen.queryByTestId('sync-retry')).toBeNull(), { timeout: 4000 });
  expect((await changes(2)).at(-1)).toEqual({ accessibility: { reduceMotion: true } });
});

test('developer mode stays on this phone', async () => {
  await signIn();
  await open('developer');
  await toggle('developer-mode', true);
  expect(screen.getByTestId('developer-mode').props.value).toBe(true);
  expect(localStorage.getItem('hichat.developer-mode.v1')).toBeTruthy();
});
