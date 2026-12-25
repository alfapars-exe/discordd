import { useSyncExternalStore } from "react";

const focused = () => !document.hidden && document.hasFocus();

function subscribe(changed: () => void): () => void {
  window.addEventListener("focus", changed);
  window.addEventListener("blur", changed);
  document.addEventListener("visibilitychange", changed);
  return () => {
    window.removeEventListener("focus", changed);
    window.removeEventListener("blur", changed);
    document.removeEventListener("visibilitychange", changed);
  };
}

/** Whether the page is in front of its reader. */
export const useWindowFocused = () => useSyncExternalStore(subscribe, focused);
