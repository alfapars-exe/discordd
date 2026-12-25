/**
 * The way from the last Electron release to the Tauri shell. Does nothing
 * unless the packaged package.json has `"desktopBridge": true`.
 * See implementation/desktop-move.md.
 */
import { app, BrowserWindow, ipcMain, safeStorage, session } from "electron";
import { autoUpdater, NsisUpdater } from "electron-updater";
import * as fs from "node:fs";
import path from "node:path";
import { loadCredentials } from "./credentials";
import { MOVE_FILE, MoveWriter, readMove, removeMove } from "./desktop-move-file";
import { setTrayUpdateReady } from "./tray";
import { replaceInstallation } from "./update-installation";
import { createMainWindow, getMainWindow, setQuitting } from "./window";

/** Below the release address of package.json; the Tauri releases are there. */
export const DESKTOP_FOLDER = "desktop/";
/** A file of the client build that runs no code, for a page of its origin. */
const STATIC_PAGE = "app://hichat/robots.txt";
const COOKIES = new Map([["hichat_refresh", "/api/auth"], ["hichat_media", "/api/uploads"]]);
/** Without a piece for this long, the export has failed. */
const STALLED_MS = 60_000;

export function isBridge(appPath = app.getAppPath()): boolean {
  try {
    return (JSON.parse(fs.readFileSync(path.join(appPath, "package.json"), "utf8")) as { desktopBridge?: unknown }).desktopBridge === true;
  } catch {
    return false;
  }
}

function readText(name: string): string | null {
  try {
    return fs.readFileSync(path.join(app.getPath("userData"), name), "utf8");
  } catch {
    return null;
  }
}

