import { describe, it, expect, beforeEach, vi } from "vitest";
import { useSettingsStore, scaleFromPosition, isWallpaperVisible } from "./settingsStore";

describe("wallpaper device override", () => {
  it("preserves unsaved wallpaper preview during same-account reconciliation only", () => {
    const store = useSettingsStore.getState();
    store.setPendingWallpaperPreviewUrl("blob:preview");
    store.resetAccountPreferences(true);
    expect(useSettingsStore.getState().pendingWallpaperPreviewUrl).toBe("blob:preview");
    store.resetAccountPreferences();
    expect(useSettingsStore.getState().pendingWallpaperPreviewUrl).toBeNull();
  });
  it("keeps the account preference but hides wallpaper in transparent mode after hydration and reset", () => {
    const store = useSettingsStore.getState();
    store.setWallpaperEnabled(true);
    store.setTransparentBackground(true);
    expect(useSettingsStore.getState().wallpaperEnabled).toBe(true);
    expect(isWallpaperVisible(useSettingsStore.getState())).toBe(false);
    store.applyAppearanceFromServer({ wallpaperEnabled: true });
    expect(isWallpaperVisible(useSettingsStore.getState())).toBe(false);
    store.resetAccountPreferences();
    expect(isWallpaperVisible(useSettingsStore.getState())).toBe(false);
    store.setTransparentBackground(false);
    expect(isWallpaperVisible(useSettingsStore.getState())).toBe(true);
  });
});

describe("settings reset ownership inside a destination action",()=>{
  it("receives the real presenter fence during a nested theme reset",async()=>{
    const {applyAccountPreferences}=await import("./applyAccountPreferences");
    useSettingsStore.getState().applyAppearanceFromServer({uiScale:130});
    let current=true;
    let stop=()=>{};
    stop=useSettingsStore.subscribe(()=>{
      stop();current=false;
      useSettingsStore.getState().applyAppearanceFromServer({uiScale:150});
      useSettingsStore.getState().setPendingWallpaperPreviewUrl("blob:replacement");
    });
    try {
      applyAccountPreferences(()=>current?{appearance:{uiScale:130}}:null,true,false);
      expect(useSettingsStore.getState().uiScale).toBe(150);
      expect(localStorage.getItem("mqvi_ui_scale")).toBe("150");
      expect(useSettingsStore.getState().pendingWallpaperPreviewUrl).toBe("blob:replacement");
    }finally{stop();}
  });

  it.each(["before","theme","appearance"] as const)("preserves replacement state after retirement at %s",phase=>{
    const store=useSettingsStore.getState();
    store.applyAppearanceFromServer({uiScale:130});store.setPendingWallpaperPreviewUrl("blob:alice");
    let current=phase!=="before",notifications=0;
    let stop=()=>{};
    if(current)stop=useSettingsStore.subscribe(()=>{
      notifications++;
      if(notifications!==(phase==="theme"?1:2))return;
      stop();current=false;
      useSettingsStore.getState().applyAppearanceFromServer({uiScale:150});
      useSettingsStore.getState().setPendingWallpaperPreviewUrl("blob:bob");
    });
    try {
      store.resetAccountPreferences(false,()=>current);
      const expected=phase==="before"?130:150;
      expect(useSettingsStore.getState().uiScale).toBe(expected);
      expect(localStorage.getItem("mqvi_ui_scale")).toBe(String(expected));
      expect(document.documentElement.style.getPropertyValue("--ui-scale")).toBe(String(expected/100));
      expect(useSettingsStore.getState().pendingWallpaperPreviewUrl).toBe(phase==="before"?"blob:alice":"blob:bob");
    }finally{stop();}
  });
});

/**
 * UI Scale (Appearance → Uygulama Ölçeği). The store keeps an integer percent
 * (50–200, default 100) and applies it as the --ui-scale CSS custom property
 * (a unitless zoom factor) on :root, mirroring the neon/lightning pattern.
 * globals.css turns that var into `html { zoom: var(--ui-scale) }`.
 */
describe("settingsStore — uiScale (UI Scale)", () => {
  beforeEach(() => {
    useSettingsStore.getState().setUiScale(100);
  });

  it("persists, clamps to 50–200, and writes --ui-scale as a zoom factor", () => {
    const { setUiScale } = useSettingsStore.getState();

    setUiScale(130);
    expect(useSettingsStore.getState().uiScale).toBe(130);
    expect(localStorage.getItem("mqvi_ui_scale")).toBe("130");
    expect(document.documentElement.style.getPropertyValue("--ui-scale")).toBe("1.3");

    // Clamp below the floor.
    setUiScale(40);
    expect(useSettingsStore.getState().uiScale).toBe(50);
    expect(document.documentElement.style.getPropertyValue("--ui-scale")).toBe("0.5");

    // Clamp above the ceiling.
    setUiScale(900);
    expect(useSettingsStore.getState().uiScale).toBe(200);
    expect(document.documentElement.style.getPropertyValue("--ui-scale")).toBe("2");

    // Non-integer input is rounded.
    setUiScale(133.7);
    expect(useSettingsStore.getState().uiScale).toBe(134);
  });
});

/**
 * scaleFromPosition is the pure core of the LIVE UI-scale slider. The slider
 * sits inside the zoomed UI, so the drag handler feeds it a "virtual position"
 * advanced by PHYSICAL pointer deltas (PointerEvent.movementX) — which do NOT
 * feed back through the zoomed track's reflow — instead of re-reading the
 * native input's value. This function maps that position (px from the track's
 * left edge) to a clamped, step-rounded percentage.
 */
