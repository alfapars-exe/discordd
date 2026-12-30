/**
 * AppearanceSettings — theme picker, wallpaper, and overlay-effect toggles.
 *
 * Polished in Track S to match the Discord pattern the user referenced:
 *   1. A live preview block at the top so theme + accessibility changes
 *      show up immediately without scrolling around the app.
 *   2. Effect toggles (blur, transparent) collapsed into a single
 *      "Overlay effects" group instead of three separate H2s.
 *   3. Drag-and-drop wallpaper area instead of the file-picker button.
 *   4. Theme cards keep the swatch layout but get a hover lift +
 *      stronger active ring so the selected one is impossible to miss.
 */

import { useEffect, useRef, useState } from "react";
import { useSettingsDraft } from "./settingsWorkspaceContext";
import { useTranslation } from "react-i18next";
import {
  useSettingsStore,
  scaleFromPosition,
  UI_SCALE_MIN,
  UI_SCALE_MAX,
  UI_SCALE_STEP,
} from "../../stores/settingsStore";
import { useAuthStore } from "../../stores/authStore";
import { useReducedMotion } from "../../hooks/useReducedMotion";
import { useToastStore } from "../../stores/toastStore";
import { uploadWallpaper, deleteWallpaper } from "../../api/profile";
import { resolveAssetUrl } from "../../utils/constants";
import { clearWallpaperCache } from "../../utils/wallpaperCache";
import { THEMES, THEME_ORDER, type ThemeId } from "../../styles/themes";
import { isDesktopShell } from "../../utils/constants";
import { SHELL_REDESIGN } from "../../utils/uiRedesign";
import { activateOnKey } from "../../utils/activateOnKey";

