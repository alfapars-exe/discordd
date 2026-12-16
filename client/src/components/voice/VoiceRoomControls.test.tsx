import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { create } from "zustand";
import { changeLanguage, ensureNamespaces } from "../../i18n";
import VoiceRoomControls, { CONTROLS_IDLE_MS } from "./VoiceRoomControls";
import { useVoiceStore } from "../../stores/voiceStore";

const setCameraEnabled = vi.fn();
const setNoiseReduction = vi.fn();
vi.mock("../../stores/voiceStore", () => ({
  useVoiceStore: create(() => ({
    currentVoiceChannelId: "voice", _joinGeneration: 1, isMuted: false, isDeafened: false,
    muteBeforeDeafen: null, isStreaming: false, isCameraEnabled: false, noiseReduction: true,
    setCameraEnabled: (v: boolean) => setCameraEnabled(v), setNoiseReduction: (v: boolean) => setNoiseReduction(v),
  })),
}));

function renderBar() {
  const handlers = { onToggleMute: vi.fn(), onToggleDeafen: vi.fn(), onToggleScreenShare: vi.fn(), onDisconnect: vi.fn() };
  const view = render(<div data-testid="stage"><VoiceRoomControls {...handlers} /></div>);
  return { handlers, view };
}

beforeEach(async () => {
  await ensureNamespaces(["voice"]);
  await changeLanguage("en");
  useVoiceStore.setState({ isMuted: false, isDeafened: false, isStreaming: false, isCameraEnabled: false, noiseReduction: true });
  setCameraEnabled.mockClear();
  setNoiseReduction.mockClear();
});
afterEach(() => { vi.useRealTimers(); });

describe("VoiceRoomControls", () => {
  it("runs the dock's handlers and store actions", () => {
    const { handlers } = renderBar();
    expect(screen.getByRole("toolbar", { name: "Voice room controls" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Mute" }));
    fireEvent.click(screen.getByRole("button", { name: "Deafen" }));
    fireEvent.click(screen.getByRole("button", { name: "Share Screen" }));
    fireEvent.click(screen.getByRole("button", { name: "Turn camera on" }));
    fireEvent.click(screen.getByRole("switch", { name: "Noise Reduction" }));
    fireEvent.click(screen.getByRole("button", { name: "End Call" }));
    expect(handlers.onToggleMute).toHaveBeenCalledTimes(1);
    expect(handlers.onToggleDeafen).toHaveBeenCalledTimes(1);
    expect(handlers.onToggleScreenShare).toHaveBeenCalledTimes(1);
    expect(handlers.onDisconnect).toHaveBeenCalledTimes(1);
    expect(setCameraEnabled).toHaveBeenCalledWith(true);
    expect(setNoiseReduction).toHaveBeenCalledWith(false);
  });

  it("reflects the current voice state in labels and pressed states", () => {
    useVoiceStore.setState({ isMuted: true, isStreaming: true, isCameraEnabled: true });
    renderBar();
    expect(screen.getByRole("button", { name: "Unmute" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "Stop Sharing" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "Turn camera off" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("switch", { name: "Noise Reduction" })).toHaveAttribute("aria-checked", "true");
  });

  it("uses the dock's undeafen wording for the mic while deafened", () => {
    useVoiceStore.setState({ isMuted: true, isDeafened: true });
    renderBar();
    expect(screen.getByRole("button", { name: "Unmute microphone when you undeafen" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Undeafen" })).toHaveAttribute("aria-pressed", "true");
  });

  it("marks itself idle after 3 s and wakes on activity in the room", () => {
    vi.useFakeTimers();
    renderBar();
    const bar = screen.getByRole("toolbar");
    expect(bar).not.toHaveClass("is-idle");
    act(() => { vi.advanceTimersByTime(CONTROLS_IDLE_MS); });
    expect(bar).toHaveClass("is-idle");
    fireEvent.pointerMove(screen.getByTestId("stage"));
    expect(bar).not.toHaveClass("is-idle");
    act(() => { vi.advanceTimersByTime(CONTROLS_IDLE_MS - 1); });
    expect(bar).not.toHaveClass("is-idle");
    fireEvent.keyDown(screen.getByTestId("stage"), { key: "Tab" });
    act(() => { vi.advanceTimersByTime(CONTROLS_IDLE_MS - 1); });
    expect(bar).not.toHaveClass("is-idle");
    act(() => { vi.advanceTimersByTime(1); });
    expect(bar).toHaveClass("is-idle");
  });

  it("stops listening when unmounted", () => {
    vi.useFakeTimers();
    const { view } = renderBar();
    const stage = screen.getByTestId("stage");
    const remove = vi.spyOn(stage, "removeEventListener");
    view.unmount();
    expect(remove).toHaveBeenCalledWith("pointermove", expect.any(Function));
    expect(vi.getTimerCount()).toBe(0);
  });
});
