import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { RoomEvent, Track, type RemoteParticipant, type RemoteTrackPublication, type Room } from "livekit-client";
import { useVoiceStore } from "../stores/voiceStore";
import { useTrackSubscriptions } from "./useTrackSubscriptions";
import { createScreenShareSessionName, screenShareSessionId } from "../webrtc/screenShareSession";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";
import type { VoiceState, VoiceStateUpdateData } from "../types";

vi.mock("../api/voice", () => ({ getVoiceToken: vi.fn() }));
vi.mock("../api/client", () => ({ ensureFreshToken: vi.fn(), getAuthGeneration: () => 1 }));
vi.mock("../api/clientLog", () => ({ logToServer: vi.fn() }));
vi.mock("../utils/sounds", () => ({ playJoinSound: vi.fn(), playLeaveSound: vi.fn(), playWatchStartSound: vi.fn(), playWatchStopSound: vi.fn(), closeAudioContext: vi.fn() }));
vi.mock("../stores/preferencesStore", () => ({ usePreferencesStore: { getState: () => ({ set: vi.fn() }) } }));
vi.mock("../stores/serverStore", () => ({ useServerStore: { getState: () => ({ activeServerId: "server" }) } }));
vi.mock("../i18n", () => ({ default: { t: (key: string) => key } }));

const cleanups: Array<() => void> = [];
beforeEach(() => {
  publishAuthOwnerChange("viewer"); publishAuthGenerationChange(1);
  useVoiceStore.setState({ currentVoiceChannelId: "channel", _joinGeneration: 1, e2eeKeyContext: "key", e2eeKeyEpoch: 1,
    e2eeKeyIndex: 1, watchingScreenShares: {}, watchingScreenShareSessions: {}, screenShareWatchScope: null,
    screenShareQualityGradeByPublisher: {}, screenShareQualityHistoryByPublisher: {}, voiceStates: {}, _wsSend: vi.fn(),
    isDeafened: false, isServerDeafened: false });
});
afterEach(() => { cleanups.splice(0).forEach(cleanup => cleanup()); vi.restoreAllMocks(); });

function publication(name: string, source = Track.Source.ScreenShare) {
  return { trackSid: crypto.randomUUID(), trackName: name, source, setSubscribed: vi.fn() } as unknown as RemoteTrackPublication;
}
function fixture(name = createScreenShareSessionName()) {
  const video = publication(name), audio = publication(name, Track.Source.ScreenShareAudio);
  const participant = { identity: "publisher", trackPublications: new Map([[video.trackSid, video], [audio.trackSid, audio]]) } as unknown as RemoteParticipant;
  const listeners = new Map<string, Set<(...args: unknown[]) => void>>();
  const room = {
    remoteParticipants: new Map([[participant.identity, participant]]),
    on(event: string, callback: (...args: unknown[]) => void) { if (!listeners.has(event)) listeners.set(event, new Set()); listeners.get(event)!.add(callback); return room; },
    off(event: string, callback: (...args: unknown[]) => void) { listeners.get(event)?.delete(callback); return room; },
  } as unknown as Room;
  const emit = (event: string, ...args: unknown[]) => act(() => listeners.get(event)?.forEach(callback => callback(...args)));
  const hook = renderHook(() => useTrackSubscriptions(room)); cleanups.push(hook.unmount);
  const watch = () => act(() => useVoiceStore.getState().toggleWatchScreenShare("publisher"));
  const publish = (pub: RemoteTrackPublication) => { participant.trackPublications.set(pub.trackSid, pub); emit(RoomEvent.TrackPublished, pub, participant); };
  const unpublish = (pub = video) => { participant.trackPublications.delete(pub.trackSid); emit(RoomEvent.TrackUnpublished, pub, participant); };
  return { room, participant, video, audio, name, watch, publish, unpublish, emit, hook };
}

