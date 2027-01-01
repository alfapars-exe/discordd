import type { VideoViewport } from "./videoVisibilityCoordinator";

type View = {
  target: HTMLElement;
  raw: MediaStreamTrack | undefined;
  visible: boolean;
  video?: HTMLVideoElement;
  callback?: number;
  frames?: number;
  generation: number;
  visibilityGeneration: number;
  active: boolean;
};
const views = new WeakMap<object, Set<View>>();
let generation = 0;

function detach(view: View) {
  if (view.callback !== undefined) view.video?.cancelVideoFrameCallback?.(view.callback);
  view.callback = undefined;
  view.video = undefined;
  view.frames = undefined;
}

/** Presentation counters are local only and never retain a video after its lease ends. */
export function registerVideoPresentation(publication: object, target: HTMLElement, raw?: MediaStreamTrack) {
  const view: View = { target, raw, visible: false, generation: ++generation, visibilityGeneration: generation, active: true };
  const entries = views.get(publication) ?? new Set<View>();
  views.set(publication, entries);
  entries.add(view);
  return {
    update(viewport: VideoViewport) { if (view.active && view.visible !== viewport.visible) { view.visible = viewport.visible; view.visibilityGeneration = ++generation; if (!view.visible) detach(view); } },
    release() {
      if (!view.active) return;
      view.active = false;
      detach(view);
      entries.delete(view);
      if (entries.size === 0 && views.get(publication) === entries) views.delete(publication);
    },
  };
}

export function getVideoPresentationDiagnostics(publication: object, raw?: MediaStreamTrack) {
  const visible = [...(views.get(publication) ?? [])].filter(view => view.active && view.visible && view.raw === raw);
  for (const view of visible) {
    const video = view.target.querySelector("video") ?? undefined;
    if (video === view.video) continue;
    detach(view);
    view.video = video;
    view.generation = ++generation;
    if (!video?.requestVideoFrameCallback) continue;
    const presented: VideoFrameRequestCallback = (_now, metadata) => {
      if (!view.active || view.video !== video) return;
      view.frames = metadata.presentedFrames;
      view.callback = video.requestVideoFrameCallback(presented);
    };
    view.callback = video.requestVideoFrameCallback(presented);
  }
  // Multiple rendered copies must not multiply the apparent frame rate.
  const measured = visible.filter(view => view.frames !== undefined).sort((a, b) => (b.frames ?? 0) - (a.frames ?? 0))[0];
  return {
    visible: visible.length > 0,
    visibilityGeneration: visible.map(view => view.visibilityGeneration).join(","),
    presentedFrames: measured?.frames,
    presentationGeneration: measured?.generation,
  };
}
