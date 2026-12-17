import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));

import MobileVoiceCard from "./MobileVoiceCard";
import { useVoiceStore } from "../../stores/voiceStore";
import { useChannelStore } from "../../stores/channelStore";
import { useServerStore } from "../../stores/serverStore";
import { useUIStore } from "../../stores/uiStore";

const handlers = () => ({ onToggleMute: vi.fn(), onDisconnect: vi.fn() });

describe("MobileVoiceCard", () => {
  beforeEach(() => {
    useVoiceStore.setState({ currentVoiceChannelId: "v1", currentVoiceServerId: "s1", isMuted: false } as never);
    useChannelStore.setState({ categoriesByServer: { s1: [{ category: { id: "k", name: "K", position: 0 }, channels: [{ id: "v1", name: "Sohbet odası", type: "voice" }] }] } } as never);
    useServerStore.setState({ servers: [{ id: "s1", name: "Bench", icon_url: null }] } as never);
    useUIStore.setState({ destination: { type: "text", channelId: "c1", label: "general" } } as never);
  });

  it("names the room and wires mute and leave to the shared handlers", async () => {
    const user = userEvent.setup();
    const h = handlers();
    render(<MobileVoiceCard {...h} />);
    expect(screen.getByRole("region", { name: "voiceConnected" })).toHaveTextContent("Sohbet odası");
    await user.click(screen.getByRole("button", { name: "mute" }));
    expect(h.onToggleMute).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("button", { name: "disconnect" }));
    expect(h.onDisconnect).toHaveBeenCalledTimes(1);
  });

  it("shows the muted state", () => {
    useVoiceStore.setState({ isMuted: true } as never);
    render(<MobileVoiceCard {...handlers()} />);
    expect(screen.getByRole("button", { name: "unmute" })).toHaveAttribute("aria-pressed", "true");
  });

  it("opens the room from the room name and then steps aside", async () => {
    const user = userEvent.setup();
    const { container } = render(<MobileVoiceCard {...handlers()} />);
    await user.click(screen.getByRole("button", { name: /Sohbet odası/ }));
    expect(useUIStore.getState().destination).toMatchObject({ type: "voice", channelId: "v1" });
    expect(container).toBeEmptyDOMElement();
  });

  it("is hidden when not in a call", () => {
    act(() => useVoiceStore.setState({ currentVoiceChannelId: null, currentVoiceServerId: null } as never));
    const { container } = render(<MobileVoiceCard {...handlers()} />);
    expect(container).toBeEmptyDOMElement();
  });
});
