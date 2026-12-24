import type { DesktopAPI } from "./desktopApi";

/**
 * Returns the desktop shell's API, or undefined in a browser or mobile app.
 * Reads the global on every call: tests replace it between cases.
 */
export function getDesktopApi(): DesktopAPI | undefined {
  return typeof window === "undefined" ? undefined : window.electronAPI;
}
