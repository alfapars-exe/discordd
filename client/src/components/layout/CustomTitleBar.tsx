/**
 * CustomTitleBar — Electron frameless window controls.
 *
 * Provides minimize, maximize/restore, close buttons when frame:false.
 * Draggable via -webkit-app-region: drag on the bar itself.
 * Close button sends to tray (isQuitting=false → window hides).
 * Shows "Update" button when a new version is downloaded and ready.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ownSubscriptions } from "../../utils/ownSubscriptions";
import { SHELL_REDESIGN } from "../../utils/uiRedesign";
import { setTitleBarSlot } from "../../utils/titleBarSlot";
import { getDesktopApi, tellDesktop } from "../../platform/desktop";

function CustomTitleBar() {
  const { t } = useTranslation("settings");
  const [isMaximized, setIsMaximized] = useState(false);
  const [updateReady, setUpdateReady] = useState(false);

  useEffect(() => {
    const api = getDesktopApi();
    if (!api) return;

    return ownSubscriptions([
      () => api.onMaximizedChange((val) => setIsMaximized(val)),
      () => api.onUpdateDownloaded(() => setUpdateReady(true)),
    ]);
  }, []);

  function handleMinimize() {
    tellDesktop((api) => api.minimizeWindow());
  }

  function handleMaximize() {
    tellDesktop((api) => api.maximizeWindow());
  }

  function handleClose() {
    tellDesktop((api) => api.closeWindow());
  }

  function handleUpdate() {
    void getDesktopApi()?.installUpdate().catch(() => {
      console.warn("[updater] Install request failed");
    });
  }

  return (
    <div className="custom-titlebar">
      {/* Redesigned shell portals its search and navigation into this slot;
          the slot's empty space still drags the window. */}
      {SHELL_REDESIGN
        ? <div className="titlebar-drag-region titlebar-slot" ref={setTitleBarSlot} />
        : <div className="titlebar-drag-region" />}

      {updateReady && (
        <button className="titlebar-update-btn" onClick={handleUpdate}>
          {t("updateRestart")}
        </button>
      )}

      <div className="titlebar-controls">
        <button className="titlebar-btn" onClick={handleMinimize} aria-label={t("windowMinimize")}>
          <svg width="10" height="1" viewBox="0 0 10 1" aria-hidden="true">
            <rect width="10" height="1" fill="currentColor" />
          </svg>
        </button>

        <button className="titlebar-btn" onClick={handleMaximize} aria-label={isMaximized ? t("windowRestore") : t("windowMaximize")}>
          {isMaximized ? (
            // Restore icon (overlapping squares)
            <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
              <path
                fill="none"
                stroke="currentColor"
                strokeWidth="1"
                d="M3 1h6v6h-1M1 3h6v6H1z"
              />
            </svg>
          ) : (
            <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
              <rect
                x="0.5"
                y="0.5"
                width="9"
                height="9"
                fill="none"
                stroke="currentColor"
                strokeWidth="1"
              />
            </svg>
          )}
        </button>

        {/* Close → sends to tray */}
        <button className="titlebar-btn close" onClick={handleClose} aria-label={t("windowClose")}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path
              stroke="currentColor"
              strokeWidth="1.2"
              d="M1 1l8 8M9 1l-8 8"
            />
          </svg>
        </button>
      </div>
    </div>
  );
}

export default CustomTitleBar;
