import { TurboModuleRegistry, type TurboModule } from 'react-native';

/** `disturbing` holds the three classes, or nothing if that model failed. */
export type Answer = { sexual: number; disturbing: number[] };

export interface Spec extends TurboModule {
  /** What the two models (see mobile/classifier) say about the still picture in a file. */
  readonly classify: (path: string) => Promise<Answer>;
  /**
   * The same about one frame of an animation, as it is seen then. It fails if the file
   * does not hold exactly `frameCount` frames of this size. Android: only GIF and WebP.
   */
  readonly classifyFrame: (
    path: string,
    index: number,
    frameCount: number,
    width: number,
    height: number,
  ) => Promise<Answer>;
  /** In seconds and pixels, as the video is seen. */
  readonly videoInfo: (
    path: string,
  ) => Promise<{ duration: number; width: number; height: number }>;
  /** The same about what a video shows at a time; it fails if that has another size. */
  readonly classifyVideoFrame: (
    path: string,
    seconds: number,
    width: number,
    height: number,
  ) => Promise<Answer>;
}

/** Null in a build without it: then no picture is ever cleared. */
export default TurboModuleRegistry.get<Spec>('Classifier');
