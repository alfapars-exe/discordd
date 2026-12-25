import { TurboModuleRegistry, type TurboModule } from 'react-native';

export interface Spec extends TurboModule {
  /**
   * Answers one request with the named account's vault, which is created when
   * there is none. Synchronous: what the request changed is on disk when this
   * returns, and no other code runs in between.
   */
  readonly call: (name: string, request: string) => string;
  /** Long work on files, on another thread. Uses no vault. */
  readonly work: (request: string) => Promise<string>;
}

export default TurboModuleRegistry.getEnforcing<Spec>('Vault');