/** Electron writes Local State a moment after the first use of safeStorage. */
async function localStateKey(): Promise<string> {
  for (let attempt = 0; attempt < 40; attempt++) {
    try {
      const state = JSON.parse(readText("Local State") ?? "") as { os_crypt?: { encrypted_key?: unknown } };
      const key = state.os_crypt?.encrypted_key;
      if (typeof key === "string" && key) return key;
    } catch { /* Not there yet, or being written. */ }
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  throw new Error("move_no_local_key");
}

async function nativePiece(): Promise<string> {
  const cookies = await session.defaultSession.cookies.get({});
  const login = loadCredentials();
  return JSON.stringify({
    k: "native",
    settings: readText("app-settings.json"),
    games: readText("registered-games.json"),
    overlay: readText("overlay-layout-v2.json"),
    // Older records have no origin; Electron asks for them once more, too.
    credentials: login?.origin ? login : null,
    cookies: cookies
      .filter(cookie => cookie.domain && COOKIES.get(cookie.name) === cookie.path)
      .map(cookie => ({
        host: cookie.domain, name: cookie.name, value: cookie.value, path: cookie.path,
        expires: cookie.expirationDate === undefined ? null : Math.floor(cookie.expirationDate), secure: cookie.secure === true,
      })),
    openAtLogin: app.getLoginItemSettings().openAtLogin,
  });
}

/** Closes every window and writes the profile's data to the move file. */
export async function exportProfile(target = path.join(app.getPath("userData"), MOVE_FILE)): Promise<void> {
  removeMove(target);
  if (!safeStorage.isEncryptionAvailable()) throw new Error("move_no_encryption");
  const seal = safeStorage;
  seal.encryptString("-");
  const writer = new MoveWriter(target, seal, await localStateKey(), app.getVersion());
  // Before the others go: without any window the app would quit.
  const reader = new BrowserWindow({
    show: false, skipTaskbar: true, focusable: false,
    webPreferences: { preload: path.join(__dirname, "desktop-move-preload.js"), contextIsolation: true, nodeIntegration: false, sandbox: true, backgroundThrottling: false },
  });
  try {
    for (const window of BrowserWindow.getAllWindows()) if (window !== reader) window.destroy();
    writer.add(await nativePiece());
    await new Promise<void>((resolve, reject) => {
      let timer: ReturnType<typeof setTimeout>;
      const alive = () => {
        clearTimeout(timer);
        timer = setTimeout(() => reject(new Error("move_stalled")), STALLED_MS);
      };
      alive();
      const own = (event: Electron.IpcMainInvokeEvent) => {
        if (event.sender !== reader.webContents) throw new Error("move_foreign_sender");
      };
      ipcMain.handle("desktop-move-piece", (event, piece: string) => { own(event); alive(); writer.add(piece); });
      ipcMain.handle("desktop-move-done", (event, failure: string | null) => {
        own(event);
        clearTimeout(timer);
        if (failure) reject(new Error(failure)); else resolve();
      });
      reader.webContents.once("render-process-gone", () => reject(new Error("move_reader_gone")));
      reader.loadURL(STATIC_PAGE).catch(() => reject(new Error("move_page_failed")));
    });
    writer.finish();
    readMove(target, seal);
  } catch (error) {
    writer.abort();
    throw error;
  } finally {
    ipcMain.removeHandler("desktop-move-piece");
    ipcMain.removeHandler("desktop-move-done");
    // The caller quits or opens the main window; see above for the order.
    readers.add(reader);
  }
}

const readers = new Set<BrowserWindow>();
function closeReaders(): void {
  for (const reader of readers) if (!reader.isDestroyed()) reader.destroy();
  readers.clear();
}

type Installer = Pick<NsisUpdater, "quitAndInstall" | "once" | "removeListener">;

let moving = false;

/** Exports, then installs. On any failure the person has HiChat back. */
export async function moveAndInstall(updater: Installer, exporting: () => Promise<void> = exportProfile): Promise<boolean> {
  if (moving) return false;
  moving = true;
  const back = (error: unknown) => {
    moving = false;
    const reason = error instanceof Error && error.message.startsWith("move_") ? error.message : "move_failed";
    console.warn(`[desktop-bridge] not installed: ${reason}`);
    removeMove(path.join(app.getPath("userData"), MOVE_FILE));
    setQuitting(false);
    const window = createMainWindow();
    closeReaders();
    window.webContents.once("did-finish-load", () => window.webContents.send("update-error", reason));
  };
  try {
    await exporting();
  } catch (error) {
    back(error);
    return false;
  }
  // electron-updater reports an installer that did not start as an event.
  updater.once("error", back);
  setQuitting(true);
  updater.quitAndInstall(true, true);
  return true;
}

export function setupDesktopBridge(): void {
  if (!app.isPackaged || process.platform !== "win32" || !isBridge()) return;
  // Left from an attempt that did not end in the new shell. The keys have
  // been used since, so it must never be imported.
  removeMove(path.join(app.getPath("userData"), MOVE_FILE));
  const config = fs.readFileSync(path.join(process.resourcesPath, "app-update.yml"), "utf8");
  const base = /^url:\s*['"]?([^'"\s]+)/m.exec(config)?.[1];
  if (!base) return;
  const updater = new NsisUpdater({ provider: "generic", url: new URL(DESKTOP_FOLDER, base.endsWith("/") ? base : `${base}/`).toString() });
  updater.autoDownload = true;
  // Never without the export.
  updater.autoInstallOnAppQuit = false;
  const page = (channel: string, value: unknown) => getMainWindow()?.webContents.send(channel, value);
  updater.on("update-available", info => page("update-available", info));
  updater.on("download-progress", progress => page("update-progress", progress));
  updater.on("error", () => console.warn("[desktop-bridge] update check failed"));
  let ready = false;
  updater.on("update-downloaded", info => {
    ready = true;
    replaceInstallation(() => { void moveAndInstall(updater); });
    page("update-downloaded", info);
    setTrayUpdateReady(info.version);
  });
  // The ordinary address first: a newer bridge comes before the new shell.
  autoUpdater.on("update-not-available", () => { if (!ready) void updater.checkForUpdates().catch(() => undefined); });
  autoUpdater.on("update-downloaded", () => replaceInstallation(null));
}
