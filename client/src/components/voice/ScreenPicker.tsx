/**
 * ScreenPicker — Screen share source selection modal (Electron only).
 *
 * Flow: main process sends "show-screen-picker" IPC with desktopCapturer sources ->
 * user picks a source -> "screen-picker-result" IPC sends source ID back ->
 * cancel sends null -> main callback(null) cancels the stream.
 */

import { useState, useEffect, useCallback, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useVoiceStore } from "../../stores/voiceStore";
import { getDesktopApi } from "../../platform/desktop";

interface PickerSource {
  id: string;
  name: string;
  thumbnail: string;
  appIcon: string | null;
}

/**
 * Normalize the wire shape (where `appIcon` is optional because legacy
 * IPC paths don't populate it) to the strict picker shape (where it's
 * always set, possibly to `null`).
 */
function normalizeSources(
  incoming: { id: string; name: string; thumbnail: string; appIcon?: string | null }[],
): PickerSource[] {
  return incoming.map((s) => ({
    id: s.id,
    name: s.name,
    thumbnail: s.thumbnail,
    appIcon: s.appIcon ?? null,
  }));
}

/**
 * Source preview. Normally the live desktopCapturer thumbnail; when it's empty
 * the picker is running in safe mode (electron/picker-safe-mode.ts disabled
 * thumbnail capture after a screen-picker crash on this machine), so we draw a
 * kind-appropriate glyph instead of a broken <img>.
 */
function SourceThumbnail({ source }: { source: PickerSource }) {
  if (source.thumbnail) {
    return (
      <img
        src={source.thumbnail}
        alt=""
        className="sp-thumbnail"
        draggable={false}
      />
    );
  }
  const isScreen = source.id.startsWith("screen:");
  return (
    <div className="sp-thumbnail-placeholder" aria-hidden="true">
      {isScreen ? (
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
          <rect x="2" y="3" width="20" height="14" rx="2" ry="2" />
          <line x1="8" y1="21" x2="16" y2="21" />
          <line x1="12" y1="17" x2="12" y2="21" />
        </svg>
      ) : (
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
          <rect x="3" y="3" width="18" height="18" rx="2" ry="2" />
          <line x1="3" y1="9" x2="21" y2="9" />
        </svg>
      )}
    </div>
  );
}

