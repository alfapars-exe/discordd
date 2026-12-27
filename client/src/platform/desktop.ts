import type { DesktopAPI } from "./desktopApi";

/**
 * Returns the desktop shell's API, or undefined in a browser or mobile app.
 * Reads the global on every call: tests replace it between cases.
 */
export function getDesktopApi(): DesktopAPI | undefined {
  return typeof window === "undefined" ? undefined : window.electronAPI;
}

/**
 * Asks the shell for something nobody waits for, such as flashing the taskbar.
 * A refusal is a warning in the console, not an unhandled rejection.
 */
export function tellDesktop(action: (api: DesktopAPI) => Promise<unknown> | undefined): void {
  const api = getDesktopApi();
  if (!api) return;
  Promise.resolve(action(api)).catch((error: unknown) => {
    console.warn("[desktop] The shell refused a request", error);
  });
}
