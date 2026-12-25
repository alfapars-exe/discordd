import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { THEMES } from '../../../client/src/styles/themes';
import texts from './texts.json';

const root = path.resolve(__dirname, '../../../client/src/i18n/locales');
const shared = (language: string, namespace: string) =>
  JSON.parse(readFileSync(path.join(root, language, `${namespace}.json`), 'utf8'));
const each = (prefix: string, names: string) => names.split(' ').map((name) => prefix + name);

/** Keys put together while the app runs, which a search of the code cannot find. */
const settings = [
  ...each('preferencesSync.', 'loading pending saving saved error accountChanged applyError'),
  ...Object.values(THEMES).flatMap(({ nameKey, descKey }) => [nameKey, descKey]),
  ...['alwaysUnderlineLinks', 'showDisplayNameStyles', 'saturateCustom', 'highContrast']
    .concat('syncHighContrast', 'showSwitchIndicators', 'reduceMotion', 'syncReducedMotion')
    .concat('disableAnimatedEmoji', 'autoplayGifs', 'showImageDescriptions', 'legacyComposer')
    .flatMap((name) => [`acc.${name}`, `acc.${name}Desc`]),
  ...each('acc.roleColors.', 'names dots hidden'),
  ...each('acc.officialMessages.', 'default subtle prominent'),
  ...each('acc.stickerAnimation.', 'always interaction never'),
  ...each('applications.', 'configure transfer remove'),
  ...each('workspace.', 'accessibilityDescription appearanceDescription'),
  ...each('', 'activityPrivacyMasterHint activityPrivacyLocalNotice'),
  ...['channelMessages', 'stream', 'onlineFriends', 'anniversary', 'profileUpdates']
    .concat('upcomingEvents', 'muteAll', 'messageSound', 'currentChannelSound', 'incomingCallSound')
    .flatMap((name) => [`notifications.${name}`, `notifications.${name}Desc`]),
  ...each(
    'notifications.voiceEffects.',
    'streamStart streamStop join leave watchStart watchStop mute unmute deafen undeafen',
  ),
  ...each('notifications.emailCategories.', 'communication social announcements').concat(
    each('notifications.emailCategories.', 'tips recommendations tipsDesc recommendationsDesc'),
    each('notifications.emailCategories.', 'communicationDesc socialDesc announcementsDesc'),
  ),
  ...each(
    'privacyControls.',
    'sensitiveMedia disturbingMedia mediaScopeFriendDMs mediaScopeOtherDMs mediaScopeChannels',
  ),
  ...each('privacyControls.friendRequest', 'Everyone Mutual Server'),
  ...['clipVoiceConsent', 'personalization', 'profileUpdates', 'shareOnlineUpdates']
    .concat('shareStreamUpdates', 'telemetry')
    .flatMap((name) => [`privacyControls.${name}`, `privacyControls.${name}Hint`]),
  ...each('', 'allowFriendsToJoinGame allowVoiceParticipantsToJoinGame'),
  ...each('linkedGames.', 'authorize authorizeConfirm revoke revokeConfirm'),
  ...each('', 'sessions.factorRequired mfa.invalid mfa.rateLimited'),
  ...each('capabilities.', 'media screen systemAudio output notifications startup tray').concat(
    each('capabilities.', 'globalShortcuts systemHelper'),
  ),
  ...each('feedbackType_', 'bug suggestion question other'),
  ...each('feedbackStatus_', 'open in_progress resolved closed'),
];
const entrance = [
  ...each('themes.', 'chime rise fall arcade bell fanfare'),
  ...each('waveforms.', 'sine triangle square sawtooth'),
  ...each('errors.', 'tooLarge invalidAudio duration limit nameInvalid presetInvalid generic'),
];

/** The complete keys in the code: 'a.b' in t(…) or as a title, with or without a namespace. */
const written = readdirSync(__dirname)
  .filter((file) => /\.tsx?$/.test(file) && !file.includes('.test.'))
  .flatMap((file) => {
    const code = readFileSync(path.join(__dirname, file), 'utf8');
    const own = /useTranslation\(\[?'(\w+)'/.exec(code)?.[1] ?? 'settings';
    const calls = [...code.matchAll(/\bt\(([^()]*)/g)].flatMap(([, inside]) => [
      ...inside!.matchAll(/'([a-z][\w:.]*)'/g),
    ]);
    const titles = [...code.matchAll(/(?:title|group): '(\w+:[\w.]+)'/g)];
    return [...calls, ...titles].map(([, key]) => (key!.includes(':') ? key! : `${own}:${key}`));
  });

const has = (data: unknown, key: string) =>
  [key, `${key}_other`].some(
    (name) =>
      typeof name.split('.').reduce<unknown>((at, part) => (at as never)?.[part], data) ===
        'string' || typeof (data as Record<string, unknown>)[name] === 'string',
  );

test.each(['tr', 'en'] as const)('every text of this area exists in %s', (language) => {
  const all = {
    settings: shared(language, 'settings'),
    entrance: shared(language, 'entrance'),
    common: shared(language, 'common'),
    phone: { preferences: texts[language] },
  };
  const keys = [
    ...written,
    ...settings.map((key) => `settings:${key}`),
    ...entrance.map((key) => `entrance:${key}`),
  ];
  expect(written.length).toBeGreaterThan(150);
  expect(
    keys.filter((key) => {
      const [namespace, name] = key.split(':') as [keyof typeof all, string];
      return !has(all[namespace], name);
    }),
  ).toEqual([]);
});

test('both languages have the same own texts', () => {
  expect(Object.keys(texts.tr)).toEqual(Object.keys(texts.en));
});
