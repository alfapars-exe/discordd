import { TurboModuleRegistry, type TurboModule } from 'react-native';

export interface Spec extends TurboModule {
  /** Says it after what is already waiting. A rate of 1 is the usual speed. */
  readonly speak: (text: string, language: string, rate: number) => void;
  /** Falls silent and forgets what is waiting. */
  readonly stop: () => void;
}

/** Null in a build without it. */
export default TurboModuleRegistry.get<Spec>('Speech');
