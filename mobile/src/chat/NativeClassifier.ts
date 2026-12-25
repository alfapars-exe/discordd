import { TurboModuleRegistry, type TurboModule } from 'react-native';

export interface Spec extends TurboModule {
  /**
   * What the two models (see mobile/classifier) say about the still picture in a file.
   * `disturbing` holds the three classes, or nothing if that model failed.
   */
  readonly classify: (path: string) => Promise<{ sexual: number; disturbing: number[] }>;
}

/** Null in a build without it: then no picture is ever cleared. */
export default TurboModuleRegistry.get<Spec>('Classifier');
