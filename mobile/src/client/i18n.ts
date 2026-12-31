/**
 * Stands in for client/src/i18n/index.ts, which loads its texts through the web
 * bundler. A phone app carries them all, so every namespace is there at once.
 */
import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';
import trAudit from '../../../client/src/i18n/locales/tr/audit.json';
import trAuth from '../../../client/src/i18n/locales/tr/auth.json';
import trChannels from '../../../client/src/i18n/locales/tr/channels.json';
import trChat from '../../../client/src/i18n/locales/tr/chat.json';
import trCommon from '../../../client/src/i18n/locales/tr/common.json';
import trCosmetics from '../../../client/src/i18n/locales/tr/cosmetics.json';
import trDm from '../../../client/src/i18n/locales/tr/dm.json';
import trE2ee from '../../../client/src/i18n/locales/tr/e2ee.json';
import trEntrance from '../../../client/src/i18n/locales/tr/entrance.json';
import trErrors from '../../../client/src/i18n/locales/tr/errors.json';
import trExpressions from '../../../client/src/i18n/locales/tr/expressions.json';
import trInbox from '../../../client/src/i18n/locales/tr/inbox.json';
import trLanding from '../../../client/src/i18n/locales/tr/landing.json';
import trMusic from '../../../client/src/i18n/locales/tr/music.json';
import trPrivacy from '../../../client/src/i18n/locales/tr/privacy.json';
import trSaved from '../../../client/src/i18n/locales/tr/saved.json';
import trServers from '../../../client/src/i18n/locales/tr/servers.json';
import trSettings from '../../../client/src/i18n/locales/tr/settings.json';
import trSoundboard from '../../../client/src/i18n/locales/tr/soundboard.json';
import trTerms from '../../../client/src/i18n/locales/tr/terms.json';
import trVoice from '../../../client/src/i18n/locales/tr/voice.json';
import enAudit from '../../../client/src/i18n/locales/en/audit.json';
import enAuth from '../../../client/src/i18n/locales/en/auth.json';
import enChannels from '../../../client/src/i18n/locales/en/channels.json';
import enChat from '../../../client/src/i18n/locales/en/chat.json';
import enCommon from '../../../client/src/i18n/locales/en/common.json';
import enCosmetics from '../../../client/src/i18n/locales/en/cosmetics.json';
import enDm from '../../../client/src/i18n/locales/en/dm.json';
import enE2ee from '../../../client/src/i18n/locales/en/e2ee.json';
import enEntrance from '../../../client/src/i18n/locales/en/entrance.json';
import enErrors from '../../../client/src/i18n/locales/en/errors.json';
import enExpressions from '../../../client/src/i18n/locales/en/expressions.json';
import enInbox from '../../../client/src/i18n/locales/en/inbox.json';
import enLanding from '../../../client/src/i18n/locales/en/landing.json';
import enMusic from '../../../client/src/i18n/locales/en/music.json';
import enPrivacy from '../../../client/src/i18n/locales/en/privacy.json';
import enSaved from '../../../client/src/i18n/locales/en/saved.json';
import enServers from '../../../client/src/i18n/locales/en/servers.json';
import enSettings from '../../../client/src/i18n/locales/en/settings.json';
import enSoundboard from '../../../client/src/i18n/locales/en/soundboard.json';
import enTerms from '../../../client/src/i18n/locales/en/terms.json';
import enVoice from '../../../client/src/i18n/locales/en/voice.json';
import account from '../account/texts.json';
import admin from '../admin/texts.json';
import chat from '../chat/texts.json';
import dm from '../dm/texts.json';
import inbox from '../inbox/texts.json';
import people from '../people/texts.json';
import preferences from '../preferences/texts.json';
import servers from '../servers/texts.json';
import voice from '../voice/texts.json';

/** What only the phone says, by area: t('phone:chat.photos'). */
const phone = (language: 'tr' | 'en') => ({
  account: account[language],
  admin: admin[language],
  chat: chat[language],
  dm: dm[language],
  inbox: inbox[language],
  people: people[language],
  preferences: preferences[language],
  servers: servers[language],
  voice: voice[language],
});

export const SUPPORTED_LANGUAGES = { en: 'English', tr: 'Türkçe' } as const;
export type Language = keyof typeof SUPPORTED_LANGUAGES;
export const DEFAULT_LANGUAGE: Language = 'tr';

const resources = {
  tr: {
    audit: trAudit,
    auth: trAuth,
    channels: trChannels,
    chat: trChat,
    common: trCommon,
    cosmetics: trCosmetics,
    dm: trDm,
    e2ee: trE2ee,
    entrance: trEntrance,
    errors: trErrors,
    expressions: trExpressions,
    inbox: trInbox,
    landing: trLanding,
    music: trMusic,
    privacy: trPrivacy,
    saved: trSaved,
    servers: trServers,
    settings: trSettings,
    soundboard: trSoundboard,
    terms: trTerms,
    voice: trVoice,
    phone: phone('tr'),
  },
  en: {
    audit: enAudit,
    auth: enAuth,
    channels: enChannels,
    chat: enChat,
    common: enCommon,
    cosmetics: enCosmetics,
    dm: enDm,
    e2ee: enE2ee,
    entrance: enEntrance,
    errors: enErrors,
    expressions: enExpressions,
    inbox: enInbox,
    landing: enLanding,
    music: enMusic,
    privacy: enPrivacy,
    saved: enSaved,
    servers: enServers,
    settings: enSettings,
    soundboard: enSoundboard,
    terms: enTerms,
    voice: enVoice,
    phone: phone('en'),
  },
};
export const ALL_NAMESPACES = Object.keys(resources.tr);

const saved = localStorage.getItem('language');
void i18n.use(initReactI18next).init({
  lng: saved === 'en' ? 'en' : DEFAULT_LANGUAGE,
  fallbackLng: DEFAULT_LANGUAGE,
  supportedLngs: Object.keys(SUPPORTED_LANGUAGES),
  resources,
  defaultNS: 'common',
  ns: ALL_NAMESPACES,
  interpolation: { escapeValue: false },
  initAsync: false,
});

export async function ensureNamespaces(): Promise<void> {}

export async function changeLanguage(lng: string): Promise<boolean> {
  if (!Object.hasOwn(SUPPORTED_LANGUAGES, lng)) return false;
  await i18n.changeLanguage(lng);
  localStorage.setItem('language', lng);
  return true;
}

export const i18nReady = Promise.resolve(true);
export default i18n;
