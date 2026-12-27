/**
 * Application-wide constants.
 * No hardcoded values elsewhere — every constant goes here.
 */

import { Capacitor } from "@capacitor/core";
import { getDesktopApi } from "../platform/desktop";

// Single-server deployment: keep the TAYFA server as the only selectable
// server until multi-server creation is intentionally enabled again.
export const ALLOW_SERVER_CREATION = false;

// ─── Platform Detection ───

/** Detects if the app is running inside a desktop shell, whichever one it is. */
export function isDesktopShell(): boolean {
  return !!getDesktopApi();
}

/**
 * Detects the Electron shell itself. Only for behaviour tied to Electron, such
 * as its app:// API proxy or the client names reported to the server; anything
 * a desktop shell provides through DesktopAPI belongs under isDesktopShell().
 * Electron is the only desktop shell today, so both return the same value.
 */
export function isElectron(): boolean {
  return isDesktopShell();
}

/**
 * Detects if the app is running inside a Capacitor native shell (iOS/Android).
 * Capacitor injects a bridge object at runtime.
 */
export function isCapacitor(): boolean {
  return Capacitor.isNativePlatform();
}

/**
 * Returns the Capacitor platform: "ios", "android", or "web".
 */
export function getCapacitorPlatform(): string {
  return Capacitor.getPlatform();
}

/**
 * Detects if the app is running in any native shell (desktop or Capacitor).
 * These environments need absolute server URLs (no Vite proxy).
 */
export function isNativeApp(): boolean {
  return isDesktopShell() || isCapacitor();
}

/**
 * True when the page itself was served from the packaged app:// scheme
 * (the production Electron shell). The Vite-dev Electron shell loads from
 * http://localhost:3030 and returns false. apiClient uses this to decide
 * whether the same-origin main-process API proxy is available — the proxy
 * URL (app://hichat/api/...) only resolves when the page origin is app://.
 */
export function isAppProtocolPage(): boolean {
  return typeof window !== "undefined" && window.location.protocol === "app:";
}

/**
 * Detects a *mobile browser* — Android Chrome, iOS Safari, Samsung Internet, etc.
 * Specifically: NOT a desktop shell, NOT Capacitor, but a phone-class touch device.
 * Used by useScreenShareToggle to clamp resolution constraints (no 1440p on a
 * pixel-limited phone) and by layout code to differentiate from desktop browsers
 * where the existing flow already worked.
 *
 * UA-based instead of viewport-based: a desktop browser in a narrow window
 * should still get the desktop screen-share constraints. Conversely, a tablet
 * stylus or a Windows touchscreen at 1080p doesn't need the mobile clamp.
 */
export function isMobileBrowser(): boolean {
  if (isDesktopShell() || isCapacitor()) return false;
  if (typeof navigator === "undefined") return false;
  return /Android|iPhone|iPad|iPod|Mobile/.test(navigator.userAgent);
}

/**
 * Feature-detects browser screen capture. iOS Safari returns false (W3C
 * doesn't expose getDisplayMedia there); Android Chrome returns true on
 * Android 11+. Lets the UI surface a "not supported" toast instead of
 * silently failing.
 */
export function canBrowserScreenShare(): boolean {
  return (
    typeof navigator !== "undefined" &&
    "mediaDevices" in navigator &&
    typeof navigator.mediaDevices.getDisplayMedia === "function"
  );
}

// ─── Server URL Resolution ───

/**
 * Canonical HiChat! production backend (Hugging Face Space).
 * Single source of truth — ConnectionsSettings reads this too, so we
 * can never drift between "what resolveServerUrl falls back to" and
 * "what the Settings → Connections list shows as the Default row."
 */
export const DEFAULT_SERVER_URL = "https://infinayazilim-discord.hf.space";

/**
 * Resolves the server base URL based on runtime environment.
 *
 * Web mode: "" (same-origin, relative paths work via Vite proxy or nginx).
 * Native mode (Electron/Capacitor): absolute URL needed — no proxy available.
 *
 * Resolution order:
 * 1. localStorage("mqvi_server_url")  ← runtime override; key kept stable for
 *    backwards compatibility, value can be any host
 * 2. VITE_SERVER_URL env var          ← build-time override
 * 3. DEFAULT_SERVER_URL               ← HiChat! production deployment
 * 4. "" (web mode)
 */
function resolveServerUrl(): string {
  if (!isNativeApp()) return "";

  const stored = localStorage.getItem("mqvi_server_url");
  if (stored) return stored.replace(/\/$/, "");

  const envUrl = import.meta.env.VITE_SERVER_URL;
  if (envUrl) return (envUrl as string).replace(/\/$/, "");

  return DEFAULT_SERVER_URL;
}

/** Absolute in native mode (Electron/Capacitor), empty in web mode */
export const SERVER_URL = resolveServerUrl();

export const API_BASE_URL = `${SERVER_URL}/api`;

/**
 * Generates a public invite URL for sharing outside the app.
 * Result: "https://infinayazilim-discord.hf.space/invite/{code}" (or web origin)
 */
export function getInviteUrl(code: string): string {
  const base = SERVER_URL || window.location.origin;
  return `${base}/invite/${code}`;
}

export const WS_URL = SERVER_URL
  ? `${SERVER_URL.replace(/^http/, "ws")}/ws`
  : `${window.location.protocol === "https:" ? "wss:" : "ws:"}//${window.location.host}/ws`;

