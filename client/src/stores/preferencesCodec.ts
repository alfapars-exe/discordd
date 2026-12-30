import { isVoicePeerMap, sanitizeVoicePeerMap, VOICE_PEER_MAP_KEYS } from "./voicePreferenceMaps";
import { sanitizeAccessibilityPreferences } from "../utils/accessibilityPreferenceCodec";
import { DEFAULT_ACCESSIBILITY } from "../utils/accessibilityPreferenceDefaults";
import { DEVICE_LOCAL_VOICE_SETTING_KEYS } from "./voicePreferenceScope";
import { DEFAULT_SETTINGS as DEFAULT_VOICE_SETTINGS, VOICE_NUMBER_RANGES } from "./voicePreferences";
import { DEFAULT_NOTIFICATION_PREFERENCES, NOTIFICATION_BOOLEAN_FIELDS } from "../utils/notificationPreferenceDefaults";
import { APPEARANCE_RANGES, APPEARANCE_STORAGE_KEYS } from "./appearancePreferences";

export type PreferencesData = Record<string, unknown>;

const MERGED_NAMESPACES = new Set(["voice_settings", "accessibility", "appearance", "sidebar_sections", "cosmetics_view", "entrance_sounds", "privacy", "notifications", "email_preferences", "locale"]);
const DEVICE_FIELDS = new Set<string>(DEVICE_LOCAL_VOICE_SETTING_KEYS);
const CACHE_FIELDS: Record<string, Set<string>> = {
  cosmetics_view: new Set(["plain"]),
  appearance: new Set(Object.keys(APPEARANCE_STORAGE_KEYS)),
  entrance_sounds: new Set(["enabled", "volume"]),
  accessibility: new Set(Object.keys(DEFAULT_ACCESSIBILITY)),
  voice_settings: new Set(Object.keys(DEFAULT_VOICE_SETTINGS).filter(key => !DEVICE_FIELDS.has(key))),
  privacy: new Set(["improvementTelemetry", "profileAudience", "shareProfileUpdates", "shareOnlineUpdates", "shareStreamUpdates", "shareGameActivity", "allowFriendsToJoinGame", "allowVoiceParticipantsToJoinGame", "gameActivityNewServerAudience", "gameActivityServerOverrides", "clipVoiceConsent", "experiencePersonalization", "friendRequests", "ignoredUsers", "personalizedFriendMessages", "spamFilter", "spamRestoredMessages", "serverDMDefault", "serverDMOverrides", "sensitiveMedia", "disturbingMedia"]),
  notifications: new Set(Object.keys(DEFAULT_NOTIFICATION_PREFERENCES)),
  email_preferences: new Set(["communication", "social", "announcements", "tips", "recommendations", "marketingUnsubscribed"]),
  locale: new Set(["timeFormat"]),
};
const UNSAFE_KEYS = new Set(["__proto__", "constructor", "prototype"]);
const BOOLEAN_FIELDS = new Set([
  "plain", "enabled", "blurEnabled", "wallpaperEnabled", "lightningEnabled", "neonEnabled", "soundsEnabled", "noiseReduction", "screenShareAudio", "screenShareShowCursor", "screenShareLowLatency", "muteHotkeyEnabled", "voiceOverlayEnabled", "voiceOverlaySpeakingOnly", "voiceOverlayChat", "voiceOverlayChatActions", "voiceOverlayChatCompose", "improvementTelemetry", "shareProfileUpdates", "shareOnlineUpdates", "shareStreamUpdates", "clipVoiceConsent", "experiencePersonalization", "personalizedFriendMessages", "serverDMDefault", "communication", "social", "announcements", "tips", "recommendations", "marketingUnsubscribed",
  ...NOTIFICATION_BOOLEAN_FIELDS,
]);
const NUMBER_RANGES: Record<string, [number, number]> = {
  ...APPEARANCE_RANGES,
  ...VOICE_NUMBER_RANGES,
  volume: [0, 100], voiceOverlaySpeakingOpacity: [20, 100], voiceOverlayIdleOpacity: [0, 100], voiceOverlayScale: [75, 150],
};
const ENUM_FIELDS: Record<string, readonly (string | number)[]> = {
  avatarAnimation: ["hover", "always"],
  inputMode: ["voice_activity", "push_to_talk"], noiseReductionEngine: ["rnnoise", "krisp", "webrtc", "deepfilter", "gtcrn", "dtln", "speex"],
  noiseSuppressionLevel: ["low", "medium", "high", "maximum"], screenShareQuality: ["720p", "1080p", "1440p", "native"],
  screenShareFps: [30, 60, 120, -1], screenShareMode: ["motion", "detail"], cameraQuality: ["360p", "720p", "1080p"],
  cameraFps: [15, 30], micProfile: ["konusma", "muzik"],
  profileAudience: ["all_servers", "small_servers", "friends_only"],
  gameActivityNewServerAudience: ["all", "small", "none"],
  reactionMode: ["all", "direct", "none"], soundPack: ["classic", "soft", "minimal"], desktopDelaySeconds: [0, 3, 5, 10],
  timeFormat: ["auto", "12", "24"],
  voiceOverlayPosition: ["top-left", "bottom-left", "top-right", "bottom-right"],
  spamFilter: ["all", "nonfriends", "off"],
};
export function object(value: unknown): value is PreferencesData {
  return !!value && typeof value === "object" && !Array.isArray(value);
}
function clean(value: unknown, depth = 0): unknown {
  if (depth > 8) return undefined;
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number") return Number.isFinite(value) ? value : undefined;
  if (Array.isArray(value)) return value.map((v) => clean(v, depth + 1)).filter((v) => v !== undefined);
  if (!object(value)) return undefined;
  return Object.fromEntries(Object.entries(value).filter(([key]) => !UNSAFE_KEYS.has(key)).map(([key, v]) => [key, clean(v, depth + 1)]).filter(([, v]) => v !== undefined));
}
export function sanitize(data: unknown): PreferencesData {
  const result = object(data) ? clean(data) as PreferencesData : {};
  if (object(result.voice_settings)) {
    for (const key of DEVICE_FIELDS) delete result.voice_settings[key];
    if (["krisp", "dpdfnet"].includes(result.voice_settings.noiseReductionEngine as string)) {
      result.voice_settings.noiseReductionEngine = "rnnoise";
    }
  }
  return result;
}
function mergeObjects(base: PreferencesData, patch: PreferencesData): PreferencesData {
  const result = { ...base };
  for (const [key, value] of Object.entries(patch)) {
    result[key] = object(result[key]) && object(value) ? mergeObjects(result[key], value) : value;
  }
  return result;
}
export function merge(base: PreferencesData, patch: PreferencesData): PreferencesData {
  const result = { ...base };
  for (const [key, value] of Object.entries(patch)) {
    result[key] = MERGED_NAMESPACES.has(key) && object(result[key]) && object(value)
      ? mergeObjects(result[key], value) : value;
  }
  return result;
}
function serverDMOverrides(data: PreferencesData): PreferencesData | null {
  return object(data.privacy) && object(data.privacy.serverDMOverrides) ? data.privacy.serverDMOverrides : null;
}
/** In a patch, a null server DM override asks for its removal. It is never a value. */
function withoutRemovals(data: PreferencesData): PreferencesData {
  const overrides = serverDMOverrides(data);
  if (!overrides || !Object.values(overrides).includes(null)) return data;
  const kept = Object.fromEntries(Object.entries(overrides).filter(([, allowed]) => allowed !== null));
  return { ...data, privacy: { ...(data.privacy as PreferencesData), serverDMOverrides: kept } };
}
/** `merge` joins two patches and keeps removals; this carries them out on a document. */
export function applyPatch(base: PreferencesData, patch: PreferencesData): PreferencesData {
  return withoutRemovals(merge(base, patch));
}
/** Two smaller patches that together equal this one, or null when it holds a single value. */
export function splitPatch(patch: PreferencesData): [PreferencesData, PreferencesData] | null {
  const entries = Object.entries(patch);
  if (entries.length > 1) {
    const middle = Math.ceil(entries.length / 2);
    return [Object.fromEntries(entries.slice(0, middle)), Object.fromEntries(entries.slice(middle))];
  }
  if (entries.length === 0) return null;
  const [key, value] = entries[0];
  return MERGED_NAMESPACES.has(key) && object(value) ? splitNested(key, value) : null;
}
function splitNested(key: string, value: PreferencesData): [PreferencesData, PreferencesData] | null {
  const entries = Object.entries(value);
  if (entries.length === 1 && object(entries[0][1])) {
    const inner = splitNested(entries[0][0], entries[0][1]);
    return inner && [{ [key]: inner[0] }, { [key]: inner[1] }];
  }
  const halves = entries.length > 1 ? splitPatch(value) : null;
  return halves && [{ [key]: halves[0] }, { [key]: halves[1] }];
}
export function nonempty(value: PreferencesData): boolean { return Object.keys(value).length > 0; }
function validDictionaryField(key: string, value: PreferencesData): boolean {
  if (key === "friendRequests") {
    const entries = Object.entries(value);
    return entries.length <= 3 && entries.every(([name, enabled]) => ["everyone", "mutual", "server"].includes(name) && typeof enabled === "boolean");
  }
  if (key === "spamRestoredMessages") {
    const entries = Object.entries(value);
    return entries.length <= 1024 && entries.every(([id, revision]) => id.length > 0 && id.length <= 128 && typeof revision === "string" && revision.length <= 64);
  }
  if (key === "ignoredUsers") {
    const entries = Object.entries(value);
    return entries.length <= 1024 && entries.every(([id, ignored]) => id.length > 0 && id.length <= 128 && typeof ignored === "boolean");
  }
  if (key === "serverDMOverrides" || key === "gameActivityServerOverrides") {
    const entries = Object.entries(value);
    const maxIdLength = key === "gameActivityServerOverrides" ? 256 : 128;
    return entries.length <= 1024 && entries.every(([id, enabled]) => id.length > 0 && id.length <= maxIdLength && typeof enabled === "boolean");
  }
  if (key === "sensitiveMedia" || key === "disturbingMedia") {
    const entries = Object.entries(value);
    return entries.length <= 3 && entries.every(([scope, mode]) => ["friendDMs", "otherDMs", "channels"].includes(scope) && ["show", "blur", "block"].includes(mode as string));
  }
  return isVoicePeerMap(key);
}
function validField(key: string, value: unknown): boolean {
  if (BOOLEAN_FIELDS.has(key) || key === "shareGameActivity" || key === "allowFriendsToJoinGame" || key === "allowVoiceParticipantsToJoinGame") return typeof value === "boolean";
  if (NUMBER_RANGES[key]) return typeof value === "number" && Number.isFinite(value) && value >= NUMBER_RANGES[key][0] && value <= NUMBER_RANGES[key][1];
  if (ENUM_FIELDS[key]) return ENUM_FIELDS[key].includes(value as string | number);
  if (key === "pttKey" || key === "muteHotkey") return typeof value === "string" && value.length <= 64;
  return object(value) && validDictionaryField(key, value);
}
function cachedGIFs(raw: unknown[]): PreferencesData[] {
  const seen = new Set<string>();
  return raw.filter(object).flatMap((item) => {
    const { id, title, url, preview_url, width, height } = item;
    if (typeof id !== "string" || !id || id.length > 128 || seen.has(id) || typeof title !== "string") return [];
    if (typeof url !== "string" || typeof preview_url !== "string" || !/^https?:\/\/static\.klipy\.com\/[^\s]+$/.test(url) || !/^https?:\/\/static\.klipy\.com\/[^\s]+$/.test(preview_url)) return [];
    if (url.length > 2048 || preview_url.length > 2048 || typeof width !== "number" || !Number.isFinite(width) || width < 0 || width > 16384 || typeof height !== "number" || !Number.isFinite(height) || height < 0 || height > 16384) return [];
    seen.add(id);
    return [{ id, title: title.slice(0, 200), url, preview_url, width, height }];
  }).slice(0, 50);
}

