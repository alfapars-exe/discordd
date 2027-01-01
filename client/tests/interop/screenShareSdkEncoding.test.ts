import { afterEach, describe, expect, it, vi } from "vitest";
import type { TrackPublishOptions } from "livekit-client";
import { VideoLayer_Mode } from "@livekit/protocol";
import LocalParticipant from "../../node_modules/livekit-client/src/room/participant/LocalParticipant";
import LocalVideoTrack from "../../node_modules/livekit-client/src/room/track/LocalVideoTrack";
import { Track } from "../../node_modules/livekit-client/src/room/track/Track";
import { livekitScreenShareContentHint, resolveScreenSharePublishDefaults } from "../../src/utils/screenShareProfile";

afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

// Exercise the installed SDK's actual publish normalization and sender options.
// No browser capture, PeerConnection, timer, or network connection is created.
async function normalizePublish(options: TrackPublishOptions, serverVersion: string | undefined = "1.13.11") {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36");
  vi.stubGlobal("RTCRtpSender", { getCapabilities: () => ({ codecs: [{ mimeType: "video/VP9" }] }) });
  vi.stubGlobal("MediaStreamTrack", class {});
  const raw = { id: "sdk-screen-fixture", contentHint: livekitScreenShareContentHint(options.videoCodec, "detail") };
  const track = Object.assign(Object.create(LocalVideoTrack.prototype), {
    source: Track.Source.ScreenShare,
    kind: Track.Kind.Video,
    _mediaStreamTrack: raw,
    on: vi.fn(),
    getSourceTrackSettings: () => ({ width: 2560, height: 1440 }),
    waitForDimensions: async () => ({ width: 2560, height: 1440 }),
  });
  const stopAtSender = new Error("captured sender options");
  const addTrack = vi.fn().mockResolvedValue({ codecs: [] });
  const createSender = vi.fn().mockRejectedValue(stopAtSender);
  const participant = {
    hasPermissionsToPublish: () => true,
    trackPublications: new Map(),
    enabledPublishVideoCodecs: [],
    normalizeRequestedFrameMetadataOptions: () => [],
    encryptionType: 0,
    roomOptions: { dynacast: false },
    engine: { serverVersion, addTrack, pcManager: {}, createSender },
    log: { info: vi.fn(), debug: vi.fn(), error: vi.fn() },
  };
  const publish = (LocalParticipant.prototype as unknown as {
    publish: (track: LocalVideoTrack, options: TrackPublishOptions, stereo: boolean) => Promise<unknown>;
  }).publish;
  await expect(publish.call(participant, track, options, false)).rejects.toBe(stopAtSender);
  return { raw, request: addTrack.mock.calls[0][0], options, encodings: createSender.mock.calls[0][2] as RTCRtpEncodingParameters[] };
}

describe("installed LiveKit screen-share encoding contract", () => {
  it.each([30, 60, 120])("publishes correctly signaled VP9 RID layers with primary %i FPS on SFU 1.13.11", async fps => {
    const { screenSharePublish } = resolveScreenSharePublishDefaults({ screenShareQuality: "1440p", screenShareFps: fps });
    expect(screenSharePublish.scalabilityMode).toBe("L1T3");
    const { raw, request, encodings } = await normalizePublish({ ...screenSharePublish });
    expect(raw.contentHint).toBe("motion");
    expect(encodings.map(encoding => [encoding.rid, encoding.scaleResolutionDownBy, encoding.maxFramerate, encoding.maxBitrate]))
      .toEqual([["q", 4, 30, 400_000], ["h", 2, 30, 1_500_000], ["f", 1, fps, screenSharePublish.screenShareEncoding.maxBitrate]]);
    expect(encodings.every(encoding => (encoding as RTCRtpEncodingParameters & { scalabilityMode?: string }).scalabilityMode === "L1T3")).toBe(true);
    expect(request.layers.map((layer: { height: number }) => layer.height)).toEqual([360, 720, 1440]);
    expect(request.simulcastCodecs[0].videoLayerMode).toBe(VideoLayer_Mode.ONE_SPATIAL_LAYER_PER_STREAM);
    expect(request.simulcastCodecs.map((codec: { codec: string }) => codec.codec)).toEqual(["vp9", "h264"]);
  });

  it.each(["1.9.12", "1.13.6", ""])("retains the SDK's single-stream compatibility fallback for SFU %s", async serverVersion => {
    const { screenSharePublish } = resolveScreenSharePublishDefaults({ screenShareQuality: "1440p", screenShareFps: 60 });
    const { raw, request, encodings, options } = await normalizePublish({ ...screenSharePublish }, serverVersion);
    expect(options.simulcast).toBe(false);
    expect(raw.contentHint).toBe("motion");
    expect(encodings).toEqual([{ maxBitrate: 12_000_000, maxFramerate: 60, scalabilityMode: "L1T3" }]);
    expect(request.layers).toHaveLength(1);
    expect(request.layers[0]).toMatchObject({ width: 2560, height: 1440 });
    expect(request.simulcastCodecs[0].videoLayerMode).toBe(VideoLayer_Mode.MODE_UNUSED);
  });

  it("preserves H264's explicit three-layer motion ladder", async () => {
    const { screenSharePublish } = resolveScreenSharePublishDefaults({ screenShareQuality: "1440p", screenShareFps: 60, screenShareLowLatency: true });
    const { raw, request, encodings } = await normalizePublish({ ...screenSharePublish });
    expect(raw.contentHint).toBe("detail");
    expect(encodings.map(encoding => [encoding.scaleResolutionDownBy, encoding.maxFramerate, encoding.maxBitrate]))
      .toEqual([[4, 30, 400_000], [2, 30, 1_500_000], [1, 60, 12_000_000]]);
    expect(request.layers.map((layer: { height: number }) => layer.height)).toEqual([360, 720, 1440]);
  });
});
