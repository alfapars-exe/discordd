/**
 * Settings Store — settings modal + theme state management.
 *
 * Theme is synced to server via preferencesStore. On app load,
 * localStorage is used as immediate fallback; server preferences
 * override once fetched.
 */

import { completePreferenceMutation } from "./preferenceMutation";
import { create } from "zustand";
import { type ThemeId, DEFAULT_THEME, applyTheme, isOfferedTheme } from "../styles/themes";
import { usePreferencesStore } from "./preferencesStore";
import { capturePreferenceScope } from "./preferenceScope";
import { useServerStore } from "./serverStore";

import {
  LIGHTNING_BLUR_DEFAULT,
  LIGHTNING_BLUR_MIN,
  LIGHTNING_BLUR_MAX,
  NEON_INTENSITY_DEFAULT,
  NEON_INTENSITY_MIN,
  NEON_INTENSITY_MAX,
  BLUR_STRENGTH_DEFAULT,
  BLUR_STRENGTH_MIN,
  BLUR_STRENGTH_MAX,
  UI_SCALE_DEFAULT,
  UI_SCALE_MIN,
  UI_SCALE_MAX,
  UI_SCALE_STEP,
  APPEARANCE_DEFAULTS,
  APPEARANCE_STORAGE_KEYS,
  type AvatarAnimationMode,
  type AppearancePreferences
} from "./appearancePreferences";
import { getDesktopApi, tellDesktop } from "../platform/desktop";
export { UI_SCALE_MIN, UI_SCALE_MAX, UI_SCALE_STEP, type AvatarAnimationMode, type AppearancePreferences } from "./appearancePreferences";

const THEME_STORAGE_KEY = "mqvi_theme";
/** One-time default-flip marker — see loadPersistedBlur() below. */
const BLUR_MIGRATION_KEY = "mqvi_blur_default_migrated_v1";
const TRANSPARENT_KEY = "mqvi_transparent_bg";

function syncAppearance(partial: Partial<AppearancePreferences>, isCurrent: () => boolean): void {
  if (!isCurrent()) return;
  const state = useSettingsStore.getState();
  const owned = Object.fromEntries(Object.entries(partial).filter(([key, value]) => Object.is(state[key as keyof AppearancePreferences], value)));
  if (Object.keys(owned).length) usePreferencesStore.getState().set({ appearance: owned });
}

/** Device transparency hides wallpaper without changing the account preference. */
export function isWallpaperVisible(settings: { wallpaperEnabled: boolean; transparentBackground: boolean }): boolean {
  return settings.wallpaperEnabled && !settings.transparentBackground;
}

/**
 * Pure mapping for the LIVE UI-scale slider: a pointer position (px from the
 * track's left edge) → a clamped, step-rounded percentage. The slider sits
 * INSIDE the zoomed UI, so its drag handler advances a "virtual position" by
 * PHYSICAL pointer deltas (PointerEvent.movementX) that don't feed back through
 * the zoomed track's reflow, then calls this on every move. Extracted + unit-
 * tested so the no-oscillation guarantee (monotonic, clamped) is locked in.
 */
export function scaleFromPosition(
  posPx: number,
  trackPx: number,
  min: number = UI_SCALE_MIN,
  max: number = UI_SCALE_MAX,
  step: number = UI_SCALE_STEP,
): number {
  if (!(trackPx > 0)) return min;
  const frac = Math.max(0, Math.min(1, posPx / trackPx));
  const stepped = Math.round((min + frac * (max - min)) / step) * step;
  return Math.max(min, Math.min(max, stepped));
}

function loadPersistedTheme(): ThemeId {
  try {
    const stored = localStorage.getItem(THEME_STORAGE_KEY);
    if (stored && isOfferedTheme(stored)) {
      return stored as ThemeId;
    }
  } catch {
    /* localStorage access error */
  }
  return DEFAULT_THEME;
}

