import type { FocusEvent, KeyboardEvent } from "react";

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

/**
 * `onFocus` for a row in the main window. A mouse click on a focusable `div`
 * leaves the focus on it, which would stop "just start typing" from reaching
 * the composer and let a Space push-to-talk key re-open the row. Focus stays
 * only when it came from the keyboard.
 */
export function dropPointerFocus(event: FocusEvent<HTMLElement>): void {
  if (event.target === event.currentTarget && !event.currentTarget.matches(":focus-visible")) event.currentTarget.blur();
}
