/**
 * The few browser globals the shared client code uses. Imported before
 * everything else. `document` only says whether the app is in front; settings
 * the client writes to its styles are dropped, and nothing can be drawn.
 */
import './intl';
import { useSyncExternalStore } from 'react';
import { AccessibilityInfo, AppState, Platform } from 'react-native';
import Clipboard from '@react-native-clipboard/clipboard';
import { createMMKV } from 'react-native-mmkv';
import { install } from 'react-native-quick-crypto';
import { version } from '../../package.json';
import { downloadLink } from './files';

const web = globalThis as unknown as Record<string, unknown>;
web.__APP_VERSION__ = version;

/** Storage over anything that keeps strings. */
function storage(area: {
  get(key: string): string | undefined;
  set(key: string, value: string): void;
  delete(key: string): void;
  keys(): string[];
}): Storage {
  return {
    getItem: (key) => area.get(key) ?? null,
    setItem: (key, value) => area.set(key, String(value)),
    removeItem: (key) => area.delete(key),
    clear: () => area.keys().forEach((key) => area.delete(key)),
    key: (index) => area.keys()[index] ?? null,
    get length() {
      return area.keys().length;
    },
  };
}

const kept = createMMKV({ id: 'local-storage' });
web.localStorage = storage({
  get: (key) => kept.getString(key),
  set: (key, value) => kept.set(key, value),
  delete: (key) => void kept.remove(key),
  keys: () => kept.getAllKeys(),
});
const session = new Map<string, string>();
web.sessionStorage = storage({
  get: (key) => session.get(key),
  set: (key, value) => void session.set(key, value),
  delete: (key) => void session.delete(key),
  keys: () => [...session.keys()],
});

// crypto.subtle, getRandomValues and randomUUID.
install();

type Listener = ((event: Event) => void) | { handleEvent(event: Event): void };

/** addEventListener and its kin, which React Native has for neither object. */
function eventTarget() {
  const listeners = new Map<string, Map<Listener, boolean>>();
  return {
    addEventListener(type: string, listener: Listener, options?: boolean | { once?: boolean }) {
      const known = listeners.get(type) ?? new Map<Listener, boolean>();
      listeners.set(type, known);
      if (!known.has(listener)) {
        known.set(listener, typeof options === 'object' && !!options.once);
      }
    },
    removeEventListener(type: string, listener: Listener) {
      listeners.get(type)?.delete(listener);
    },
    dispatchEvent(event: Event) {
      for (const [listener, once] of [...(listeners.get(event.type) ?? [])]) {
        if (once) listeners.get(event.type)?.delete(listener);
        try {
          if (typeof listener === 'function') listener(event);
          else listener.handleEvent(event);
        } catch (error) {
          console.error(error);
        }
      }
      return true;
    },
  };
}

class PlainEvent {
  readonly type: string;
  constructor(type: string) {
    this.type = type;
  }
}
class PlainCustomEvent extends PlainEvent {
  readonly detail: unknown;
  constructor(type: string, init?: { detail?: unknown }) {
    super(type);
    this.detail = init?.detail ?? null;
  }
}
web.Event ??= PlainEvent;
web.CustomEvent ??= PlainCustomEvent;

// `window` is the global object: the client sends itself events through it.
Object.assign(web, eventTarget());

/** What the system's own settings answer to the media queries the client asks. */
const system = eventTarget();
const settings: Record<string, boolean> = {};
function setting(
  query: string,
  name: 'reduceMotionChanged' | 'highTextContrastChanged' | 'darkerSystemColorsChanged',
  read: () => Promise<boolean>,
) {
  const set = (on: boolean) => {
    if (on === !!settings[query]) return;
    settings[query] = on;
    system.dispatchEvent(new PlainEvent(query) as unknown as Event);
  };
  read().then(set, () => {});
  AccessibilityInfo.addEventListener(name, set);
}
setting('(prefers-reduced-motion: reduce)', 'reduceMotionChanged', () =>
  AccessibilityInfo.isReduceMotionEnabled(),
);
if (Platform.OS === 'ios') {
  setting('(prefers-contrast: more)', 'darkerSystemColorsChanged', () =>
    AccessibilityInfo.isDarkerSystemColorsEnabled(),
  );
} else {
  setting('(prefers-contrast: more)', 'highTextContrastChanged', () =>
    AccessibilityInfo.isHighTextContrastEnabled(),
  );
}
web.matchMedia = (query: string) => ({
  media: query,
  get matches() {
    return !!settings[query];
  },
  addEventListener: (_type: string, listener: Listener) => system.addEventListener(query, listener),
  removeEventListener: (_type: string, listener: Listener) =>
    system.removeEventListener(query, listener),
});

/** One of those settings, live. */
export function useSystemSetting(query: string): boolean {
  return useSyncExternalStore(
    (changed) => {
      system.addEventListener(query, changed);
      return () => system.removeEventListener(query, changed);
    },
    () => !!settings[query],
  );
}

const unstyled = {
  style: { setProperty() {}, removeProperty() {} },
  classList: { add() {}, remove() {}, toggle() {} },
};
const inFront = () => AppState.currentState !== 'background';
const page = {
  ...eventTarget(),
  documentElement: unstyled,
  body: { ...unstyled, appendChild() {} },
  createElement(tag: string) {
    if (tag !== 'a') throw new Error(`No <${tag}> on a phone`);
    return downloadLink();
  },
  activeElement: null,
  get hidden() {
    return !inFront();
  },
  get visibilityState() {
    return inFront() ? 'visible' : 'hidden';
  },
  hasFocus: inFront,
};
web.document = page;
AppState.addEventListener('change', () => {
  page.dispatchEvent(new PlainEvent('visibilitychange') as unknown as Event);
  window.dispatchEvent(new Event(inFront() ? 'focus' : 'blur'));
});

const navigator = web.navigator as Record<string, unknown>;
Object.defineProperties(navigator, {
  onLine: { value: true, configurable: true },
  userAgent: {
    value: `HiChat/${version} (${Platform.OS === 'ios' ? 'iPhone' : 'Android'} ${
      Platform.Version
    })`,
    configurable: true,
  },
  clipboard: {
    value: { writeText: async (text: string) => Clipboard.setString(text) },
    configurable: true,
  },
});
