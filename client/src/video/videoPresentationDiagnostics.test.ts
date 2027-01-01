import { expect, it, vi } from "vitest";
import { getVideoPresentationDiagnostics, registerVideoPresentation } from "./videoPresentationDiagnostics";

function fixture() {
  const publication = {}, raw = {} as MediaStreamTrack, target = document.createElement("div"), video = document.createElement("video");
  target.append(video);
  const callbacks = new Map<number, VideoFrameRequestCallback>();
  let index = 0;
  video.requestVideoFrameCallback = vi.fn(callback => { callbacks.set(++index, callback); return index; });
  video.cancelVideoFrameCallback = vi.fn(id => { callbacks.delete(id); });
  const lease = registerVideoPresentation(publication, target, raw);
  const visible = (value: boolean) => lease.update({ surface: "main", visible: value, width: 640, height: 360, fps: 120 });
  const present = (frames: number) => { const [id, callback] = [...callbacks][0]; callbacks.delete(id); callback(1, { presentedFrames: frames } as VideoFrameCallbackMetadata); };
  return { publication, raw, target, video, lease, visible, present };
}
it("counts compositor presentation separately from decoding and retires callback ownership", () => {
  const f = fixture(); f.visible(true);
  expect(getVideoPresentationDiagnostics(f.publication, f.raw)).toMatchObject({ visible: true, presentedFrames: undefined });
  f.present(30);
  expect(getVideoPresentationDiagnostics(f.publication, f.raw)).toMatchObject({ visible: true, presentedFrames: 30 });
  f.lease.release();
  expect(f.video.cancelVideoFrameCallback).toHaveBeenCalled();
  expect(getVideoPresentationDiagnostics(f.publication, f.raw)).toMatchObject({ visible: false, presentedFrames: undefined });
});
it("hiding and resuming changes the measurement generation without changing requested FPS", () => {
  const f = fixture(); f.visible(true);
  const first = getVideoPresentationDiagnostics(f.publication, f.raw);
  f.visible(false); expect(getVideoPresentationDiagnostics(f.publication, f.raw).visible).toBe(false);
  f.visible(true); expect(getVideoPresentationDiagnostics(f.publication, f.raw).visibilityGeneration).not.toBe(first.visibilityGeneration);
  f.lease.release();
});
it("a replaced raw track cannot inherit presentation data and unsupported browsers remain unknown", () => {
  const f = fixture(); f.visible(true);
  Object.defineProperty(f.video, "requestVideoFrameCallback", { value: undefined });
  expect(getVideoPresentationDiagnostics(f.publication, f.raw)).toMatchObject({ visible: true, presentedFrames: undefined });
  expect(getVideoPresentationDiagnostics(f.publication, {} as MediaStreamTrack).visible).toBe(false);
  f.lease.release();
});

it("duplicate release of an old lease cannot remove a replacement presentation registry", () => {
  const f = fixture(); f.visible(true); f.lease.release();
  const replacement = registerVideoPresentation(f.publication, f.target, f.raw);
  replacement.update({ surface: "main", visible: true, width: 640, height: 360, fps: 120 });
  f.lease.release();
  expect(getVideoPresentationDiagnostics(f.publication, f.raw).visible).toBe(true);
  replacement.release();
});
