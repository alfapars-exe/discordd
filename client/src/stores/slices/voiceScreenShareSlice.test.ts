import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { useVoiceStore } from "../voiceStore";
import { SCREEN_SHARE_WATCH_GRACE_MS, resetPendingWatchRemovals } from "./voiceScreenShareSlice";

vi.mock("../../api/voice", () => ({ getVoiceToken: vi.fn() }));
vi.mock("../../api/client", () => ({ ensureFreshToken: vi.fn(), getAuthGeneration: () => 1 }));
vi.mock("../../utils/sounds", () => ({
  playJoinSound: vi.fn(),
  playLeaveSound: vi.fn(),
  playWatchStartSound: vi.fn(),
  playWatchStopSound: vi.fn(),
  prepareAudioContext: vi.fn(),
  releaseAudioContextWhenIdle: vi.fn(),
}));
vi.mock("../preferencesStore", () => ({
  usePreferencesStore: { getState: () => ({ set: vi.fn() }) },
}));
vi.mock("../serverStore", () => ({
  useServerStore: { getState: () => ({ activeServerId: "srv1" }) },
}));
vi.mock("../../i18n", () => ({ default: { t: (k: string) => k } }));
vi.mock("../toastStore", () => ({
  useToastStore: { getState: () => ({ addToast: vi.fn() }) },
}));

const streamer = {
  user_id: "streamer1",
  channel_id: "ch1",
  username: "alice",
  display_name: "Alice",
  avatar_url: "",
  is_muted: false,
  is_deafened: false,
  is_server_muted: false,
  is_server_deafened: false,
  is_streaming: true,
};

function setStreaming(isStreaming: boolean) {
  useVoiceStore.setState({ voiceStates: { ch1: [{ ...streamer, is_streaming: isStreaming }] } });
}

describe("deferWatchRemoval", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    resetPendingWatchRemovals();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: { ch1: [streamer] },
      watchingScreenShares: { streamer1: true },
      screenShareQualityGradeByPublisher: { streamer1: "good" },
      screenShareQualityHistoryByPublisher: {},
      _wsSend: null,
    });
  });

  afterEach(() => {
    resetPendingWatchRemovals();
    vi.useRealTimers();
  });

  it("keeps watching through a track republish while the streamer is still live", () => {
    useVoiceStore.getState().deferWatchRemoval("streamer1");
    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);

    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
    expect(useVoiceStore.getState().screenShareQualityGradeByPublisher.streamer1).toBe("good");
  });

  it("clears after the grace once the streamer is no longer streaming", () => {
    useVoiceStore.getState().deferWatchRemoval("streamer1");
    setStreaming(false);

    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS - 1);
    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);

    vi.advanceTimersByTime(1);
    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBeUndefined();
    expect(useVoiceStore.getState().screenShareQualityGradeByPublisher.streamer1).toBeUndefined();
  });

  it("clears after the grace once the streamer has left our channel", () => {
    useVoiceStore.getState().deferWatchRemoval("streamer1");
    useVoiceStore.setState({ voiceStates: { ch1: [] } });

    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBeUndefined();
  });

  it("does nothing for a streamer we are not watching", () => {
    useVoiceStore.setState({ watchingScreenShares: {} });
    useVoiceStore.getState().deferWatchRemoval("streamer1");
    setStreaming(false);
    useVoiceStore.setState({ watchingScreenShares: { streamer1: true } });

    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("a manual stop-then-rewatch cancels the pending removal", () => {
    useVoiceStore.getState().deferWatchRemoval("streamer1");
    useVoiceStore.getState().toggleWatchScreenShare("streamer1");
    useVoiceStore.getState().toggleWatchScreenShare("streamer1");
    setStreaming(false);

    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });
});
