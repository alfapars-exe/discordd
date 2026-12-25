import { VoiceFailure } from "./voiceFailure";
import { ExternalE2EEKeyProvider, createKeyMaterialFromString, isE2EESupported, type RoomOptions } from "livekit-client";

/** Media encryption of the web SDK. The phone app replaces this file: its
 * WebRTC encrypts frames in native code instead of in a worker. */
export class MediaKeyProvider extends ExternalE2EEKeyProvider {
  constructor() { super({ keyringSize: 256 }); }
  protected async installKey(passphrase: string, index: number, current: () => boolean): Promise<boolean> {
    const material = await createKeyMaterialFromString(passphrase);
    if (!current()) return false;
    this.onSetEncryptionKey(material, undefined, index);
    return true;
  }
}

/** The worker answers an "enable" message once every earlier key is in use. */
export function startMediaEncryption(_keyProvider: MediaKeyProvider): Worker {
  if (!isE2EESupported()) throw new VoiceFailure("unsupported");
  return new Worker(new URL("livekit-client/e2ee-worker", import.meta.url), { type: "module" });
}

export function mediaEncryption(keyProvider: MediaKeyProvider, worker: Worker): RoomOptions["e2ee"] {
  return { keyProvider, worker };
}
