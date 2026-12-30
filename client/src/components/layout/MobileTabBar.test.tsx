import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MobileTabBar from "./MobileTabBar";
import { useUIStore } from "../../stores/uiStore";
import { useMobileStore } from "../../stores/mobileStore";
import { useDMStore } from "../../stores/dmStore";
import { useNotificationStore } from "../../stores/notificationStore";
import { useSettingsStore } from "../../stores/settingsStore";

vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));

const serverInfo = { serverId: "s1", serverName: "Server", serverIconUrl: null };
let navigate: ReturnType<typeof vi.fn>;
let openSettings: ReturnType<typeof vi.fn>;

beforeEach(() => {
  navigate = vi.fn();
  openSettings = vi.fn();
  useUIStore.setState({ navigate, destination: { type: "friends", channelId: "friends", label: "friends" } } as never);
  useSettingsStore.setState({ openSettings } as never);
  useMobileStore.setState({ leftDrawerOpen: false, rightDrawerOpen: false });
  useDMStore.setState({ getTotalDMUnread: () => 0 } as never);
  useNotificationStore.setState({ unreadCount: 0 } as never);
});
afterEach(() => { document.documentElement.style.removeProperty("--mobile-tabbar-h"); });

describe("MobileTabBar", () => {
  it("shows the four draft tabs in order inside a navigation landmark", () => {
    render(<MobileTabBar />);
    const nav = screen.getByRole("navigation", { name: "navigation" });
    expect([...nav.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["servers", "messages", "shellNotifications", "profile"]);
  });

  it("wires every tab to an existing action", async () => {
    const user = userEvent.setup();
    render(<MobileTabBar />);
    await user.click(screen.getByRole("button", { name: "servers" }));
    expect(useMobileStore.getState().leftDrawerOpen).toBe(true);
    await user.click(screen.getByRole("button", { name: "servers" }));
    expect(useMobileStore.getState().leftDrawerOpen).toBe(false);
    await user.click(screen.getByRole("button", { name: "messages" }));
    expect(navigate).toHaveBeenCalledWith({ type: "inbox", channelId: "inbox", label: "shellInbox" });
    await user.click(screen.getByRole("button", { name: "shellNotifications" }));
    expect(navigate).toHaveBeenCalledWith({ type: "notifications", channelId: "notifications", label: "shellNotifications" });
    act(() => useMobileStore.getState().openLeftDrawer());
    await user.click(screen.getByRole("button", { name: "profile" }));
    expect(openSettings).toHaveBeenCalledWith("profile");
    expect(useMobileStore.getState().leftDrawerOpen).toBe(false);
  });

  it("derives the current tab from navigation state", () => {
    render(<MobileTabBar />);
    expect(screen.getByRole("button", { name: "messages" })).toHaveAttribute("aria-current", "page");
    act(() => useUIStore.setState({ destination: { type: "text", channelId: "c1", label: "general", serverInfo } }));
    expect(screen.getByRole("button", { name: "servers" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: "messages" })).not.toHaveAttribute("aria-current");
    act(() => useUIStore.setState({ destination: { type: "notifications", channelId: "notifications", label: "n" } }));
    expect(screen.getByRole("button", { name: "shellNotifications" })).toHaveAttribute("aria-current", "page");
    act(() => useMobileStore.getState().openLeftDrawer());
    expect(screen.getByRole("button", { name: "servers" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: "profile" })).not.toHaveAttribute("aria-current");
  });

  it("shows unread counts on Messages and Notifications, capped at 99+", () => {
    useDMStore.setState({ getTotalDMUnread: () => 3 } as never);
    useNotificationStore.setState({ unreadCount: 150 } as never);
    render(<MobileTabBar />);
    expect(screen.getByRole("button", { name: "messages · 3 shellUnread" })).toHaveTextContent("messages3");
    expect(screen.getByRole("button", { name: "shellNotifications · 99+ shellUnread" })).toHaveTextContent("99+");
  });

  it("publishes its height for the drawers and removes it on unmount", () => {
    const { unmount } = render(<MobileTabBar />);
    expect(document.documentElement.style.getPropertyValue("--mobile-tabbar-h")).toBe("72px");
    unmount();
    expect(document.documentElement.style.getPropertyValue("--mobile-tabbar-h")).toBe("");
  });

  it("hides while the on-screen keyboard is up", () => {
    const listeners: Record<string, () => void> = {};
    const vv = { height: 844, offsetTop: 0, addEventListener: (type: string, fn: () => void) => { listeners[type] = fn; }, removeEventListener: vi.fn() };
    vi.stubGlobal("visualViewport", vv);
    vi.stubGlobal("innerHeight", 844);
    try {
      render(<MobileTabBar />);
      expect(screen.getByRole("navigation")).toBeInTheDocument();
      vv.height = 500;
      act(() => listeners.resize());
      expect(screen.queryByRole("navigation")).toBeNull();
      expect(document.documentElement.style.getPropertyValue("--mobile-tabbar-h")).toBe("");
      vv.height = 800; // a URL-bar sized change is not the keyboard
      act(() => listeners.resize());
      expect(screen.getByRole("navigation")).toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