function cachedNamespace(namespace: string, fields: ReadonlySet<string>, value: PreferencesData): PreferencesData {
  const allowed: PreferencesData = namespace === "accessibility"
    ? { ...sanitizeAccessibilityPreferences(value) }
    : Object.fromEntries(Object.entries(value).filter(([key, item]) => fields.has(key) && validField(key, item)));
  for (const key of VOICE_PEER_MAP_KEYS) {
    if (object(allowed[key])) allowed[key] = sanitizeVoicePeerMap(key, allowed[key]);
  }
  return allowed;
}

/** Only known, non-secret preference fields may survive in an account cache. */
export function cacheable(data: PreferencesData): PreferencesData {
  const out: PreferencesData = {};
  if (typeof data.theme === "string" && data.theme.length <= 64) out.theme = data.theme;
  if (typeof data.sidebar_expanded === "boolean") out.sidebar_expanded = data.sidebar_expanded;
  if (Array.isArray(data.gif_favorites)) out.gif_favorites = cachedGIFs(data.gif_favorites);
  if (object(data.sidebar_sections)) {
    out.sidebar_sections = Object.fromEntries(Object.entries(data.sidebar_sections).filter(([k, v]) => k.length <= 128 && typeof v === "boolean"));
  }
  for (const [namespace, fields] of Object.entries(CACHE_FIELDS)) {
    const value = data[namespace];
    if (!object(value)) continue;
    const allowed = cachedNamespace(namespace, fields, value);
    if (nonempty(allowed)) out[namespace] = allowed;
  }
  return sanitize(out);
}

/** The cache of unsent edits, unlike a snapshot, must also remember removals. */
export function cacheablePatch(data: PreferencesData): PreferencesData {
  const out = cacheable(withoutRemovals(data));
  const removals = Object.entries(serverDMOverrides(data) ?? {})
    .filter(([id, allowed]) => allowed === null && id.length > 0 && id.length <= 128 && !UNSAFE_KEYS.has(id));
  return removals.length ? merge(out, { privacy: { serverDMOverrides: Object.fromEntries(removals) } }) : out;
}

export function decodeLegacyAppearance(field: string, raw: string | null): string | boolean | number | undefined {
  if (raw === null || raw.length > 64) return undefined;
  if (BOOLEAN_FIELDS.has(field)) {
    if (raw === "1") return true;
    if (raw === "0") return false;
    return undefined;
  }
  if (NUMBER_RANGES[field]) return raw.trim() === "" ? undefined : Number(raw);
  return raw;
}
