/**
 * MobileAppLayout — Mobile layout orchestrator.
 *
 * Rendered when useIsMobile() is true. Hooks remain in AppLayout;
 * this component only manages mobile layout structure.
 *
 * Structure:
 * - MobileHeader (top bar: hamburger + channel name + members)
 * - MobileDrawer left (Sidebar) / right (MemberList)
 * - SplitPaneContainer (single panel, no split)
 *
 * Swipe: left-edge → sidebar drawer, right-edge → members drawer.
 */

import { useUIStore } from "../../stores/uiStore";
import { useMobileStore } from "../../stores/mobileStore";
import { useSwipeGesture } from "../../hooks/useSwipeGesture";
import { useMobileKeyboardOffset } from "../../hooks/useMobileKeyboardOffset";
import { getCapacitorPlatform } from "../../utils/constants";
import MobileHeader from "./MobileHeader";
import MobileDrawer from "./MobileDrawer";
import Sidebar from "./Sidebar";
import MemberList from "./MemberList";
import SplitPaneContainer from "./SplitPaneContainer";
import DestinationView from "./DestinationView";
import { UI_SHELL_V2 } from "../../utils/uiShell";
import { SHELL_REDESIGN } from "../../utils/uiRedesign";
import { lazy, Suspense } from "react";

// Redesign-only: the bottom tab bar stays out of the default bundle.
const MobileTabBar = SHELL_REDESIGN ? lazy(() => import("./MobileTabBar")) : null;
type MobileAppLayoutProps = {
  sidebarProps: {
    onJoinVoice: (channelId: string) => void;
    onToggleMute: () => void;
    onToggleDeafen: () => void;
    onToggleScreenShare: () => void;
    onDisconnect: () => void;
  };
  sendTyping: (channelId: string) => void;
  sendDMTyping: (dmChannelId: string) => void;
};

function MobileAppLayout({ sidebarProps, sendTyping, sendDMTyping }: MobileAppLayoutProps) {
  const layout = useUIStore((s) => s.layout);
  const hasMembers = useUIStore((s) => !UI_SHELL_V2 || !!s.destination.serverInfo);

  // Keep the message composer above the on-screen keyboard.
  useMobileKeyboardOffset();

  const leftDrawerOpen = useMobileStore((s) => s.leftDrawerOpen);
  const rightDrawerOpen = useMobileStore((s) => s.rightDrawerOpen);
  const openLeftDrawer = useMobileStore((s) => s.openLeftDrawer);
  const closeLeftDrawer = useMobileStore((s) => s.closeLeftDrawer);
  const openRightDrawer = useMobileStore((s) => s.openRightDrawer);
  const closeRightDrawer = useMobileStore((s) => s.closeRightDrawer);

  // Drawer close is handled explicitly by ChannelTree on manual channel click,
  // NOT by watching selectedChannelId — server switch auto-selects channels
  // and we don't want to close the drawer during server browsing.

  // Edge swipe → open drawers.
  // Android: disabled — system back gesture conflicts with left edge swipe.
  //   Users use hamburger/members buttons instead.
  // iOS: edge swipe works (no system back gesture conflict).
  //
  // The check covers BOTH Capacitor-Android AND Android Chrome (mobile
  // browser). Chrome on Android has the same back-gesture conflict at the
  // OS level even without our app being native — without the UA branch the
  // browser path was leaving swipe enabled and Android users were
  // accidentally opening the drawer while trying to navigate back.
  const isAndroid =
    getCapacitorPlatform() === "android" ||
    (typeof navigator !== "undefined" && /Android/.test(navigator.userAgent));
  const swipeHandlers = useSwipeGesture({
    onSwipeRight: isAndroid ? undefined : openLeftDrawer,
    onSwipeLeft: isAndroid || !hasMembers ? undefined : openRightDrawer,
    edgeWidth: 30,
    threshold: 30,
    velocityThreshold: 0.15,
  });

  return (
    <div className={`mqvi-app mobile${UI_SHELL_V2 ? " ui-shell-v2" : ""}`} {...swipeHandlers}>
      <MobileHeader />

      {/* Left drawer — Sidebar */}
      <MobileDrawer
        isOpen={leftDrawerOpen}
        onClose={closeLeftDrawer}
        side="left"
      >
        <Sidebar {...sidebarProps} />
      </MobileDrawer>

      {/* Right drawer — MemberList */}
      {hasMembers && <MobileDrawer
        isOpen={rightDrawerOpen}
        onClose={closeRightDrawer}
        side="right"
      >
        <MemberList />
      </MobileDrawer>}

      <div className="app-body">
        {/* <main> landmark — mirrors AppLayout.tsx desktop. */}
        <main className="main-area">
          {UI_SHELL_V2 ? <DestinationView sendTyping={sendTyping} sendDMTyping={sendDMTyping} onJoinVoice={sidebarProps.onJoinVoice} onDisconnect={sidebarProps.onDisconnect} voiceControls={{ onToggleMute: sidebarProps.onToggleMute, onToggleDeafen: sidebarProps.onToggleDeafen, onToggleScreenShare: sidebarProps.onToggleScreenShare, onDisconnect: sidebarProps.onDisconnect }} /> : <SplitPaneContainer node={layout} sendTyping={sendTyping} sendDMTyping={sendDMTyping} />}
        </main>
      </div>
      {MobileTabBar && <Suspense fallback={null}><MobileTabBar voice={{ onToggleMute: sidebarProps.onToggleMute, onDisconnect: sidebarProps.onDisconnect }} /></Suspense>}
    </div>
  );
}

export default MobileAppLayout;