function AppearanceSettings() {
  const { t } = useTranslation("settings");
  const themeId = useSettingsStore((s) => s.themeId);
  const setTheme = useSettingsStore((s) => s.setTheme);
  const blurEnabled = useSettingsStore((s) => s.blurEnabled);
  const setBlurEnabled = useSettingsStore((s) => s.setBlurEnabled);
  const blurStrength = useSettingsStore((s) => s.blurStrength);
  const setBlurStrength = useSettingsStore((s) => s.setBlurStrength);
  const wallpaperEnabled = useSettingsStore((s) => s.wallpaperEnabled);
  const setWallpaperEnabled = useSettingsStore((s) => s.setWallpaperEnabled);
  const transparentBackground = useSettingsStore((s) => s.transparentBackground);
  const setTransparentBackground = useSettingsStore((s) => s.setTransparentBackground);
  const lightningEnabled = useSettingsStore((s) => s.lightningEnabled);
  const setLightningEnabled = useSettingsStore((s) => s.setLightningEnabled);
  const lightningBlur = useSettingsStore((s) => s.lightningBlur);
  const setLightningBlur = useSettingsStore((s) => s.setLightningBlur);
  const neonEnabled = useSettingsStore((s) => s.neonEnabled);
  const setNeonEnabled = useSettingsStore((s) => s.setNeonEnabled);
  const neonIntensity = useSettingsStore((s) => s.neonIntensity);
  const setNeonIntensity = useSettingsStore((s) => s.setNeonIntensity);
  const uiScale = useSettingsStore((s) => s.uiScale);
  const setUiScale = useSettingsStore((s) => s.setUiScale);
  const setPendingWallpaperPreviewUrl = useSettingsStore((s) => s.setPendingWallpaperPreviewUrl);
  const avatarAnimation = useSettingsStore((s) => s.avatarAnimation);
  const setAvatarAnimation = useSettingsStore((s) => s.setAvatarAnimation);
  const reduceMotion = useReducedMotion();
  const user = useAuthStore((s) => s.user);
  const updateUser = useAuthStore((s) => s.updateUser);
  const addToast = useToastStore((s) => s.addToast);

  // Track initial value to detect change — restart needed in either
  // direction. useState with a lazy initializer freezes the value at
  // mount; we never call the setter, so it stays the mount-time
  // snapshot. (useRef.current was flagged by react-hooks/refs as a
  // render-time ref read; useMemo([]) lies about deps.)
  const [initialTransparent] = useState(() => transparentBackground);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [isUploading, setIsUploading] = useState(false);
  const [pendingFile, setPendingFile] = useState<File | null>(null);
  const [pendingPreviewUrl, setPendingPreviewUrl] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  useSettingsDraft(pendingFile !== null || isUploading);
  const previewToRelease = useRef<string | null>(null);
  useEffect(() => () => {
    if (previewToRelease.current) {
      URL.revokeObjectURL(previewToRelease.current);
      setPendingWallpaperPreviewUrl(null);
    }
  }, [setPendingWallpaperPreviewUrl]);
  // UI-scale slider — LIVE synchronous scaling without flicker. The slider sits
  // INSIDE the zoomed UI, so reading the value back from the (reflowing) native
  // <input type=range> track during a live zoom oscillates between adjacent
  // steps (the reported grow/shrink flicker). Instead we track a "virtual
  // position" seeded at the pointer-down point and advanced by PHYSICAL pointer
  // deltas (PointerEvent.movementX — immune to the zoom reflow), mapped to a
  // percentage via scaleFromPosition(). No track-geometry feedback → smooth.
  const uiScaleTrackRef = useRef<HTMLDivElement>(null);
  const uiScaleDragRef = useRef<{ pos: number; trackPx: number } | null>(null);

  function uiScalePointerDown(e: React.PointerEvent<HTMLDivElement>) {
    const track = uiScaleTrackRef.current;
    if (!track) return;
    const rect = track.getBoundingClientRect();
    const pos = e.clientX - rect.left;
    uiScaleDragRef.current = { pos, trackPx: rect.width };
    track.setPointerCapture(e.pointerId);
    setUiScale(scaleFromPosition(pos, rect.width));
  }
  function uiScalePointerMove(e: React.PointerEvent<HTMLDivElement>) {
    const drag = uiScaleDragRef.current;
    if (!drag) return;
    // movementX is a PHYSICAL pointer delta — it does not change when the live
    // zoom reflows the track, so accumulating it cannot feed back into itself.
    drag.pos += e.movementX;
    setUiScale(scaleFromPosition(drag.pos, drag.trackPx));
  }
  function uiScalePointerUp(e: React.PointerEvent<HTMLDivElement>) {
    uiScaleDragRef.current = null;
    try {
      uiScaleTrackRef.current?.releasePointerCapture(e.pointerId);
    } catch {
      /* pointer capture already released */
    }
  }
  function uiScaleKeyDown(e: React.KeyboardEvent<HTMLDivElement>) {
    let next: number;
    switch (e.key) {
      case "ArrowRight":
      case "ArrowUp":
        next = uiScale + UI_SCALE_STEP;
        break;
      case "ArrowLeft":
      case "ArrowDown":
        next = uiScale - UI_SCALE_STEP;
        break;
      case "PageUp":
        next = uiScale + UI_SCALE_STEP * 2;
        break;
      case "PageDown":
        next = uiScale - UI_SCALE_STEP * 2;
        break;
      case "Home":
        next = UI_SCALE_MIN;
        break;
      case "End":
        next = UI_SCALE_MAX;
        break;
      default:
        return;
    }
    e.preventDefault();
    setUiScale(next); // setUiScale clamps to [UI_SCALE_MIN, UI_SCALE_MAX]
  }

  function acceptFile(file: File) {
    if (pendingPreviewUrl) URL.revokeObjectURL(pendingPreviewUrl);
    const blobUrl = URL.createObjectURL(file);
    previewToRelease.current = blobUrl;
    setPendingFile(file);
    setPendingPreviewUrl(blobUrl);
    setPendingWallpaperPreviewUrl(blobUrl);
  }

  function handleWallpaperSelect(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (file) acceptFile(file);
  }

  function handleDrop(e: React.DragEvent<HTMLDivElement>) {
    e.preventDefault();
    setIsDragging(false);
    const file = e.dataTransfer.files?.[0];
    if (!file) return;
    // Match the <input>'s accept list — only image/jpeg, image/png, image/webp.
    if (!/^image\/(jpe?g|png|webp)$/.test(file.type)) {
      addToast("error", t("wallpaperBadType", { defaultValue: "Unsupported file type" }));
      return;
    }
    acceptFile(file);
  }

  function handleCancelPending() {
    if (pendingPreviewUrl) URL.revokeObjectURL(pendingPreviewUrl);
    previewToRelease.current = null;
    setPendingFile(null);
    setPendingPreviewUrl(null);
    setPendingWallpaperPreviewUrl(null);
  }

  async function handleSavePending() {
    if (!pendingFile) return;

    setIsUploading(true);
    const res = await uploadWallpaper(pendingFile);
    setIsUploading(false);

    if (res.success && res.data) {
      await clearWallpaperCache();
      updateUser({ wallpaper_url: res.data.wallpaper_url });
      setPendingWallpaperPreviewUrl(null);
      if (pendingPreviewUrl) URL.revokeObjectURL(pendingPreviewUrl);
      previewToRelease.current = null;
      setPendingFile(null);
      setPendingPreviewUrl(null);
      addToast("success", t("wallpaperUpdated"));
    } else {
      addToast("error", t("wallpaperUploadError"));
    }
  }

  async function handleRemoveWallpaper() {
    const res = await deleteWallpaper();
    if (res.success) {
      await clearWallpaperCache();
      updateUser({ wallpaper_url: null });
      addToast("success", t("wallpaperRemoved"));
    } else {
      addToast("error", t("wallpaperRemoveError"));
    }
  }

  function handleSelectTheme(id: ThemeId) {
    setTheme(id);
  }

  const currentWallpaperUrl = pendingPreviewUrl
    ?? (user?.wallpaper_url ? resolveAssetUrl(user.wallpaper_url) : null);

  return (
    <div>
      {/* ─── Live preview block — same shape as AccessibilitySettings ─── */}
      <div className="vs-section acc-preview-section">
        <div className="vs-label">{t("acc.preview")}</div>
        <div className="acc-preview">
          <div className="acc-preview-msg">
            <div className="acc-preview-avatar" />
            <div className="acc-preview-body">
              <div className="acc-preview-head">
                <span className="acc-preview-author">{user?.display_name?.trim() || user?.username?.trim() || t("acc.previewIdentity")}</span>
                <span className="acc-preview-time">21:38</span>
              </div>
              <div className="acc-preview-text">{t("acc.previewMsg1")}</div>
              <div className="acc-preview-reactions">
                <span className="acc-preview-react">🌱 3</span>
                <span className="acc-preview-react">🦜 1</span>
              </div>
            </div>
          </div>
          <div className="acc-preview-msg">
            <div className="acc-preview-avatar" />
            <div className="acc-preview-body">
              <div className="acc-preview-text">
                {t("acc.previewMsg2")}{" "}
                <a href="#" onClick={(e) => e.preventDefault()}>
                  https://example.com/themes
                </a>
              </div>
              <button type="button" className="acc-preview-button">
                {t("acc.previewButton")}
              </button>
            </div>
          </div>
        </div>
      </div>

      {/* ─── Theme picker ──────────────────────────────────────────── */}
      <h2 className="settings-section-title" data-settings-section="theme">{t("themeTitle")}</h2>
      <p className="theme-section-desc">{t("themeDescription")}</p>

      <div className="theme-grid">
        {THEME_ORDER.map((id) => {
          const theme = THEMES[id];
          const isActive = id === themeId;

          return (
            <button
              key={id}
              className={`theme-card${isActive ? " theme-card-active" : ""}`}
              onClick={() => handleSelectTheme(id)}
              type="button"
              aria-pressed={isActive}
              title={SHELL_REDESIGN ? t(theme.nameKey) : undefined}
            >
              <div className="theme-swatches">
                {theme.swatches.map((color, i) => (
                  <span
                    key={i}
                    className="theme-swatch"
                    style={{ background: color }}
                  />
                ))}
              </div>

              <span className="theme-card-name">{t(theme.nameKey)}</span>
              <span className="theme-card-desc">{t(theme.descKey)}</span>

              {isActive && <span className="theme-card-check">&#10003;</span>}
            </button>
          );
        })}
      </div>
      {SHELL_REDESIGN && THEMES[themeId] && (
        <p className="theme-current" aria-hidden="true">
          <strong>{t(THEMES[themeId].nameKey)}</strong> · {t(THEMES[themeId].descKey)}
        </p>
      )}

      {/* ─── App / UI scale — whole-interface zoom (Appearance request) ─── */}
      <h2 className="settings-section-title" data-settings-section="scale" style={{ marginTop: 28 }}>
        {t("uiScaleTitle", { defaultValue: "Uygulama olcegi" })}
      </h2>
      <p className="theme-section-desc">
        {t("uiScaleDescription", { defaultValue: "Tum arayuzu tarayici yakinlastirmasi gibi olceklendirir." })}
      </p>
      <div className="settings-toggle-row" style={{ alignItems: "center", gap: 12 }}>
        <span style={{ minWidth: 140 }}>{t("uiScaleLabel", { defaultValue: "Uygulama olcegi" })}</span>
        <div
          ref={uiScaleTrackRef}
          className="ui-scale-slider"
          role="slider"
          tabIndex={0}
          aria-label={t("uiScaleLabel", { defaultValue: "Uygulama olcegi" })}
          aria-valuemin={UI_SCALE_MIN}
          aria-valuemax={UI_SCALE_MAX}
          aria-valuenow={uiScale}
          aria-valuetext={`${uiScale}%`}
          onPointerDown={uiScalePointerDown}
          onPointerMove={uiScalePointerMove}
          onPointerUp={uiScalePointerUp}
          onPointerCancel={uiScalePointerUp}
          onKeyDown={uiScaleKeyDown}
        >
          <div
            className="ui-scale-slider-fill"
            style={{ width: `${((uiScale - UI_SCALE_MIN) / (UI_SCALE_MAX - UI_SCALE_MIN)) * 100}%` }}
          />
          <div
            className="ui-scale-slider-thumb"
            style={{ left: `${((uiScale - UI_SCALE_MIN) / (UI_SCALE_MAX - UI_SCALE_MIN)) * 100}%` }}
          />
        </div>
        <span style={{ minWidth: 38, textAlign: "right", color: "var(--t2)", fontVariantNumeric: "tabular-nums" }}>
          {uiScale}%
        </span>
      </div>
      {uiScale !== 100 && (
        <button
          type="button"
          className="settings-btn settings-btn-secondary"
          style={{ marginTop: 8 }}
          onClick={() => setUiScale(100)}
        >
          {t("uiScaleReset", { defaultValue: "100%'e sifirla" })}
        </button>
      )}

      {/* ─── Animated avatars — hover-only (default) or always ─────── */}
      <h2 className="settings-section-title" data-settings-section="avatars" style={{ marginTop: 28 }}>{t("avatarAnimationMode")}</h2>
      <div className="settings-field">
        <select
          className="settings-input"
          aria-label={t("avatarAnimationMode")}
          value={avatarAnimation}
          onChange={(e) => setAvatarAnimation(e.target.value === "always" ? "always" : "hover")}
        >
          <option value="hover">{t("avatarAnimationHover")}</option>
          <option value="always">{t("avatarAnimationAlways")}</option>
        </select>
      </div>
      {reduceMotion && (
        <p className="theme-section-desc" style={{ marginTop: 4 }}>
          {t("avatarAnimationReducedMotionNote")}
        </p>
      )}

      {/* ─── Wallpaper — drag-drop zone ─────────────────────────────── */}
      <h2 className="settings-section-title" data-settings-section="wallpaper" style={{ marginTop: 28 }}>{t("wallpaperTitle")}</h2>
      <p className="theme-section-desc">{t("wallpaperDescription")}</p>
      {transparentBackground && <p className="theme-section-desc">{t("wallpaperTransparencyOverride")}</p>}

      <label className="settings-toggle-row">
        <span>{t("wallpaperEnable")}</span>
        <button
          className={`ub-switch${wallpaperEnabled ? " active" : ""}`}
          onClick={() => setWallpaperEnabled(!wallpaperEnabled)}
          role="switch"
          aria-checked={wallpaperEnabled}
          type="button"
        >
          <span className="ub-switch-thumb" />
        </button>
      </label>

      <div
        className={`wallpaper-dropzone${isDragging ? " dragging" : ""}${currentWallpaperUrl ? " has-image" : ""}`}
        onDragOver={(e) => { e.preventDefault(); setIsDragging(true); }}
        onDragLeave={() => setIsDragging(false)}
        onDrop={handleDrop}
        onClick={() => !pendingFile && fileInputRef.current?.click()}
        role="button"
        tabIndex={0}
        onKeyDown={(e) => activateOnKey(e, () => { if (!pendingFile) fileInputRef.current?.click(); })}
        aria-label={t("wallpaperChoose")}
      >
        {currentWallpaperUrl ? (
          <>
            <img src={currentWallpaperUrl} alt="" className="wallpaper-dropzone-img" />
            <div className="wallpaper-dropzone-overlay">
              {t("wallpaperReplaceHint", { defaultValue: "Click or drop a new image to replace" })}
            </div>
          </>
        ) : (
          <div className="wallpaper-dropzone-empty">
            <div className="wallpaper-dropzone-icon">🖼️</div>
            <div className="wallpaper-dropzone-text">
              {t("wallpaperDropHint", { defaultValue: "Click or drag an image here" })}
            </div>
            <div className="wallpaper-dropzone-types">JPEG · PNG · WebP</div>
          </div>
        )}
        <input
          ref={fileInputRef}
          type="file"
          accept="image/jpeg,image/png,image/webp"
          hidden
          onChange={handleWallpaperSelect}
        />
      </div>

      <div className="wallpaper-actions">
        {pendingFile ? (
          <>
            <button
              type="button"
              className="settings-btn"
              onClick={handleSavePending}
              disabled={isUploading}
            >
              {isUploading ? t("loading") : t("saveChanges")}
            </button>
            <button
              type="button"
              className="settings-btn settings-btn-secondary"
              onClick={handleCancelPending}
              disabled={isUploading}
            >
              {t("cancel", { ns: "common" })}
            </button>
          </>
        ) : (
          user?.wallpaper_url && (
            <button
              type="button"
              className="settings-btn settings-btn-danger"
              onClick={handleRemoveWallpaper}
            >
              {t("wallpaperRemove")}
            </button>
          )
        )}
      </div>

      {/* ─── Overlay effects — blur + transparent grouped ───────────── */}
      <h2 className="settings-section-title" data-settings-section="effects" style={{ marginTop: 28 }}>
        {t("overlayEffects", { defaultValue: "Görsel Efektler" })}
      </h2>
      <p className="theme-section-desc">{t("blurDescription")}</p>

      <label className="settings-toggle-row">
        <span>{t("blurTitle")}</span>
        <button
          className={`ub-switch${blurEnabled ? " active" : ""}`}
          onClick={() => setBlurEnabled(!blurEnabled)}
          role="switch"
          aria-checked={blurEnabled}
          type="button"
          disabled={transparentBackground}
        >
          <span className="ub-switch-thumb" />
        </button>
      </label>

      {transparentBackground && (
        <p className="theme-section-desc" style={{ color: "var(--yellow)" }}>
          {t("blurDisabledInTransparent")}
        </p>
      )}

      {blurEnabled && !transparentBackground && (
        <label className="settings-toggle-row" style={{ alignItems: "center", gap: 12 }}>
          <span style={{ minWidth: 140 }}>{t("blurStrengthLabel")}</span>
          <input
            type="range"
            min={8}
            max={40}
            step={2}
            value={blurStrength}
            onChange={(e) => setBlurStrength(parseInt(e.target.value, 10))}
            style={{ flex: 1, accentColor: "var(--primary)" }}
            aria-label={t("blurStrengthLabel")}
          />
          <span style={{ minWidth: 46, textAlign: "right", color: "var(--t2)", fontVariantNumeric: "tabular-nums" }}>
            {blurStrength} px
          </span>
        </label>
      )}

      {/* Neon decorations — edge halo + ambient aurora. Toggle gates the
          slider, slider scales --neon-intensity. Lightning has its own
          control further down. */}
      <label className="settings-toggle-row" style={{ marginTop: 16 }}>
        <span>{t("neonTitle", { defaultValue: "Neon efektleri" })}</span>
        <button
          className={`ub-switch${neonEnabled ? " active" : ""}`}
          onClick={() => setNeonEnabled(!neonEnabled)}
          role="switch"
          aria-checked={neonEnabled}
          type="button"
        >
          <span className="ub-switch-thumb" />
        </button>
      </label>
      <p className="theme-section-desc">
        {t("neonDescription", {
          defaultValue: "Pencere kenarındaki ışıltı ve ana paneldeki aurora arka planı. Düşük donanımda yoğunluğu azaltın veya kapatın.",
        })}
      </p>

      {neonEnabled && (
        <label className="settings-toggle-row" style={{ alignItems: "center", gap: 12 }}>
          <span style={{ minWidth: 140 }}>
            {t("neonIntensityLabel", { defaultValue: "Neon yoğunluğu" })}
          </span>
          <input
            type="range"
            min={0}
            max={100}
            step={5}
            value={neonIntensity}
            onChange={(e) => setNeonIntensity(parseInt(e.target.value, 10))}
            style={{ flex: 1, accentColor: "var(--primary)" }}
            aria-label={t("neonIntensityLabel", { defaultValue: "Neon yoğunluğu" })}
          />
          <span style={{ minWidth: 38, textAlign: "right", color: "var(--t2)", fontVariantNumeric: "tabular-nums" }}>
            {neonIntensity}%
          </span>
        </label>
      )}

      {isDesktopShell() && (
        <>
          <label className="settings-toggle-row">
            <span>{t("transparentEnable")}</span>
            <button
              className={`ub-switch${transparentBackground ? " active" : ""}`}
              onClick={() => setTransparentBackground(!transparentBackground)}
              role="switch"
              aria-checked={transparentBackground}
              type="button"
            >
              <span className="ub-switch-thumb" />
            </button>
          </label>
          {transparentBackground !== initialTransparent && (
            <p className="theme-section-desc" style={{ color: "var(--yellow)", marginTop: 4 }}>
              {t("transparentRestart")}
            </p>
          )}
        </>
      )}

      {/* Lightning bolts — opt-in (Track X). Slider appears below when on. */}
      <label className="settings-toggle-row" style={{ marginTop: 16 }}>
        <span>{t("lightningTitle", { defaultValue: "Yıldırım efekti" })}</span>
        <button
          className={`ub-switch${lightningEnabled ? " active" : ""}`}
          onClick={() => setLightningEnabled(!lightningEnabled)}
          role="switch"
          aria-checked={lightningEnabled}
          type="button"
        >
          <span className="ub-switch-thumb" />
        </button>
      </label>
      <p className="theme-section-desc">
        {t("lightningDescription", {
          defaultValue: "Ana panelde animasyonlu neon yıldırımlar çakar. Düşük donanımda kapatın.",
        })}
      </p>

      {lightningEnabled && (
        <label className="settings-toggle-row" style={{ alignItems: "center", gap: 12 }}>
          <span style={{ minWidth: 140 }}>
            {t("lightningBlurLabel", { defaultValue: "Yıldırım yumuşaklığı" })}
          </span>
          <input
            type="range"
            min={0}
            max={20}
            step={1}
            value={lightningBlur}
            onChange={(e) => setLightningBlur(parseInt(e.target.value, 10))}
            style={{ flex: 1, accentColor: "var(--primary)" }}
            aria-label={t("lightningBlurLabel", { defaultValue: "Yıldırım yumuşaklığı" })}
          />
          <span style={{ minWidth: 38, textAlign: "right", color: "var(--t2)", fontVariantNumeric: "tabular-nums" }}>
            {lightningBlur}px
          </span>
        </label>
      )}
    </div>
  );
}

export default AppearanceSettings;