/**
 * Resolves relative asset paths to absolute URLs.
 * In Electron mode, prepends SERVER_URL for file:// context.
 */
export function resolveAssetUrl(path: string): string {
  if (!path) return path;
  if (path.startsWith("http") || path.startsWith("data:") || path.startsWith("blob:")) return path;
  return `${SERVER_URL}${path}`;
}

/**
 * Safe reference to Vite public directory assets.
 * In Electron, base is "./" (relative, works with file://).
 * In web, base is "/" (absolute).
 */
export function publicAsset(filename: string): string {
  return `${import.meta.env.BASE_URL}${filename}`;
}

/**
 * Clipboard copy — Electron and web compatible.
 *
 * Priority: Electron native clipboard > navigator.clipboard > execCommand fallback.
 * In Electron file:// context, navigator.clipboard doesn't work.
 */
export async function copyToClipboard(text: string): Promise<void> {
  const api = getDesktopApi();
  if (api?.writeClipboard) {
    await api.writeClipboard(text);
    return;
  }

  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // No secure context — fall through to execCommand
    }
  }

  // execCommand fallback for file:// and older browsers
  const focused = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const selected = focused instanceof HTMLTextAreaElement || focused instanceof HTMLInputElement
    ? { start: focused.selectionStart, end: focused.selectionEnd, direction: focused.selectionDirection } : null;
  const selection = window.getSelection();
  const ranges = selection ? Array.from({ length: selection.rangeCount }, (_, index) => selection.getRangeAt(index).cloneRange()) : [];
  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.style.position = "fixed";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);
  try {
    textarea.select();
    if (typeof document.execCommand !== "function" || !document.execCommand("copy")) throw new Error("Clipboard copy unavailable");
  } finally {
    textarea.remove();
    if (focused?.isConnected) focused.focus({ preventScroll: true });
    if (selected && (focused instanceof HTMLTextAreaElement || focused instanceof HTMLInputElement)) {
      try { focused.setSelectionRange(selected.start, selected.end, selected.direction ?? undefined); } catch { /* Non-text inputs do not support selection. */ }
    } else if (selection) {
      selection.removeAllRanges();
      for (const range of ranges) if (range.commonAncestorContainer.isConnected) selection.addRange(range);
    }
  }
}

// ─── Screen Share Identity ───

/**
 * Suffix appended to user IDs for iOS native screen share participants.
 * These participants connect via LiveKit Swift SDK (separate from the JS SDK connection)
 * and only publish screen share tracks.
 */
export const SCREEN_SHARE_IDENTITY_SUFFIX = "_ss";

/**
 * Resolves the real user ID from a LiveKit participant identity.
 * Strips the "_ss" suffix from iOS native screen share sub-participants.
 */
export function resolveUserId(identity: string): string {
  if (identity.endsWith(SCREEN_SHARE_IDENTITY_SUFFIX)) {
    return identity.slice(0, -SCREEN_SHARE_IDENTITY_SUFFIX.length);
  }
  return identity;
}

/**
 * Returns true if the identity belongs to a screen share sub-participant (iOS native).
 */
export function isScreenShareIdentity(identity: string): boolean {
  return identity.endsWith(SCREEN_SHARE_IDENTITY_SUFFIX);
}

/** WebSocket heartbeat interval (ms) */
export const WS_HEARTBEAT_INTERVAL = 30_000;

/** WebSocket heartbeat miss threshold — disconnect after this many missed heartbeats */
export const WS_HEARTBEAT_MAX_MISS = 3;

/** Default message count (pagination) */
export const DEFAULT_MESSAGE_LIMIT = 50;

/** Max message length (characters) — synced with backend models.MaxMessageLength */
export const MAX_MESSAGE_LENGTH = 999;

/**
 * Max file upload size (bytes) — 25MB.
 *
 * The only client-side upload gate: every file TYPE is accepted (the server
 * serves non-displayable types as forced downloads, so nothing hostile can
 * execute inline — see the upload download handler's hardening).
 */
export const MAX_FILE_SIZE = 25 * 1024 * 1024;

/**
 * Max attachments per message — server: LimitedParseMultipartFormN n=10
 * (handlers/message.go, handlers/dm.go). Exceeding this on the server
 * 400s the whole send, so the client truncates to the first 10 up front
 * instead of surfacing an opaque "bad request" for a file-count reason.
 */
export const MAX_FILES = 10;

/** Idle detection — timeout in ms. User becomes "idle" after 5 minutes of inactivity. */
export const IDLE_TIMEOUT = 5 * 60 * 1000;

/** Idle detection — DOM events that count as user activity. */
export const ACTIVITY_EVENTS = ["mousemove", "keydown", "mousedown", "scroll", "touchstart"] as const;

/**
 * Permission bit flags — must match backend values.
 * Combined with bitwise OR (|), checked with AND (&).
 */
export const Permission = {
  MANAGE_CHANNELS: 1 << 0,   // 1
  MANAGE_ROLES: 1 << 1,      // 2
  KICK_MEMBERS: 1 << 2,      // 4
  BAN_MEMBERS: 1 << 3,       // 8
  MANAGE_MESSAGES: 1 << 4,   // 16
  SEND_MESSAGES: 1 << 5,     // 32
  CONNECT_VOICE: 1 << 6,     // 64
  SPEAK: 1 << 7,             // 128
  STREAM: 1 << 8,            // 256
  ADMIN: 1 << 9,             // 512
} as const;