/**
 * One-time migration (2026-08-13): blur used to default ON (via a
 * hardware-concurrency / prefers-reduced-transparency heuristic). Product
 * decision: flip the default to OFF for everyone, including clients that
 * already have "1" persisted — we cannot distinguish an explicit opt-in
 * from the old auto-on default, so this is a deliberate one-time reset.
 * The migration marker makes this run exactly once per client; after that,
 * the stored value (or a fresh choice from Settings) wins normally.
 */
function loadPersistedBlur(): boolean {
  try {
    if (!localStorage.getItem(BLUR_MIGRATION_KEY)) {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.blurEnabled, "0");
      localStorage.setItem(BLUR_MIGRATION_KEY, "1");
      return false;
    }
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.blurEnabled);
    if (stored === "1") return true;
  } catch {
    /* localStorage access error */
  }
  return false;
}

function loadPersistedBlurStrength(): number {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.blurStrength);
    if (stored !== null) {
      const px = parseInt(stored, 10);
      if (Number.isFinite(px) && px >= BLUR_STRENGTH_MIN && px <= BLUR_STRENGTH_MAX) return px;
    }
  } catch {
    /* localStorage access error */
  }
  return BLUR_STRENGTH_DEFAULT;
}

function loadPersistedWallpaperEnabled(): boolean {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.wallpaperEnabled);
    if (stored === "0") return false;
  } catch {
    /* localStorage access error */
  }
  return true;
}

function loadPersistedTransparent(): boolean {
  try {
    const stored = localStorage.getItem(TRANSPARENT_KEY);
    if (stored === "1") return true;
  } catch {
    /* localStorage access error */
  }
  return false;
}

/**
 * Lightning overlay — default OFF (Track X user request). Users opt in
 * via Settings → Appearance. Stored as "0"/"1" to match the blur/wallpaper
 * persistence pattern above.
 */
function loadPersistedLightningEnabled(): boolean {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.lightningEnabled);
    if (stored === "1") return true;
    if (stored === "0") return false;
  } catch {
    /* localStorage access error */
  }
  return false;
}

function loadPersistedLightningBlur(): number {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.lightningBlur);
    if (stored !== null) {
      const px = parseInt(stored, 10);
      if (Number.isFinite(px) && px >= LIGHTNING_BLUR_MIN && px <= LIGHTNING_BLUR_MAX) return px;
    }
  } catch {
    /* localStorage access error */
  }
  return LIGHTNING_BLUR_DEFAULT;
}

/**
 * Push the lightning blur value into a CSS variable on :root so the
 * filter in globals.css picks it up live (no re-render needed since the
 * variable is read by .lightning-bolt's filter declaration directly).
 */
function applyLightningBlur(px: number): void {
  if (typeof document === "undefined") return;
  document.documentElement.style.setProperty("--lightning-blur", `${px}px`);
}

function loadPersistedNeonEnabled(): boolean {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.neonEnabled);
    if (stored === "1") return true;
    if (stored === "0") return false;
  } catch {
    /* localStorage access error */
  }
  // Default OFF (user request, 2026-06-01): the decorative neon edge halo
  // drifted a cloud-like glow across the sidebar that read as distracting.
  // Opt in via Settings → Appearance → Neon. Anyone who explicitly enabled
  // it before (localStorage "1") keeps it.
  return false;
}

function loadPersistedNeonIntensity(): number {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.neonIntensity);
    if (stored !== null) {
      const pct = parseInt(stored, 10);
      if (Number.isFinite(pct) && pct >= NEON_INTENSITY_MIN && pct <= NEON_INTENSITY_MAX) return pct;
    }
  } catch {
    /* localStorage access error */
  }
  return NEON_INTENSITY_DEFAULT;
}

/**
 * Apply both pieces of neon state to the DOM in one shot:
 *   - --neon-intensity (0..1) scales opacity on the decorative neon layers
 *     (edge halo + ambient aurora blobs). globals.css reads it via opacity:
 *     var(--neon-intensity) and calc().
 *   - body.neon-off fully hides the same layers via display:none, which
 *     also stops their animations from consuming CPU.
 * Keeping enabled+intensity in a single applier prevents the two from
 * drifting out of sync (e.g. enabled=true but the variable still 0).
 */
