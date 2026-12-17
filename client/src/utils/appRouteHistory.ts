/** Bounded in-app route history for keyboard navigation; never delegates to browser/external history. */
let routes: string[] = [];
let cursor = -1;

export type AppRouteHistoryState = { canGoBack: boolean; canGoForward: boolean };
let snapshot: AppRouteHistoryState = { canGoBack: false, canGoForward: false };
const listeners = new Set<() => void>();

/** Re-derive the button state after any change; listeners fire only when it changes. */
function publish(): void {
  const canGoBack = cursor > 0;
  const canGoForward = cursor >= 0 && cursor < routes.length - 1;
  if (canGoBack === snapshot.canGoBack && canGoForward === snapshot.canGoForward) return;
  snapshot = { canGoBack, canGoForward };
  listeners.forEach((listener) => listener());
}

/** For useSyncExternalStore: whether back/forward have somewhere to go. */
export function getAppRouteHistoryState(): AppRouteHistoryState { return snapshot; }

export function subscribeAppRouteHistory(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function observeAppRoute(path: string): void {
  if (!path) return;
  if (routes[cursor] === path) return;
  if (routes[cursor + 1] === path) { cursor++; publish(); return; }
  if (routes[cursor - 1] === path) { cursor--; publish(); return; }
  routes = routes.slice(0, cursor + 1);
  routes.push(path);
  if (routes.length > 100) routes.shift();
  cursor = routes.length - 1;
  publish();
}

/** A redirect to the canonical address replaces the entry it came from. */
export function replaceAppRoute(path: string): void {
  if (!path) return;
  if (cursor < 0) { observeAppRoute(path); return; }
  routes[cursor] = path;
  // Collapse a neighbour that is now identical, so one step never lands on the same page.
  if (routes[cursor - 1] === path) { routes.splice(cursor, 1); cursor--; }
  else if (routes[cursor + 1] === path) routes.splice(cursor + 1, 1);
  publish();
}

export function stepAppRouteHistory(direction: -1 | 1): string | undefined {
  const next = cursor + direction;
  if (next < 0 || next >= routes.length) return undefined;
  cursor = next;
  publish();
  return routes[cursor];
}

export function resetAppRouteHistory(): void {
  routes = [];
  cursor = -1;
  publish();
}
