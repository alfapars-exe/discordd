import { useSyncExternalStore } from "react";

/**
 * The element inside the Electron title bar where the redesigned shell puts
 * its search and navigation buttons. Null on the web and before the bar mounts;
 * the shell then draws its own top bar instead.
 */
let slot: HTMLElement | null = null;
const listeners = new Set<() => void>();

export function setTitleBarSlot(element: HTMLElement | null): void {
  if (slot === element) return;
  slot = element;
  listeners.forEach((listener) => listener());
}

export function useTitleBarSlot(): HTMLElement | null {
  return useSyncExternalStore(
    (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    () => slot,
    () => null,
  );
}
