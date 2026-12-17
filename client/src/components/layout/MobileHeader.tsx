/**
 * MobileHeader — Top bar for mobile layout (48px).
 *
 * Hamburger (sidebar drawer) + active channel/tab name + members toggle.
 * Hidden on desktop via CSS (display:none above 768px).
 */

import { useTranslation } from "react-i18next";
import { useUIStore } from "../../stores/uiStore";
import { useMobileStore } from "../../stores/mobileStore";
import { useChannelStore } from "../../stores/channelStore";
import HeaderInboxButtons from "../inbox/HeaderInboxButtons";
import { UI_SHELL_V2 } from "../../utils/uiShell";
import { SHELL_REDESIGN } from "../../utils/uiRedesign";

// In the redesign the bottom tab bar carries the drawer, inbox and
// notifications, so the header keeps only the title and the members toggle.
const TAB_BAR = SHELL_REDESIGN;

function MobileHeader() {
  const { t } = useTranslation("common");

  const panels = useUIStore((s) => s.panels);
  const activePanelId = useUIStore((s) => s.activePanelId);
  const destination = useUIStore((s) => s.destination);

  const leftDrawerOpen = useMobileStore((s) => s.leftDrawerOpen);
  const rightDrawerOpen = useMobileStore((s) => s.rightDrawerOpen);
  const openLeftDrawer = useMobileStore((s) => s.openLeftDrawer);
  const closeLeftDrawer = useMobileStore((s) => s.closeLeftDrawer);
  const openRightDrawer = useMobileStore((s) => s.openRightDrawer);
  const closeRightDrawer = useMobileStore((s) => s.closeRightDrawer);

  const panel = activePanelId ? panels[activePanelId] : null;
  const activeTab = UI_SHELL_V2 ? destination : panel?.tabs.find((tab) => tab.id === panel.activeTabId);
  // A channel opened from its address before the channel list arrived carries an empty label;
  // read the live name so the title fills in (and follows renames).
  const serverId = activeTab?.serverInfo?.serverId;
  const channelId = activeTab?.channelId;
  const liveName = useChannelStore((s) => serverId
    ? s.categoriesByServer[serverId]?.flatMap((group) => group.channels).find((channel) => channel.id === channelId)?.name
    : undefined);

  function getTabIcon(): string {
    if (!activeTab) return "#";
    switch (activeTab.type) {
      case "text": return "#";
      case "voice": return "\uD83D\uDD0A";
      case "screen": return "\uD83D\uDDA5";
      case "dm": return "@";
      case "friends": return "\uD83D\uDC65";
      case "p2p": return "\uD83D\uDCDE";
      case "inbox": return "\uD83D\uDCE5";
      case "notifications": return "\uD83D\uDD14";
      case "saved": return "\uD83D\uDD16";
      default: return "#";
    }
  }

  return (
    <div className="mobile-header">
      {!TAB_BAR && <button
        className="mobile-header-btn"
        onClick={leftDrawerOpen ? closeLeftDrawer : openLeftDrawer}
        title={t(leftDrawerOpen ? "closeSidebar" : "openSidebar")}
        aria-label={t(leftDrawerOpen ? "closeSidebar" : "openSidebar")}
        aria-expanded={leftDrawerOpen}
        aria-controls="mobile-drawer-left"
      >
        <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <line x1="3" y1="6" x2="21" y2="6" />
          <line x1="3" y1="12" x2="21" y2="12" />
          <line x1="3" y1="18" x2="21" y2="18" />
        </svg>
      </button>}

      <div className="mobile-header-title">
        <span className="mobile-header-hash">{getTabIcon()}</span>
        <span>{liveName || (activeTab?.label ?? t("channels"))}</span>
      </div>

      {/* Inbox + notifications — full-width sheet under the header */}
      {!TAB_BAR && <HeaderInboxButtons variant="mobile" />}

      {/* Members drawer toggle */}
      {(!UI_SHELL_V2 || destination.serverInfo) && <button
        className="mobile-header-btn"
        onClick={rightDrawerOpen ? closeRightDrawer : openRightDrawer}
        title={rightDrawerOpen ? t("closeMembers") : t("openMembers")}
        aria-label={rightDrawerOpen ? t("closeMembers") : t("openMembers")}
        aria-expanded={rightDrawerOpen}
        aria-controls="mobile-drawer-right"
      >
        <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
          <circle cx="9" cy="7" r="4" />
          <path d="M23 21v-2a4 4 0 0 0-3-3.87" />
          <path d="M16 3.13a4 4 0 0 1 0 7.75" />
        </svg>
      </button>}
    </div>
  );
}

export default MobileHeader;
