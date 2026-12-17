import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock("../inbox/HeaderInboxButtons", () => ({ default: () => <button type="button">inbox-buttons</button> }));
vi.mock("../../utils/uiShell", () => ({ UI_SHELL_V2: true }));

async function renderHeader(redesign: boolean) {
  vi.resetModules();
  vi.doMock("../../utils/uiRedesign", async (importOriginal) => ({ ...(await importOriginal<typeof import("../../utils/uiRedesign")>()), SHELL_REDESIGN: redesign }));
  const { useUIStore } = await import("../../stores/uiStore");
  useUIStore.setState({ destination: { type: "text", channelId: "c1", label: "general", serverInfo: { serverId: "s1", serverName: "S", serverIconUrl: null } } } as never);
  const { default: MobileHeader } = await import("./MobileHeader");
  render(<MobileHeader />);
}

afterEach(() => { vi.doUnmock("../../utils/uiRedesign"); });

describe("MobileHeader with the bottom tab bar", () => {
  it("drops the menu, inbox and notification buttons the tab bar now carries", async () => {
    await renderHeader(true);
    expect(screen.queryByRole("button", { name: "openSidebar" })).toBeNull();
    expect(screen.queryByRole("button", { name: "inbox-buttons" })).toBeNull();
    expect(screen.getByRole("button", { name: "openMembers" })).toBeInTheDocument();
    expect(screen.getByText("general")).toBeInTheDocument();
  });

  it("keeps every header button without the redesign", async () => {
    await renderHeader(false);
    expect(screen.getByRole("button", { name: "openSidebar" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "inbox-buttons" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "openMembers" })).toBeInTheDocument();
  });
});