function applyNeonStyles(enabled: boolean, intensityPct: number): void {
  if (typeof document === "undefined") return;
  document.documentElement.style.setProperty("--neon-intensity", String(intensityPct / 100));
  document.body.classList.toggle("neon-off", !enabled);
}

function loadPersistedUiScale(): number {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.uiScale);
    if (stored !== null) {
      const pct = parseInt(stored, 10);
      if (Number.isFinite(pct) && pct >= UI_SCALE_MIN && pct <= UI_SCALE_MAX) return pct;
    }
  } catch {
    /* localStorage access error */
  }
  return UI_SCALE_DEFAULT;
}

function loadPersistedAvatarAnimation(): AvatarAnimationMode {
  try {
    const stored = localStorage.getItem(APPEARANCE_STORAGE_KEYS.avatarAnimation);
    if (stored === "always") return "always";
  } catch {
    /* localStorage access error */
  }
  return "hover";
}

/**
 * Whole-app UI scale. Writes the zoom factor (pct/100) to the --ui-scale
 * custom property on :root; globals.css turns it into `html { zoom: var(--ui-scale) }`
 * so text + icons + spacing + layout all scale uniformly (like browser zoom).
 * Using a CSS variable (not inline style.zoom) matches the lightning/neon
 * appliers and stays testable under jsdom (which ignores unknown style props).
 */
function applyUiScale(pct: number): void {
  if (typeof document === "undefined") return;
  document.documentElement.style.setProperty("--ui-scale", String(pct / 100));
}

type SettingsTab =
  | "profile"
  | "appearance"
  | "accessibility"
  | "notifications"
  | "registered-games"
  | "activity-privacy"
  | "general"
  | "voice"
  | "security"
  | "applications"
  | "encryption"
  | "server-general"
  | "channels"
  | "roles"
  | "members"
  | "invites"
  | "emojis"
  | "stickers"
  | "entrance"
  | "entrance-sounds"
  | "server-applications"
  | "cosmetics"
  | "platform"
  | "platform-quota"
  | "platform-servers"
  | "platform-users"
  | "platform-reports"
  | "platform-logs"
  | "platform-connections"
  | "platform-feedback"
  | "platform-campaigns"
  | "feedback"
  | "blocked-users"
  | "diagnostics"
  | "developer";

type SettingsState = {
  isOpen: boolean;
  activeTab: SettingsTab;
  context: SettingsContext;
  contextServerId: string | null;
  themeId: ThemeId;
  blurEnabled: boolean;
  /** Backdrop blur strength in px (8–40) when blurEnabled is true. */
  blurStrength: number;
  wallpaperEnabled: boolean;
  /** Transparent window background — desktop shows through */
  transparentBackground: boolean;
  /** Lightning bolts overlay in the main content area — opt-in (Track X) */
  lightningEnabled: boolean;
  /** Lightning bolt blur in pixels (0–20) — visual softness of the strikes */
  lightningBlur: number;
  /** Decorative neon edge halo on/off (default off). */
  neonEnabled: boolean;
  /** Decorative neon intensity (0–100%) — scales opacity of the neon layers. */
  neonIntensity: number;
  /** Whole-app UI scale (50-200%) - zoom factor for the entire interface. */
  uiScale: number;
  /** When animated avatars play (default "hover"). */
  avatarAnimation: AvatarAnimationMode;
  /** Live preview blob URL — applied to the app background without persisting. */
  pendingWallpaperPreviewUrl: string | null;

  openSettings: (tab?: SettingsTab) => void;
  closeSettings: () => void;
  setActiveTab: (tab: SettingsTab) => void;
  setTheme: (id: ThemeId) => void;
  setBlurEnabled: (enabled: boolean) => void;
  setBlurStrength: (px: number) => void;
  setWallpaperEnabled: (enabled: boolean) => void;
  setTransparentBackground: (enabled: boolean) => void;
  setLightningEnabled: (enabled: boolean) => void;
  setLightningBlur: (px: number) => void;
  setNeonEnabled: (enabled: boolean) => void;
  setNeonIntensity: (pct: number) => void;
  setUiScale: (pct: number) => void;
  setAvatarAnimation: (mode: AvatarAnimationMode) => void;
  setPendingWallpaperPreviewUrl: (url: string | null) => void;
  /** Apply theme from server preferences (no re-sync to server) */
  applyFromServer: (themeId: string) => void;
  applyAppearanceFromServer: (partial: Record<string, unknown>) => void;
  resetAccountPreferences: (preserveSessionState?: boolean, isCurrent?: () => boolean) => void;
};

