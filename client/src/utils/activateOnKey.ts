import type { KeyboardEvent } from "react";

/**
 * Keyboard counterpart of `onClick` for an element that has to stay a `div`
 * or `span` because it contains block content or its own buttons. Pair it with
 * `role="button"` and `tabIndex={0}`.
 *
 * Keys pressed on a control inside the element (a row's delete button, a tile's
 * favourite star) belong to that control and are left alone.
 */
export function activateOnKey(event: KeyboardEvent<HTMLElement>, activate: () => void): void {
  if (event.target !== event.currentTarget) return;
  if (event.key !== "Enter" && event.key !== " ") return;
  // Space would otherwise scroll the list.
  event.preventDefault();
  // Holding the key must not open, send or toggle repeatedly.
  if (!event.repeat) activate();
}
