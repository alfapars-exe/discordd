import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConnectionState, LocalAudioTrack, LocalVideoTrack, RoomEvent, type LocalTrack, type Room } from "livekit-client";
const native = vi.hoisted(() => ({ start: vi.fn(), stop: vi.fn() }));
vi.mock("react-i18next", async original => ({ ...await original<typeof import("react-i18next")>(), useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../../hooks/useDisplayInfo", () => ({ useDisplayInfo: () => ({ width: 1920, height: 1080, refreshRate: 0 }) }));
vi.mock("../../audio/systemAudioCaptureSession", () => ({ SystemAudioCaptureSession: class { start = native.start; stop = native.stop; } }));
import GroupScreenShareControl from "./GroupScreenShareControl";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../../api/authSessionEvents";
import { registerCaptureAdmission } from "../../audio/microphoneAdmission";
import { useGroupDMStore } from "../../stores/groupDMStore";
import { useVoiceStore } from "../../stores/voiceStore";
import { PARKED_SCREEN_SHARE_TIMEOUT_MS } from "../../webrtc/parkedScreenShare";

function raw(kind: "audio" | "video") {
  let state = "live";
  const track = Object.assign(new EventTarget(), { kind, id: crypto.randomUUID(), enabled: true, muted: false, getSettings: () => ({ width: 1920, height: 1080, channelCount: 2 }),
    getConstraints: () => ({}), applyConstraints: vi.fn(async () => {}), stop: vi.fn(() => { state = "ended"; }) });
  Object.defineProperty(track, "readyState", { get: () => state });
  return track;
}
function fixture(withAudio = false) {
  const video = raw("video"), audio = raw("audio");
  const videoTrack = new LocalVideoTrack(video as unknown as MediaStreamTrack), audioTrack = new LocalAudioTrack(audio as unknown as MediaStreamTrack, undefined, true);
  const participant = { permissions: { canPublish: true }, createScreenTracks: vi.fn(async (): Promise<LocalTrack[]> => withAudio ? [videoTrack, audioTrack] : [videoTrack]),
    publishTrack: vi.fn(async (_track: LocalTrack, _options?: unknown) => ({})), unpublishTrack: vi.fn(async (_track: LocalTrack, _stop?: boolean) => {}) };
  const events = new Map<string, Set<(value?: unknown) => void>>();
  const room = { state: ConnectionState.Connected, localParticipant: participant,
    on: (name: string, listener: () => void) => { if (!events.has(name)) events.set(name, new Set()); events.get(name)!.add(listener); },
    off: (name: string, listener: () => void) => events.get(name)?.delete(listener) } as unknown as Room;
  const admission = registerCaptureAdmission(room.localParticipant, () => true);
  admission.open();
  const element = (admitted: boolean, keyEpoch = 1) => <GroupScreenShareControl room={room} admitted={admitted} groupId="group" keyEpoch={keyEpoch} />;
  const view = render(element(true));
  return { video, audio, videoTrack, audioTrack, participant, admission,
    emit: (name: string, value?: unknown) => events.get(name)?.forEach(listener => listener(value)),
    suspend: (keyEpoch = 1) => { act(() => admission.close("suspend")); view.rerender(element(false, keyEpoch)); },
    readmit: (keyEpoch = 1) => { admission.open(); view.rerender(element(true, keyEpoch)); } };
}
const button = () => screen.getByRole("button", { name: "screenShare" });
async function share(audio = false) {
  if (audio) fireEvent.click(screen.getByRole("checkbox", { name: /^privateScreenAudio/ }));
  fireEvent.click(button());
  await vi.waitFor(() => expect(button()).toHaveAttribute("aria-pressed", "true"));
}
const advanceEpoch = () => act(() => useGroupDMStore.setState({ groups: [{ id: "group", key_epoch: 2 } as never] }));

beforeEach(() => {
  native.start.mockReset(); native.stop.mockReset(); window.electronAPI = undefined;
  vi.spyOn(LocalAudioTrack.prototype, "checkForSilence").mockResolvedValue(false);
  vi.stubGlobal("MediaStream", class extends EventTarget { getTracks() { return []; } getAudioTracks() { return []; } getVideoTracks() { return []; } });
  publishAuthOwnerChange("owner"); publishAuthGenerationChange(1);
  useGroupDMStore.setState({ ownerId: "owner", authGeneration: 1, groups: [{ id: "group", key_epoch: 1 } as never] });
  useVoiceStore.setState({ screenShareQuality: "720p", screenShareFps: 30, screenShareLowLatency: false, screenShareMode: "motion" });
});
afterEach(() => { cleanup(); vi.useRealTimers(); window.electronAPI = undefined; vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("keeps the same captured source through a reconnect and applies quality chosen meanwhile", async () => {
  const f = fixture(); await share();
  act(() => f.emit(RoomEvent.Reconnecting)); f.suspend();
  expect(button()).toHaveAttribute("aria-pressed", "true");
  act(() => useVoiceStore.setState({ screenShareQuality: "1440p", screenShareFps: 120 }));
  expect(f.video.applyConstraints).not.toHaveBeenCalled();
  f.readmit();
  await vi.waitFor(() => expect(f.video.applyConstraints).toHaveBeenLastCalledWith({ width: { ideal: 2560 }, height: { ideal: 1440 }, frameRate: { ideal: 120, max: 120 } }));
  expect(button()).toHaveAttribute("aria-pressed", "true");
  expect(f.participant.createScreenTracks).toHaveBeenCalledOnce(); expect(f.video.stop).not.toHaveBeenCalled();
});

it("survives a key rotation whose group epoch arrives before the new credentials", async () => {
  const f = fixture(); await share();
  advanceEpoch(); f.suspend(); f.readmit(2);
  act(() => useVoiceStore.setState({ screenShareQuality: "1440p" }));
  await vi.waitFor(() => expect(f.video.applyConstraints).toHaveBeenCalled());
  expect(f.video.stop).not.toHaveBeenCalled(); expect(f.participant.createScreenTracks).toHaveBeenCalledOnce();
  fireEvent.click(button()); expect(f.video.stop).toHaveBeenCalled();
});

it("keeps browser audio when the SDK republishes it during a full reconnect", async () => {
  const f = fixture(true); await share(true);
  f.suspend(); act(() => f.emit(RoomEvent.LocalTrackUnpublished, { track: f.audioTrack })); f.readmit();
  expect(await screen.findByText("privateScreenAudioShared")).toBeInTheDocument();
  expect(f.audio.stop).not.toHaveBeenCalled();
});

it("restarts native audio once and only when it was still shared", async () => {
  window.electronAPI = {} as unknown as Window["electronAPI"];
  const first = raw("audio"), second = raw("audio"); native.start.mockResolvedValueOnce(first).mockResolvedValueOnce(second);
  const f = fixture(); await share(true); await screen.findByText("privateScreenAudioShared");
  f.suspend(); expect(first.stop).toHaveBeenCalled();
  f.readmit(); await screen.findByText("privateScreenAudioShared");
  expect(native.start).toHaveBeenCalledTimes(2); expect(second.stop).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "privateScreenAudioStop" }));
  f.suspend(); f.readmit();
  expect(native.start).toHaveBeenCalledTimes(2); expect(f.video.stop).not.toHaveBeenCalled();
});

it("discards a native audio start overtaken by a second suspension", async () => {
  window.electronAPI = {} as unknown as Window["electronAPI"];
  const stale = raw("audio"), latest = raw("audio"); let finish!: (track: unknown) => void;
  native.start.mockResolvedValueOnce(raw("audio")).mockReturnValueOnce(new Promise(done => { finish = done; })).mockResolvedValueOnce(latest);
  const f = fixture(); await share(true);
  f.suspend(); f.readmit(); f.suspend(); f.readmit();
  await screen.findByText("privateScreenAudioShared");
  await act(async () => finish(stale));
  expect(stale.stop).toHaveBeenCalled(); expect(latest.stop).not.toHaveBeenCalled();
  expect(screen.getByText("privateScreenAudioShared")).toBeInTheDocument();
});

it("stops a pending picker on suspension", async () => {
  const f = fixture(); let finish!: (tracks: LocalTrack[]) => void;
  f.participant.createScreenTracks.mockReturnValueOnce(new Promise(done => { finish = done; }));
  fireEvent.click(button()); f.suspend(); f.readmit();
  await act(async () => finish([f.videoTrack]));
  expect(f.video.stop).toHaveBeenCalled(); expect(f.participant.publishTrack).not.toHaveBeenCalled();
  expect(button()).toHaveAttribute("aria-pressed", "false");
});

it.each(["retire", "user stop", "source ended", "membership", "permission"])("stops a paused share on %s", async kind => {
  const f = fixture(); await share(); f.suspend();
  if (kind === "retire") act(() => f.admission.close("retire"));
  else if (kind === "user stop") fireEvent.click(button());
  else if (kind === "source ended") act(() => { f.video.dispatchEvent(new Event("ended")); });
  else if (kind === "membership") act(() => useGroupDMStore.setState({ groups: [] }));
  else { f.participant.permissions.canPublish = false; f.readmit(); }
  expect(f.video.stop).toHaveBeenCalled(); expect(f.video.enabled).toBe(false);
  if (kind === "permission") expect(button()).toHaveAttribute("aria-pressed", "false");
  else expect(screen.queryByRole("button", { name: "screenShare" })).toBeNull();
});

it("stops a share that is not re-admitted before the deadline, but never a resumed one", async () => {
  const f = fixture(); await share();
  vi.useFakeTimers();
  f.suspend(); f.readmit(); act(() => vi.advanceTimersByTime(PARKED_SCREEN_SHARE_TIMEOUT_MS));
  expect(f.video.stop).not.toHaveBeenCalled();
  f.suspend(); act(() => vi.advanceTimersByTime(PARKED_SCREEN_SHARE_TIMEOUT_MS - 1));
  expect(f.video.stop).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(1)); expect(f.video.stop).toHaveBeenCalled();
});

it("clears the shared state when a suspension interrupts a republish", async () => {
  const f = fixture(); await share(); let finish!: () => void;
  f.participant.unpublishTrack.mockImplementationOnce(() => new Promise<void>(done => { finish = done; }));
  act(() => useVoiceStore.setState({ screenShareQuality: "1440p" }));
  await vi.waitFor(() => expect(f.participant.unpublishTrack).toHaveBeenCalled());
  f.suspend(); await act(async () => finish());
  expect(f.video.stop).toHaveBeenCalled(); expect(screen.queryByRole("button", { name: "screenShare" })).toBeNull();
});