export type { SettingsTab };
export type SettingsContext = "account" | "server" | "platform";

function contextForTab(tab: SettingsTab): SettingsContext {
  if (tab.startsWith("platform")) return "platform";
  return ["server-general", "channels", "roles", "members", "invites", "emojis", "stickers", "entrance-sounds", "server-applications"].includes(tab)
    ? "server" : "account";
}

const initialTheme = loadPersistedTheme();
const initialBlur = loadPersistedBlur();
const initialBlurStrength = loadPersistedBlurStrength();
const initialWallpaperEnabled = loadPersistedWallpaperEnabled();
const initialTransparent = loadPersistedTransparent();
const initialLightningEnabled = loadPersistedLightningEnabled();
const initialLightningBlur = loadPersistedLightningBlur();
const initialNeonEnabled = loadPersistedNeonEnabled();
const initialNeonIntensity = loadPersistedNeonIntensity();
const initialUiScale = loadPersistedUiScale();

// Seed the CSS variable so .lightning-bolt's filter reads the user's
// preferred blur from first paint — without this it would start at the
// 4px fallback and snap to the saved value on first setter call.
applyLightningBlur(initialLightningBlur);
// Same idea for neon: write --neon-intensity + body.neon-off on module
// load so the decorative layers paint at the user's preferred amount
// from frame 1 instead of flashing in at 0.6 and then snapping.
applyNeonStyles(initialNeonEnabled, initialNeonIntensity);
// Seed --ui-scale so the whole UI paints at the user's chosen zoom from
// frame 1 (no flash from 100% snapping to the saved value).
applyUiScale(initialUiScale);

