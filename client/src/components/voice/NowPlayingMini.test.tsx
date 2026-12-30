import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MusicBotChannelState } from "../../types";

const api = vi.hoisted(() => ({ pauseMusic: vi.fn(), resumeMusic: vi.fn() }));
const errors = vi.hoisted(() => ({ show: vi.fn() }));
vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock("../../api/music", () => api);
vi.mock("../../api/musicProtocol", () => ({ captureMusicScope: () => ({ key: "k", current: () => true }) }));
vi.mock("../../utils/musicRequestError", () => ({ showMusicRequestError: errors.show }));

import NowPlayingMini from "./NowPlayingMini";
import { useVoiceStore } from "../../stores/voiceStore";
import { useServerStore } from "../../stores/serverStore";
import { useUIStore } from "../../stores/uiStore";

const track = { queue_item_id: "q1", video_id: "v1", title: "Lo-fi çalışma listesi", artist: "Bench", duration_seconds: 200, url: "u", requested_by_user_id: "u1", requested_by_name: "Deniz" };
function music(overrides: Partial<MusicBotChannelState> = {}): MusicBotChannelState {
  return { channel_id: "voice", server_id: "srv", is_active: true, is_paused: false, started_at: new Date().toISOString(), elapsed_seconds: 50,
    revision: 1, session_id: "s", repeat_mode: "off", current_track: track, queue: [], ...overrides } as MusicBotChannelState;
}
function setMusic(state: MusicBotChannelState | undefined) {
  useVoiceStore.setState({ musicBotStates: state ? { voice: state } : {}, musicBotUpdatedAt: { voice: Date.now() } } as never);
}

let openTab: ReturnType<typeof vi.fn>;
beforeEach(() => {
  api.pauseMusic.mockReset().mockResolvedValue({ success: true });
  api.resumeMusic.mockReset().mockResolvedValue({ success: true });
  errors.show.mockReset();
  openTab = vi.fn();
  useUIStore.setState({ openTab } as never);
  useServerStore.setState({ servers: [{ id: "srv", name: "Bench Server", icon_url: null }] } as never);
  useVoiceStore.setState({ currentVoiceChannelId: "voice", currentVoiceServerId: "srv" } as never);
  setMusic(music());
});

describe("NowPlayingMini", () => {
  it("shows the playing track with its progress", async () => {
    render(<NowPlayingMini />);
    expect(screen.getByRole("region", { name: "nowPlaying" })).toBeInTheDocument();
    expect(screen.getByText("Lo-fi çalışma listesi")).toBeInTheDocument();
    await act(async () => { await Promise.resolve(); });
    const bar = screen.getByRole("progressbar");
    expect(bar).toHaveAttribute("aria-valuemax", "200");
    expect(Number(bar.getAttribute("aria-valuenow"))).toBeGreaterThanOrEqual(50);
  });

  it("renders nothing without a call, without music, or for another server's state", () => {
    setMusic(undefined);
    const { container, rerender } = render(<NowPlayingMini />);
    expect(container).toBeEmptyDOMElement();
    setMusic(music({ is_active: false }));
    rerender(<NowPlayingMini />);
    expect(container).toBeEmptyDOMElement();
    setMusic(music({ server_id: "other" }));
    rerender(<NowPlayingMini />);
    expect(container).toBeEmptyDOMElement();
    setMusic(music());
    act(() => useVoiceStore.setState({ currentVoiceChannelId: null, currentVoiceServerId: null } as never));
    rerender(<NowPlayingMini />);
    expect(container).toBeEmptyDOMElement();
  });

  it("pauses a playing track and resumes a paused one through the music API", async () => {
    const user = userEvent.setup();
    render(<NowPlayingMini />);
    await user.click(screen.getByRole("button", { name: "pause" }));
    expect(api.pauseMusic).toHaveBeenCalledWith("srv", "voice");
    act(() => setMusic(music({ is_paused: true })));
    expect(screen.getByRole("region", { name: "paused" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "resume" }));
    expect(api.resumeMusic).toHaveBeenCalledWith("srv", "voice");
  });

  it("sends one request while a click is still pending", async () => {
    let finish: (value: unknown) => void = () => {};
    api.pauseMusic.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    const user = userEvent.setup();
    render(<NowPlayingMini />);
    const button = screen.getByRole("button", { name: "pause" });
    await user.click(button);
    expect(button).toBeDisabled();
    await user.click(button);
    expect(api.pauseMusic).toHaveBeenCalledOnce();
    await act(async () => { finish({ success: true }); });
    expect(button).not.toBeDisabled();
  });

  it("reports a failed control the way the full panel does", async () => {
    api.pauseMusic.mockResolvedValue({ success: false, error: "nope" });
    const user = userEvent.setup();
    render(<NowPlayingMini />);
    await user.click(screen.getByRole("button", { name: "pause" }));
    expect(errors.show).toHaveBeenCalledWith({ success: false, error: "nope" }, "control");
  });

  it("opens the voice room from the track title", async () => {
    const user = userEvent.setup();
    render(<NowPlayingMini />);
    await user.click(screen.getByRole("button", { name: /Lo-fi/ }));
    expect(openTab).toHaveBeenCalledWith("voice", "voice", "Lo-fi çalışma listesi", { serverId: "srv", serverName: "Bench Server", serverIconUrl: null });
  });

  it("as the phone strip, steps aside inside the voice room and returns elsewhere", () => {
    useUIStore.setState({ destination: { type: "voice", channelId: "voice", label: "Sohbet" } } as never);
    const { container, rerender } = render(<NowPlayingMini variant="strip" />);
    expect(container).toBeEmptyDOMElement();
    act(() => useUIStore.setState({ destination: { type: "text", channelId: "c1", label: "general" } } as never));
    rerender(<NowPlayingMini variant="strip" />);
    expect(container.querySelector(".now-playing-mini--strip")).not.toBeNull();
  });

  it("stays in the user panel inside the voice room", () => {
    useUIStore.setState({ destination: { type: "voice", channelId: "voice", label: "Sohbet" } } as never);
    render(<NowPlayingMini />);
    expect(screen.getByRole("region", { name: "nowPlaying" })).not.toHaveClass("now-playing-mini--strip");
  });
});
