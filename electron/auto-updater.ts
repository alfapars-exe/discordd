import { startRuntimeUpdater } from "./runtime-updater";
/** Background update checks must never delay the main window or session restore. */
import { app, Notification } from "electron";
import { autoUpdater } from "electron-updater";
import path from "path";
import { getMainWindow, setUpdateDownloaded } from "./window";
import { setTrayUpdateReady } from "./tray";
import { requestUpdateInstallation } from "./update-installation";
import { appendDiagnostic } from "./diagnostic-log";

let prelaunchChecked = false;


/**
 * How often we re-poll GitHub Releases for a newer version while the app
 * is running.
 *
 * Audit 2026-05-27: bumped from 60s → 5min to stay within GitHub's anonymous
 * API budget (60 requests/hour per IP). At 60s a single client used the
 * whole budget; multiple clients on the same NAT (corp office, household)
 * silently hit rate-limit and missed critical security updates because the
 * `.catch(() => undefined)` in setupAutoUpdater swallowed the 429.
 *
 * At 5min:
 *   - 1 client = 12 req/hour (well under 60)
 *   - 5 clients on same NAT = 60 req/hour (exactly the budget — acceptable)
 *   - Update visibility delay: max ~5min after release publish
 *
 * Long-term: route release-check through our own backend (server-side cache
 * with 1h TTL → fans out to unlimited clients without burning GitHub quota).
 */
const RUNTIME_CHECK_MS = 5 * 60 * 1000;

/** Has the pre-launch splash already run an update check? Used to deduplicate. */
export function wasPrelaunchChecked(): boolean {
  return prelaunchChecked;
}

/**
 * Wire up event-driven update notifications while the app is running.
 *
 * autoDownload=true so the .exe streams in the background as soon as a
 * new release is detected; autoInstallOnAppQuit=true so the installer
 * fires automatically on next quit if the user never clicks "Restart now".
 * The renderer-side useUpdateChecker hook listens for the IPC events we
 * forward here and surfaces an UpdateBanner with a restart button.
 *
 * Errors (network down, GitHub rate-limit, transient release-feed parse
 * failures) are forwarded as `update-error` but the renderer treats them
 * as silent — no banner, just a console warning. We don't want the app to
 * pester the user every five minutes about a hiccup.
 */
export function setupAutoUpdater(): void {
  if (!app.isPackaged || prelaunchChecked) return;
  prelaunchChecked = true;
  let dispose: (() => void) | undefined;
  // While an update waits to be installed, every poll re-emits available and
  // downloaded from the SDK cache. Toast and log each version only once; the
  // renderer and tray still get every event so a reloaded window catches up.
  let loggedAvailable: string | null = null;
  let loggedDownloaded: string | null = null;
  let notifiedVersion: string | null = null;
  // Retained so garbage collection cannot drop the click handler.
  let readyNotification: Notification | null = null;
  try {
    autoUpdater.autoDownload = true;
    autoUpdater.autoInstallOnAppQuit = true;

    dispose = startRuntimeUpdater({
      updater: autoUpdater,
      available: info => {
        if (loggedAvailable !== info.version) {
          loggedAvailable = info.version;
          appendDiagnostic({ category: "updater", msg: "update_available", meta: { version: info.version } });
        }
        getMainWindow()?.webContents.send("update-available", info);
      },
      progress: progress => {
        getMainWindow()?.webContents.send("update-progress", progress);
      },
      downloaded: info => {
        getMainWindow()?.webContents.send("update-downloaded", info);
        setTrayUpdateReady(info.version);
        // Let the close button quit for installation instead of hiding to tray.
        setUpdateDownloaded();
        if (loggedDownloaded !== info.version) {
          loggedDownloaded = info.version;
          appendDiagnostic({ category: "updater", msg: "update_downloaded", meta: { version: info.version } });
        }
        if (notifiedVersion === info.version) return;
        try {
          const notification = new Notification({
            title: "HiChat! — Güncelleme Hazır",
            body: `v${info.version} indirildi. Yeniden başlatmak için tıklayın.`,
            icon: path.join(__dirname, "../icons/hlogo.png"),
          });
          notification.on("click", () => {
            requestUpdateInstallation(() => autoUpdater.quitAndInstall(true, true), autoUpdater);
          });
          notification.show();
          readyNotification?.removeAllListeners("click");
          readyNotification = notification;
          notifiedVersion = info.version;
        } catch (err) {
          // Renderer and tray still surface the ready update if the OS denies a toast.
          console.warn("[auto-updater] notification failed:", err);
        }
      },
      failed: err => {
        // Codes only: messages can carry local paths, including the OS user name.
        const { code } = err as NodeJS.ErrnoException;
        appendDiagnostic({ level: "warn", category: "updater", msg: "update_error", meta: { code: code ?? err.name } });
        getMainWindow()?.webContents.send("update-error", err.message);
      },
      startPolling: check => {
        const interval = setInterval(check, RUNTIME_CHECK_MS);
        return () => clearInterval(interval);
      },
    });
    app.once("will-quit", dispose);
  } catch (error) {
    prelaunchChecked = false;
    try { dispose?.(); } catch { /* Preserve the original setup failure. */ }
    throw error;
  }
}
