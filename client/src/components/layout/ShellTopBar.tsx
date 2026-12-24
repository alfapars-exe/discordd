import { useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { useUIStore, type TabType } from "../../stores/uiStore";
import { useTitleBarSlot } from "../../utils/titleBarSlot";
import { IconInbox } from "../shared/Icons";
import { IconButton } from "../../ui/IconButton";
import { getAppRouteHistoryState, subscribeAppRouteHistory } from "../../utils/appRouteHistory";

/**
 * Search and navigation for the redesigned shell. On Electron it sits inside
 * the window title bar (one bar, next to the window buttons); on the web it
 * is the shell's own top bar. Loaded only in redesign builds.
 */
export default function ShellTopBar() {
  const { t } = useTranslation("common");
  const slot = useTitleBarSlot();
  const current = useUIStore((s) => s.destination.type);
  const open = (type: TabType, label: string) => useUIStore.getState().navigate({ type, channelId: type, label });
  const history = useSyncExternalStore(subscribeAppRouteHistory, getAppRouteHistoryState);
  // Same events as the Alt+Left / Alt+Right shortcuts, so both share one history.
  const step = (direction: "back" | "forward") => window.dispatchEvent(new Event(`hichat:history-${direction}`));

  const content = (
    <div className="shell-topbar-content">
      <nav className="shell-topbar-history" aria-label={t("navigation")}>
        <IconButton
          label={t("shortcutHistoryBack")}
          title={t("shortcutHistoryBack")}
          disabled={!history.canGoBack}
          icon={<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"><path d="M15 18l-6-6 6-6" /></svg>}
          onClick={() => step("back")}
        />
        <IconButton
          label={t("shortcutHistoryForward")}
          title={t("shortcutHistoryForward")}
          disabled={!history.canGoForward}
          icon={<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"><path d="M9 18l6-6-6-6" /></svg>}
          onClick={() => step("forward")}
        />
      </nav>
      <button
        type="button"
        className="shell-topbar-search"
        aria-keyshortcuts="Control+K"
        onClick={() => useUIStore.getState().toggleQuickSwitcher()}
      >
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
          <circle cx="11" cy="11" r="7" /><path d="M20 20l-3.5-3.5" />
        </svg>
        <span className="shell-topbar-search-text">{t("quickSwitcherPlaceholder")}</span>
        <kbd aria-hidden="true">Ctrl K</kbd>
      </button>
      <div className="shell-topbar-actions">
        <IconButton
          label={t("shellInbox")}
          aria-current={current === "inbox" ? "page" : undefined}
          icon={<IconInbox width={18} height={18} />}
          onClick={() => open("inbox", t("shellInbox"))}
        />
        <IconButton
          label={t("shellSaved")}
          aria-current={current === "saved" ? "page" : undefined}
          icon={<svg width="18" height="18" fill="none" stroke="currentColor" viewBox="0 0 24 24" strokeWidth="1.8"><path d="M6 4h12v16l-6-4-6 4z" /></svg>}
          onClick={() => open("saved", t("shellSaved"))}
        />
      </div>
    </div>
  );

  return slot ? createPortal(content, slot) : <header className="shell-topbar">{content}</header>;
}