export const useSettingsStore = create<SettingsState>((set) => ({
  isOpen: false,
  activeTab: "profile",
  context: "account",
  contextServerId: null,
  themeId: initialTheme,
  blurEnabled: initialBlur,
  blurStrength: initialBlurStrength,
  wallpaperEnabled: initialWallpaperEnabled,
  transparentBackground: initialTransparent,
  lightningEnabled: initialLightningEnabled,
  lightningBlur: initialLightningBlur,
  neonEnabled: initialNeonEnabled,
  neonIntensity: initialNeonIntensity,
  uiScale: initialUiScale,
  avatarAnimation: loadPersistedAvatarAnimation(),
  pendingWallpaperPreviewUrl: null,

  openSettings: (tab = "profile") => set({
    isOpen: true, activeTab: tab, context: contextForTab(tab),
    contextServerId: contextForTab(tab) === "server" ? useServerStore.getState().activeServerId : null,
  }),
  closeSettings: () => set({ isOpen: false }),
  setActiveTab: (tab) => set({ activeTab: tab }),

  setTheme: (id) => {
    const isCurrent = capturePreferenceScope();
    applyTheme(id);
    try {
      localStorage.setItem(THEME_STORAGE_KEY, id);
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(
      () => set({ themeId: id }),
      () => { if (isCurrent() && useSettingsStore.getState().themeId === id) usePreferencesStore.getState().set({ theme: id }); },
    );
  },

  setBlurEnabled: (enabled) => {
    const isCurrent = capturePreferenceScope();
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.blurEnabled, enabled ? "1" : "0");
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(() => set({ blurEnabled: enabled }), () => syncAppearance({ blurEnabled: enabled }, isCurrent));
  },

  setBlurStrength: (px) => {
    const isCurrent = capturePreferenceScope();
    const clamped = Math.max(BLUR_STRENGTH_MIN, Math.min(BLUR_STRENGTH_MAX, Math.round(px)));
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.blurStrength, String(clamped));
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(() => set({ blurStrength: clamped }), () => syncAppearance({ blurStrength: clamped }, isCurrent));
  },

  setWallpaperEnabled: (enabled) => {
    const isCurrent = capturePreferenceScope();
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.wallpaperEnabled, enabled ? "1" : "0");
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(() => set({ wallpaperEnabled: enabled }), () => syncAppearance({ wallpaperEnabled: enabled }, isCurrent));
  },

  setTransparentBackground: (enabled) => {
    try {
      localStorage.setItem(TRANSPARENT_KEY, enabled ? "1" : "0");
    } catch {
      /* localStorage full or inaccessible */
    }
    // Sync to Electron app settings (requires restart to take effect)
    const api = getDesktopApi();
    if (api?.setAppSetting) {
      tellDesktop((shell) => shell.setAppSetting("transparentBackground", enabled));
    }
    // Keep the account's wallpaper choice intact; the renderer applies this
    // device-local override, including after server hydration/account switches.
    set({ transparentBackground: enabled });
  },

  setLightningEnabled: (enabled) => {
    const isCurrent = capturePreferenceScope();
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.lightningEnabled, enabled ? "1" : "0");
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(() => set({ lightningEnabled: enabled }), () => syncAppearance({ lightningEnabled: enabled }, isCurrent));
  },

  setLightningBlur: (px) => {
    const isCurrent = capturePreferenceScope();
    const clamped = Math.max(LIGHTNING_BLUR_MIN, Math.min(LIGHTNING_BLUR_MAX, Math.round(px)));
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.lightningBlur, String(clamped));
    } catch {
      /* localStorage full or inaccessible */
    }
    applyLightningBlur(clamped);
    completePreferenceMutation(() => set({ lightningBlur: clamped }), () => syncAppearance({ lightningBlur: clamped }, isCurrent));
  },

  setNeonEnabled: (enabled) => {
    const isCurrent = capturePreferenceScope();
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.neonEnabled, enabled ? "1" : "0");
    } catch {
      /* localStorage full or inaccessible */
    }
    // Re-apply both pieces so the body class flips alongside the variable.
    // Reads the current intensity from the store rather than receiving it
    // as an argument — keeps the call sites symmetrical with lightning.
    applyNeonStyles(enabled, useSettingsStore.getState().neonIntensity);
    completePreferenceMutation(() => set({ neonEnabled: enabled }), () => syncAppearance({ neonEnabled: enabled }, isCurrent));
  },

  setNeonIntensity: (pct) => {
    const isCurrent = capturePreferenceScope();
    const clamped = Math.max(NEON_INTENSITY_MIN, Math.min(NEON_INTENSITY_MAX, Math.round(pct)));
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.neonIntensity, String(clamped));
    } catch {
      /* localStorage full or inaccessible */
    }
    applyNeonStyles(useSettingsStore.getState().neonEnabled, clamped);
    completePreferenceMutation(() => set({ neonIntensity: clamped }), () => syncAppearance({ neonIntensity: clamped }, isCurrent));
  },

  setUiScale: (pct) => {
    const isCurrent = capturePreferenceScope();
    const clamped = Math.max(UI_SCALE_MIN, Math.min(UI_SCALE_MAX, Math.round(pct)));
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.uiScale, String(clamped));
    } catch {
      /* localStorage full or inaccessible */
    }
    applyUiScale(clamped);
    completePreferenceMutation(() => set({ uiScale: clamped }), () => syncAppearance({ uiScale: clamped }, isCurrent));
  },

  setAvatarAnimation: (mode) => {
    const isCurrent = capturePreferenceScope();
    try {
      localStorage.setItem(APPEARANCE_STORAGE_KEYS.avatarAnimation, mode);
    } catch {
      /* localStorage full or inaccessible */
    }
    completePreferenceMutation(() => set({ avatarAnimation: mode }), () => syncAppearance({ avatarAnimation: mode }, isCurrent));
  },

  setPendingWallpaperPreviewUrl: (url) => set({ pendingWallpaperPreviewUrl: url }),

  applyFromServer: (themeId: string) => {
    if (isOfferedTheme(themeId)) {
      const id = themeId as ThemeId;
      applyTheme(id);
      try {
        localStorage.setItem(THEME_STORAGE_KEY, id);
      } catch { /* ignore */ }
      set({ themeId: id });
    }
  },
  applyAppearanceFromServer: (partial) => {
    const next: Partial<AppearancePreferences> = {};
    const numbers = {
      blurStrength: [BLUR_STRENGTH_MIN, BLUR_STRENGTH_MAX],
      lightningBlur: [LIGHTNING_BLUR_MIN, LIGHTNING_BLUR_MAX],
      neonIntensity: [NEON_INTENSITY_MIN, NEON_INTENSITY_MAX],
      uiScale: [UI_SCALE_MIN, UI_SCALE_MAX],
    } as const;
    for (const key of ["blurEnabled", "wallpaperEnabled", "lightningEnabled", "neonEnabled"] as const) {
      if (typeof partial[key] === "boolean") next[key] = partial[key];
    }
    for (const key of Object.keys(numbers) as (keyof typeof numbers)[]) {
      const value = partial[key];
      if (typeof value === "number" && Number.isFinite(value)) {
        next[key] = Math.max(numbers[key][0], Math.min(numbers[key][1], value));
      }
    }
    if (partial.avatarAnimation === "hover" || partial.avatarAnimation === "always") next.avatarAnimation = partial.avatarAnimation;
    const merged = { ...useSettingsStore.getState(), ...next };
    applyLightningBlur(merged.lightningBlur);
    applyNeonStyles(merged.neonEnabled, merged.neonIntensity);
    applyUiScale(merged.uiScale);
    const storageKeys = {
      blurEnabled: APPEARANCE_STORAGE_KEYS.blurEnabled, blurStrength: APPEARANCE_STORAGE_KEYS.blurStrength,
      wallpaperEnabled: APPEARANCE_STORAGE_KEYS.wallpaperEnabled, lightningEnabled: APPEARANCE_STORAGE_KEYS.lightningEnabled,
      lightningBlur: APPEARANCE_STORAGE_KEYS.lightningBlur, neonEnabled: APPEARANCE_STORAGE_KEYS.neonEnabled,
      neonIntensity: APPEARANCE_STORAGE_KEYS.neonIntensity, uiScale: APPEARANCE_STORAGE_KEYS.uiScale, avatarAnimation: APPEARANCE_STORAGE_KEYS.avatarAnimation,
    };
    try {
      for (const key of Object.keys(next) as (keyof AppearancePreferences)[]) {
        const value = next[key];
        localStorage.setItem(storageKeys[key], typeof value === "boolean" ? (value ? "1" : "0") : String(value));
      }
    } catch { /* Cache is best effort; server preferences remain authoritative. */ }
    set(next);
  },
  resetAccountPreferences: (preserveSessionState = false, isCurrent = () => true) => {
    if (!isCurrent()) return;
    useSettingsStore.getState().applyFromServer(DEFAULT_THEME);
    // Both actions notify synchronous subscribers; their owner can retire
    // before the next reset or before clearing a replacement preview.
    if (!isCurrent()) return;
    useSettingsStore.getState().applyAppearanceFromServer(APPEARANCE_DEFAULTS);
    if (!isCurrent()) return;
    if (!preserveSessionState) set({ pendingWallpaperPreviewUrl: null });
  },
}));

// Apply persisted theme on module load
applyTheme(initialTheme);
