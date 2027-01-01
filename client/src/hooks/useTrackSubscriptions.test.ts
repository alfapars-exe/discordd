import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { EventEmitter } from "node:events";
import { renderHook } from "@testing-library/react";
import { RoomEvent, Track, type Room } from "livekit-client";
import { useVoiceStore } from "../stores/voiceStore";
import { SCREEN_SHARE_WATCH_GRACE_MS, resetPendingWatchRemovals } from "../stores/slices/voiceScreenShareSlice";
import { useTrackSubscriptions } from "./useTrackSubscriptions";

vi.mock("../api/clientLog", () => ({ logToServer: vi.fn() }));
vi.mock("../api/voice", () => ({ getVoiceToken: vi.fn() }));
vi.mock("../api/client", () => ({ ensureFreshToken: vi.fn(), getAuthGeneration: () => 1 }));
vi.mock("../utils/sounds", () => ({
  playJoinSound: vi.fn(),
  playLeaveSound: vi.fn(),
  playWatchStartSound: vi.fn(),
  playWatchStopSound: vi.fn(),
  prepareAudioContext: vi.fn(),
  releaseAudioContextWhenIdle: vi.fn(),
}));
vi.mock("../stores/preferencesStore", () => ({
  usePreferencesStore: { getState: () => ({ set: vi.fn() }) },
}));
vi.mock("../stores/serverStore", () => ({
  useServerStore: { getState: () => ({ activeServerId: "srv1" }) },
}));
vi.mock("../i18n", () => ({ default: { t: (k: string) => k } }));
vi.mock("../stores/toastStore", () => ({
  useToastStore: { getState: () => ({ addToast: vi.fn() }) },
}));

const streamerState = {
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

function screenPublication(trackSid: string) {
  return { source: Track.Source.ScreenShare, trackSid, setSubscribed: vi.fn() };
}

function setup() {
  const participant = { identity: "streamer1", trackPublications: new Map() };
  const room = Object.assign(new EventEmitter(), { remoteParticipants: new Map([["streamer1", participant]]) });
  renderHook(() => useTrackSubscriptions(room as unknown as Room));
  return { room, participant };
}

describe("useTrackSubscriptions — screen-share watch survives LiveKit churn", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    resetPendingWatchRemovals();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: { ch1: [streamerState] },
      watchingScreenShares: { streamer1: true },
      screenShareQualityGradeByPublisher: {},
      screenShareQualityHistoryByPublisher: {},
      isDeafened: false,
      isServerDeafened: false,
      _wsSend: null,
    });
  });

  afterEach(() => {
    resetPendingWatchRemovals();
    vi.useRealTimers();
  });

  it("resubscribes a republished share (live quality change) without a new click", () => {
    const { room, participant } = setup();

    room.emit(RoomEvent.TrackUnpublished, screenPublication("TR_old"), participant);
    const republished = screenPublication("TR_new");
    room.emit(RoomEvent.TrackPublished, republished, participant);
    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(republished.setSubscribed).toHaveBeenCalledWith(true);
    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("keeps the watch across a participant reconnect", () => {
    const { room, participant } = setup();

    room.emit(RoomEvent.ParticipantDisconnected, participant);
    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("still clears once the streamer has really stopped", () => {
    const { room, participant } = setup();

    room.emit(RoomEvent.TrackUnpublished, screenPublication("TR_old"), participant);
    useVoiceStore.setState({ voiceStates: { ch1: [{ ...streamerState, is_streaming: false }] } });
    vi.advanceTimersByTime(SCREEN_SHARE_WATCH_GRACE_MS);

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBeUndefined();
  });
});
