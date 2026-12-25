import type { DesktopAPI } from "./desktopApi";

declare global {
  interface Window {
    /** Set by the Tauri shell only; see ./tauri/adapter.ts. */
    readonly hichatDesktopShell?: "tauri";
  }
}

/**
 * Returns the desktop shell's API, or undefined in a browser or mobile app.
 * Reads the global on every call: tests replace it between cases.
 */
export function getDesktopApi(): DesktopAPI | undefined {
  return typeof window === "undefined" ? undefined : window.electronAPI;
}

/** True in the Tauri shell (crates/desktop), false in the Electron shell. */
export function isTauriShell(): boolean {
  return typeof window !== "undefined" && window.hichatDesktopShell === "tauri";
}