describe("scaleFromPosition (UI-scale slider drag mapping)", () => {
  it("maps a track-relative position to a clamped, step-10 percentage", () => {
    expect(scaleFromPosition(0, 200)).toBe(50); // left edge → min
    expect(scaleFromPosition(200, 200)).toBe(200); // right edge → max
    expect(scaleFromPosition(100, 200)).toBe(130); // midpoint rounded to step 10
    expect(scaleFromPosition(40, 200)).toBe(80);
    expect(scaleFromPosition(52, 200)).toBe(90);
  });

  it("clamps positions outside the track", () => {
    expect(scaleFromPosition(-50, 200)).toBe(50);
    expect(scaleFromPosition(9999, 200)).toBe(200);
  });

  it("guards against a zero or negative track width (no NaN/Infinity)", () => {
    expect(scaleFromPosition(50, 0)).toBe(50);
    expect(scaleFromPosition(50, -10)).toBe(50);
  });

  it("is monotonic non-decreasing in position (no oscillation)", () => {
    let prev = -Infinity;
    for (let p = -20; p <= 220; p += 5) {
      const v = scaleFromPosition(p, 200);
      expect(v).toBeGreaterThanOrEqual(prev);
      prev = v;
    }
  });
});

/**
 * Background blur default flip (2026-08-13, product decision): blur used to
 * default ON (hardware-heuristic). It now defaults OFF for everyone,
 * including clients that already had "1" persisted from the old default —
 * we can't tell an explicit opt-in from the old auto-on default, so this is
 * a deliberate one-time reset gated by a migration marker key. Each test
 * re-imports the module fresh (vi.resetModules) to replay module-load-time
 * migration logic, mirroring the pattern in e2eeStore.test.ts.
 */
describe("settingsStore — blur default migration", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("forces blurEnabled off on first load even if '1' was already persisted, and marks the migration done", async () => {
    localStorage.setItem("mqvi_blur_enabled", "1");

    vi.resetModules();
    const fresh = await import("./settingsStore");

    expect(fresh.useSettingsStore.getState().blurEnabled).toBe(false);
    expect(localStorage.getItem("mqvi_blur_enabled")).toBe("0");
    expect(localStorage.getItem("mqvi_blur_default_migrated_v1")).toBe("1");
  });

  it("defaults to false for a brand-new client with nothing persisted", async () => {
    vi.resetModules();
    const fresh = await import("./settingsStore");

    expect(fresh.useSettingsStore.getState().blurEnabled).toBe(false);
  });

  it("respects an explicit re-enable made after the one-time migration already ran", async () => {
    localStorage.setItem("mqvi_blur_default_migrated_v1", "1");
    localStorage.setItem("mqvi_blur_enabled", "1");

    vi.resetModules();
    const fresh = await import("./settingsStore");

    expect(fresh.useSettingsStore.getState().blurEnabled).toBe(true);
  });
});

/**
 * Blur strength (Appearance → Background blur, 8-40px, default 20, step 2).
 * Mirrors the lightningBlur/neonIntensity setter tests above — persists to
 * localStorage and clamps to range.
 */
describe("settingsStore — blurStrength", () => {
  beforeEach(() => {
    useSettingsStore.getState().setBlurStrength(20);
  });

  it("defaults to 20px", () => {
    expect(useSettingsStore.getState().blurStrength).toBe(20);
  });

  it("persists and clamps to the 8-40 range", () => {
    const { setBlurStrength } = useSettingsStore.getState();

    setBlurStrength(30);
    expect(useSettingsStore.getState().blurStrength).toBe(30);
    expect(localStorage.getItem("mqvi_blur_strength")).toBe("30");

    setBlurStrength(2);
    expect(useSettingsStore.getState().blurStrength).toBe(8);

    setBlurStrength(999);
    expect(useSettingsStore.getState().blurStrength).toBe(40);
  });
});

/**
 * Animated avatars (Appearance → "Animated avatars"). Default "hover";
 * persisted under hichat-avatar-animation. Module-load hydration is replayed
 * with vi.resetModules, like the blur migration tests above.
 */
describe("settingsStore — avatarAnimation", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("defaults to hover with nothing (or garbage) persisted", async () => {
    vi.resetModules();
    let fresh = await import("./settingsStore");
    expect(fresh.useSettingsStore.getState().avatarAnimation).toBe("hover");

    localStorage.setItem("hichat-avatar-animation", "sometimes");
    vi.resetModules();
    fresh = await import("./settingsStore");
    expect(fresh.useSettingsStore.getState().avatarAnimation).toBe("hover");
  });

  it("persists the setter value and hydrates it on the next load", async () => {
    vi.resetModules();
    const first = await import("./settingsStore");
    first.useSettingsStore.getState().setAvatarAnimation("always");
    expect(first.useSettingsStore.getState().avatarAnimation).toBe("always");
    expect(localStorage.getItem("hichat-avatar-animation")).toBe("always");

    vi.resetModules();
    const second = await import("./settingsStore");
    expect(second.useSettingsStore.getState().avatarAnimation).toBe("always");
  });
});

describe("redesign-only themes outside redesign builds", () => {
  it("ignores a synced or stored Graphite choice when the flag is off", async () => {
    vi.resetModules();
    vi.stubEnv("VITE_UI_REDESIGN", "");
    localStorage.setItem("mqvi_theme", "graphite");
    try {
      const { useSettingsStore: store } = await import("./settingsStore");
      expect(store.getState().themeId).toBe("midnight");
      store.getState().applyFromServer("graphite");
      expect(store.getState().themeId).toBe("midnight");
      store.getState().applyFromServer("ocean");
      expect(store.getState().themeId).toBe("ocean");
    } finally {
      localStorage.removeItem("mqvi_theme");
      vi.unstubAllEnvs();
      vi.resetModules();
    }
  });
});
