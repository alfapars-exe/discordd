/**
 * MobileTabBar — bottom navigation for phones in the redesigned shell.
 *
 * Above the bar: a voice card while you are in a call elsewhere, and a now-playing
 * strip while music plays in that call.
 *
 * Four tabs, each wired to an action that already exists elsewhere:
 *   Servers       → the left drawer (server rail + channel list)
 *   Messages      → the full-page Inbox (every DM conversation)
 *   Notifications → the full-page Notifications view
 *   Profile       → Settings, opened on the Profile page
 *
 * The active tab is derived from navigation state, never stored. The bar
 * hides while the on-screen keyboard is up so it never sits between the
 * composer and the keyboard. While shown it publishes its height as
 * --mobile-tabbar-h so the drawers and the inbox sheet end above it.
 */

import { lazy, Suspense, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useUIStore } from "../../stores/uiStore";
import { useMobileStore } from "../../stores/mobileStore";
import { useDMStore } from "../../stores/dmStore";
import { useNotificationStore } from "../../stores/notificationStore";
import { useSettingsStore } from "../../stores/settingsStore";
import { ensureNamespaces } from "../../i18n";

// The now-playing strip loads with its translations only once the bar does.
const NowPlayingMini = lazy(async () => { await ensureNamespaces(["music"]); return import("../voice/NowPlayingMini"); });
const MobileVoiceCard = lazy(async () => { await ensureNamespaces(["voice"]); return import("./MobileVoiceCard"); });

export type MobileTabBarProps = {
  /** Voice handlers from the layout, shared with the user panel. Without them the voice card is not shown. */
  voice?: { onToggleMute: () => void; onDisconnect: () => void };
};

/** Visible height of the bar, not counting the bottom safe area. */
export const MOBILE_TABBAR_HEIGHT = 72;
/** Smaller viewport shrinks (URL bar, toolbars) are not the keyboard. */
const KEYBOARD_THRESHOLD = 80;

type TabKey = "servers" | "messages" | "notifications" | "profile";

function formatBadge(count: number): string {
  return count > 99 ? "99+" : String(count);
}

function useKeyboardOpen(): boolean {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const vv = typeof window !== "undefined" ? window.visualViewport : null;
    if (!vv) return;
    const update = () => setOpen(window.innerHeight - vv.height - vv.offsetTop > KEYBOARD_THRESHOLD);
    update();
    vv.addEventListener("resize", update);
    vv.addEventListener("scroll", update);
    return () => {
      vv.removeEventListener("resize", update);
      vv.removeEventListener("scroll", update);
    };
  }, []);
  return open;
}

export default function MobileTabBar({ voice }: MobileTabBarProps = {}) {
  const { t } = useTranslation("common");
  const destinationType = useUIStore((s) => s.destination.type);
  const inServer = useUIStore((s) => !!s.destination.serverInfo);
  const leftDrawerOpen = useMobileStore((s) => s.leftDrawerOpen);
  const dmUnread = useDMStore((s) => s.getTotalDMUnread());
  const notifUnread = useNotificationStore((s) => s.unreadCount);
  const keyboardOpen = useKeyboardOpen();

  useEffect(() => {
    const root = document.documentElement;
    if (keyboardOpen) root.style.removeProperty("--mobile-tabbar-h");
    else root.style.setProperty("--mobile-tabbar-h", `${MOBILE_TABBAR_HEIGHT}px`);
    return () => { root.style.removeProperty("--mobile-tabbar-h"); };
  }, [keyboardOpen]);

  if (keyboardOpen) return null;

  const active: TabKey | null = leftDrawerOpen || inServer ? "servers"
    : destinationType === "notifications" ? "notifications"
      : ["inbox", "dm", "friends", "p2p"].includes(destinationType) ? "messages"
        : null;

  function select(tab: TabKey) {
    const ui = useUIStore.getState();
    const mobile = useMobileStore.getState();
    switch (tab) {
      case "servers":
        if (mobile.leftDrawerOpen) mobile.closeLeftDrawer();
        else mobile.openLeftDrawer();
        break;
      case "messages":
        ui.navigate({ type: "inbox", channelId: "inbox", label: t("shellInbox") });
        break;
      case "notifications":
        ui.navigate({ type: "notifications", channelId: "notifications", label: t("shellNotifications") });
        break;
      case "profile":
        mobile.closeAllDrawers();
        useSettingsStore.getState().openSettings("profile");
        break;
    }
  }

  const tabs: Array<{ key: TabKey; label: string; badge: number }> = [
    { key: "servers", label: t("servers"), badge: 0 },
    { key: "messages", label: t("messages"), badge: dmUnread },
    { key: "notifications", label: t("shellNotifications"), badge: notifUnread },
    { key: "profile", label: t("profile", { ns: "settings" }), badge: 0 },
  ];

  return (<>
    {voice && <Suspense fallback={null}><MobileVoiceCard onToggleMute={voice.onToggleMute} onDisconnect={voice.onDisconnect} /></Suspense>}
    <Suspense fallback={null}><NowPlayingMini variant="strip" /></Suspense>
    <nav className="mobile-tabbar" aria-label={t("navigation")}>
      {tabs.map(({ key, label, badge }) => (
        <button
          key={key}
          type="button"
          className={`mobile-tabbar-tab${active === key ? " active" : ""}`}
          aria-current={active === key ? "page" : undefined}
          aria-label={badge > 0 ? `${label} · ${formatBadge(badge)} ${t("shellUnread")}` : undefined}
          aria-expanded={key === "servers" ? leftDrawerOpen : undefined}
          aria-controls={key === "servers" ? "mobile-drawer-left" : undefined}
          onClick={() => select(key)}
        >
          <span className="mobile-tabbar-indicator" aria-hidden="true" />
          <span className="mobile-tabbar-label">
            {label}
            {badge > 0 && <span className="mobile-tabbar-badge">{formatBadge(badge)}</span>}
          </span>
        </button>
      ))}
    </nav>
  </>);
}