it("preserves selected capture through video republish without interrupting its audio", () => {
  const f = fixture(); f.watch();
  expect(f.video.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(useVoiceStore.getState().watchingScreenShareSessions.publisher).toBe(screenShareSessionId(f.name));
  f.unpublish();
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBe(true);
  const replacement = publication(f.name); f.publish(replacement);
  expect(replacement.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(true);
  f.emit(RoomEvent.TrackUnpublished, f.video, f.participant);
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBe(true);
  f.participant.trackPublications.set(f.video.trackSid, f.video);
  f.emit(RoomEvent.TrackPublished, f.video, f.participant);
  expect(replacement.setSubscribed).toHaveBeenLastCalledWith(true);
  f.watch(); f.watch();
  expect(f.video.setSubscribed).toHaveBeenLastCalledWith(false);
  expect(replacement.setSubscribed).toHaveBeenLastCalledWith(true);
});

it("requires fresh opt-in for a new capture even when the server streaming boolean is stale", () => {
  const f = fixture(); f.watch(); f.unpublish();
  const nextName = createScreenShareSessionName(), nextAudio = publication(nextName, Track.Source.ScreenShareAudio);
  f.publish(nextAudio);
  expect(nextAudio.setSubscribed).toHaveBeenLastCalledWith(false);
  const nextVideo = publication(nextName); f.publish(nextVideo);
  expect(nextVideo.setSubscribed).toHaveBeenLastCalledWith(false);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(false);
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBeUndefined();
  f.watch();
  expect(nextVideo.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(nextAudio.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(false);
});

it("does not subscribe tagged audio until the selected video establishes the session", () => {
  const f = fixture(); f.unpublish(); f.watch();
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(false);
  const video = publication(f.name); f.publish(video);
  expect(video.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(true);
});

it("retains legacy opt-in and clears it on legacy unpublish", () => {
  const f = fixture("screen"); f.watch();
  expect(f.video.setSubscribed).toHaveBeenLastCalledWith(true);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(true);
  f.unpublish(); expect(useVoiceStore.getState().watchingScreenShares.publisher).toBeUndefined();
  const next = publication("screen"); f.publish(next); expect(next.setSubscribed).toHaveBeenLastCalledWith(false);
});

it("requires fresh consent when a legacy replacement arrives before the old unpublish", () => {
  const f = fixture("screen"); f.watch();
  const replacement = publication("screen"); f.publish(replacement);
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBeUndefined();
  expect(replacement.setSubscribed).toHaveBeenLastCalledWith(false);
  f.unpublish(); f.watch();
  expect(replacement.setSubscribed).toHaveBeenLastCalledWith(true);
  f.emit(RoomEvent.TrackUnpublished, f.video, f.participant);
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBe(true);
});

it.each(["key", "join", "account", "generation"])("retires consent at the %s scope boundary", kind => {
  const f = fixture(); f.watch();
  act(() => { if (kind === "key") useVoiceStore.setState({ e2eeKeyEpoch: 2 });
    else if (kind === "join") useVoiceStore.setState({ _joinGeneration: 2 });
    else if (kind === "generation") publishAuthGenerationChange(2); else publishAuthOwnerChange("other"); });
  expect(useVoiceStore.getState().watchingScreenShares).toEqual({});
  expect(useVoiceStore.getState().watchingScreenShareSessions).toEqual({});
  expect(f.video.setSubscribed).toHaveBeenLastCalledWith(false);
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(false);
});

it("clears intent on a real participant departure and ignores an old participant's late departure", () => {
  const f = fixture(); f.watch();
  f.room.remoteParticipants.delete("publisher"); f.emit(RoomEvent.ParticipantDisconnected, f.participant);
  expect(useVoiceStore.getState().watchingScreenShares).toEqual({});
  const replacement = { ...f.participant, trackPublications: new Map([[f.video.trackSid, f.video]]) } as unknown as RemoteParticipant;
  f.room.remoteParticipants.set("publisher", replacement); f.emit(RoomEvent.ParticipantConnected, replacement); f.watch();
  f.emit(RoomEvent.ParticipantDisconnected, f.participant);
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBe(true);
});

function serverState(streaming: boolean): VoiceState {
  return { user_id: "publisher", channel_id: "channel", server_id: "server", username: "Publisher", display_name: "Publisher",
    avatar_url: "", is_muted: false, is_deafened: false, is_streaming: streaming, is_server_muted: false, is_server_deafened: false };
}
it("accepted snapshots clear missed stop consent while newer streaming overlays win over older snapshots", () => {
  const f = fixture(); const state = useVoiceStore.getState(); state.setVoiceEpoch(crypto.randomUUID());
  state.handleVoiceStateUpdate({ ...serverState(true), action: "update" } as VoiceStateUpdateData, undefined, 10); f.watch();
  act(() => state.handleVoiceStatesSync([serverState(false)], undefined, 9));
  expect(useVoiceStore.getState().watchingScreenShares.publisher).toBe(true);
  act(() => state.handleVoiceStatesSync([serverState(false)], undefined, 11));
  expect(useVoiceStore.getState().watchingScreenShares).toEqual({});
  expect(useVoiceStore.getState().watchingScreenShareSessions).toEqual({});
  expect(f.audio.setSubscribed).toHaveBeenLastCalledWith(false);
});

it.each(["stop", "leave", "epoch"])("retires exact consent on authoritative %s", kind => {
  const f = fixture(); const state = useVoiceStore.getState(); state.setVoiceEpoch(crypto.randomUUID()); f.watch();
  act(() => {
    if (kind === "epoch") state.setVoiceEpoch(crypto.randomUUID());
    else state.handleVoiceStateUpdate({ ...serverState(false), action: kind === "leave" ? "leave" : "update" } as VoiceStateUpdateData, undefined, 1);
  });
  expect(useVoiceStore.getState().watchingScreenShares).toEqual({});
  expect(useVoiceStore.getState().watchingScreenShareSessions).toEqual({});
});