function ScreenPicker() {
  const { t } = useTranslation("voice");
  const [sources, setSources] = useState<PickerSource[] | null>(null);
  const [activeTab, setActiveTab] = useState<"screens" | "windows">("screens");
  const [isRefreshing, setIsRefreshing] = useState(false);
  const screenShareAudio = useVoiceStore((s) => s.screenShareAudio);
  const setScreenShareAudio = useVoiceStore((s) => s.setScreenShareAudio);

  useEffect(() => {
    const api = getDesktopApi();
    if (!api) return;

    const stopShow = api.onShowScreenPicker((incoming) => {
      const hasScreens = incoming.some(source => source.id.startsWith("screen:"));
      const hasWindows = incoming.some(source => source.id.startsWith("window:"));
      if (hasScreens !== hasWindows) setActiveTab(hasScreens ? "screens" : "windows");
      setSources(normalizeSources(incoming));
      setIsRefreshing(false);
    });

    const stopRefresh = api.onScreenPickerRefreshResult?.((incoming) => {
      setSources(current => current === null ? null : normalizeSources(incoming));
      setIsRefreshing(false);
    });

    const stopDismiss = api.onScreenPickerDismissed?.(() => {
      setSources(null);
      setIsRefreshing(false);
    });

    return () => {
      stopDismiss?.();
      stopShow?.();
      if (stopRefresh) stopRefresh();
      else api.removeScreenPickerRefreshListener?.();
    };
  }, []);

  const handleSelect = useCallback((sourceId: string) => {
    getDesktopApi()?.sendScreenPickerResult(sourceId);
    setSources(null);
  }, []);

  const handleCancel = useCallback(() => {
    getDesktopApi()?.sendScreenPickerResult(null);
    setSources(null);
  }, []);

  const handleRefresh = useCallback(() => {
    setIsRefreshing(true);
    getDesktopApi()?.refreshScreenPickerSources?.();
  }, []);

  const dialogRef = useRef<HTMLDialogElement>(null);
  const isOpen = sources !== null;
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!isOpen || !dialog) return;
    const opener = document.activeElement;
    dialog.showModal();
    return () => {
      dialog.close();
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, [isOpen]);

  if (!sources) return null;

  // Group sources: screens (screen:*) and windows (window:*)
  const screens = sources.filter((s) => s.id.startsWith("screen:"));
  const windows = sources.filter((s) => s.id.startsWith("window:"));

  const activeSources = activeTab === "screens" ? screens : windows;

  return (
    <dialog ref={dialogRef} className="sp-overlay" aria-labelledby="screen-picker-title"
      onCancel={(event) => { event.preventDefault(); handleCancel(); }}>
      <button type="button" className="sp-backdrop" tabIndex={-1} aria-label={t("common:close")} onClick={handleCancel} />
      <div className="sp-card">
        <div className="sp-header">
          <h2 id="screen-picker-title" className="sp-title">{t("screenPickerTitle")}</h2>
          <div className="sp-header-actions">
            <button
              className="sp-icon-btn"
              onClick={handleRefresh}
              disabled={isRefreshing}
              title={t("screenPickerRefresh")}
              aria-label={t("screenPickerRefresh")}
            >
              <svg
                width="16"
                height="16"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
                style={isRefreshing ? { animation: "sp-spin 0.8s linear infinite" } : undefined}
              >
                <polyline points="23 4 23 10 17 10" />
                <polyline points="1 20 1 14 7 14" />
                <path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15" />
              </svg>
            </button>
            <button className="sp-close" aria-label={t("common:close")} onClick={handleCancel}>
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <line x1="18" y1="6" x2="6" y2="18" />
                <line x1="6" y1="6" x2="18" y2="18" />
              </svg>
            </button>
          </div>
        </div>

        <div className="sp-tabs">
          <button
            className={`sp-tab${activeTab === "screens" ? " sp-tab-active" : ""}`}
            onClick={() => setActiveTab("screens")}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <rect x="2" y="3" width="20" height="14" rx="2" ry="2" />
              <line x1="8" y1="21" x2="16" y2="21" />
              <line x1="12" y1="17" x2="12" y2="21" />
            </svg>
            {t("screenPickerScreens")}
            <span className="sp-tab-count">{screens.length}</span>
          </button>
          <button
            className={`sp-tab${activeTab === "windows" ? " sp-tab-active" : ""}`}
            onClick={() => setActiveTab("windows")}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <rect x="3" y="3" width="18" height="18" rx="2" ry="2" />
              <line x1="3" y1="9" x2="21" y2="9" />
            </svg>
            {t("screenPickerWindows")}
            <span className="sp-tab-count">{windows.length}</span>
          </button>
        </div>

        <div className="sp-grid">
          {activeSources.length === 0 ? (
            <div className="sp-empty">{t("screenPickerNoSources")}</div>
          ) : (
            activeSources.map((source) => (
              <button
                key={source.id}
                className="sp-source"
                onClick={() => handleSelect(source.id)}
                title={source.name}
              >
                <div className="sp-thumbnail-wrap">
                  <SourceThumbnail source={source} />
                </div>
                <span className="sp-source-name">
                  {source.appIcon && (
                    <img
                      src={source.appIcon}
                      alt=""
                      className="sp-app-icon"
                      draggable={false}
                    />
                  )}
                  {source.name}
                </span>
              </button>
            ))
          )}
        </div>
        {activeTab === "windows" && (
          <div className="sp-hint">{t("screenPickerWindowHint")}</div>
        )}

        <div className="sp-footer">
          <label className="sp-audio-toggle">
            <span className="sp-audio-label">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
                <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
                <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
              </svg>
              {t("screenPickerShareAudio")}
            </span>
            <input type="checkbox" role="switch" className="sp-switch"
              checked={screenShareAudio} onChange={event => setScreenShareAudio(event.target.checked)} />
          </label>
        </div>
      </div>
    </dialog>
  );
}

export default ScreenPicker;
