import EventEmitter from 'events';
import type TypedEventEmitter from 'typed-emitter';
import {
  RTCFrameCryptorAlgorithm,
  RTCFrameCryptorFactory,
  RTCFrameCryptorState,
  type RTCFrameCryptor,
  type RTCKeyProvider,
} from '@livekit/react-native-webrtc';
import {
  ConnectionState,
  EncryptionEvent,
  ParticipantEvent,
  RoomEvent,
  type BaseE2EEManager,
  type E2EEManagerCallbacks,
  type LocalTrack,
  type RemoteTrack,
  type Room,
  type RoomOptions,
} from 'livekit-client';

/**
 * Stands in for client/src/audio/mediaEncryption.ts. The web client encrypts
 * frames in a worker; here WebRTC does it in native code, with the same key
 * derivation and frame format. LiveKit's own manager for React Native keeps
 * to key 0 and starts encrypting only after a track was negotiated, so this
 * one drives the native part itself.
 */
export class MediaKeyProvider {
  running?: MediaKeys;

  protected async installKey(
    passphrase: string,
    index: number,
    current: () => boolean,
  ): Promise<boolean> {
    const keys = this.running;
    if (!keys) throw new Error('Media encryption is not running');
    if (!(await keys.native.setSharedKey(passphrase, index))) throw new Error('Media key refused');
    if (!current()) return false;
    keys.index = index;
    await Promise.all([...keys.rooms].map((room) => room.useKey(index)));
    return current();
  }
}

/** The native keys, from startMediaEncryption() until terminate(). */
class MediaKeys {
  readonly native: RTCKeyProvider = RTCFrameCryptorFactory.createDefaultKeyProvider({
    sharedKey: true,
    ratchetSalt: 'LKFrameEncryptionKey',
    ratchetWindowSize: 0,
    failureTolerance: -1,
    keyRingSize: 256,
    discardFrameWhenCryptorNotReady: true,
  });
  readonly rooms = new Set<RoomEncryption>();
  /** The key our own frames are encrypted with. */
  index = 0;
  private terminated = false;

  terminate() {
    this.terminated = true;
    this.rooms.forEach((room) => room.retire());
    this.release();
  }

  /** They go once no room can send with them any more. */
  release() {
    if (this.terminated && !this.rooms.size) this.native.dispose().catch(() => {});
  }
}

const Emitter = EventEmitter as new () => TypedEventEmitter<E2EEManagerCallbacks>;

class RoomEncryption extends Emitter implements BaseE2EEManager {
  readonly isEnabled = true;
  // HiChat puts nothing private in LiveKit data messages, on the web either.
  isDataChannelEncryptionEnabled = false;
  private room?: Room;
  private retired = false;
  private readonly keys: MediaKeys;
  private readonly senders = new Map<
    RTCRtpSender,
    { track: LocalTrack; cryptor: RTCFrameCryptor }
  >();
  private readonly receivers = new Map<RemoteTrack, RTCFrameCryptor>();

  constructor(keys: MediaKeys) {
    super();
    this.keys = keys;
    keys.rooms.add(this);
  }

  setup(room: Room) {
    if (this.room) return;
    this.room = room;
    room.localParticipant
      // Comes before the negotiation, so no frame leaves unencrypted.
      .on(ParticipantEvent.LocalSenderCreated, (sender, track) =>
        this.encrypt(sender, track as LocalTrack),
      )
      .on(ParticipantEvent.LocalTrackUnpublished, () => {
        for (const [sender, { track, cryptor }] of this.senders) {
          if (track.sender === sender) continue;
          this.senders.delete(sender);
          dispose(cryptor);
        }
      });
    room
      .on(RoomEvent.TrackSubscribed, (track, publication, participant) => {
        // Music comes from the server, which has no key.
        if (publication.isEncrypted) this.decrypt(track, participant.identity);
      })
      .on(RoomEvent.TrackUnsubscribed, (track) => {
        const cryptor = this.receivers.get(track);
        this.receivers.delete(track);
        if (cryptor) dispose(cryptor);
      })
      .on(RoomEvent.SignalConnected, () => {
        const { isE2EEEnabled, identity } = room.localParticipant;
        this.setParticipantCryptorEnabled(isE2EEEnabled, identity);
      })
      .on(RoomEvent.Disconnected, () => this.clear());
  }

  setupEngine() {}

  setParticipantCryptorEnabled(enabled: boolean, identity: string) {
    const participant = this.room?.getParticipantByIdentity(identity);
    if (participant) {
      this.emit(EncryptionEvent.ParticipantEncryptionStatusChanged, enabled, participant);
    }
  }

  setSifTrailer(trailer: Uint8Array) {
    if (trailer?.length) this.keys.native.setSifTrailer(trailer).catch(this.fail);
  }

  encryptData(): Promise<never> {
    return Promise.reject(new Error('Data messages are not encrypted'));
  }

  handleEncryptedData(): Promise<never> {
    return Promise.reject(new Error('Data messages are not encrypted'));
  }

  async useKey(index: number) {
    await Promise.all([...this.senders.values()].map(({ cryptor }) => cryptor.setKeyIndex(index)));
  }

  /** Whether everything we send is encrypted with the current key. */
  async verify() {
    const states = await Promise.all(
      [...this.senders.values()].map(async ({ cryptor }) => {
        const [enabled, index] = await Promise.all([cryptor.getEnabled(), cryptor.getKeyIndex()]);
        return enabled && index === this.keys.index;
      }),
    );
    return states.every(Boolean);
  }

  /** The keys are going away: at once, or when the room has hung up. */
  retire() {
    this.retired = true;
    if (!this.room || this.room.state === ConnectionState.Disconnected) this.clear();
  }

  private encrypt(sender: RTCRtpSender, track: LocalTrack) {
    // Nothing may be sent without a cryptor, not even until the room hangs up.
    const refuse = (error: unknown) => {
      track.mediaStreamTrack.enabled = false;
      this.fail(error);
    };
    try {
      const cryptor = RTCFrameCryptorFactory.createFrameCryptorForRtpSender(
        this.room!.localParticipant.identity,
        sender as never,
        RTCFrameCryptorAlgorithm.kAesGcm,
        this.keys.native,
      );
      this.senders.set(sender, { track, cryptor });
      cryptor.addEventListener('framecryptorstatechanged', ({ state }) => {
        if (failed(state)) this.fail(new Error(`Media encryption failed: ${state}`));
      });
      // Native calls run in this order, ahead of the coming negotiation.
      cryptor.setKeyIndex(this.keys.index).catch(refuse);
      cryptor.setEnabled(true).then((enabled) => {
        if (!enabled) refuse(new Error('Media encryption did not start'));
      }, refuse);
    } catch (error) {
      refuse(error);
      throw error;
    }
  }

  private decrypt(track: RemoteTrack, identity: string) {
    if (!track.receiver) return;
    try {
      const cryptor = RTCFrameCryptorFactory.createFrameCryptorForRtpReceiver(
        identity,
        track.receiver as never,
        RTCFrameCryptorAlgorithm.kAesGcm,
        this.keys.native,
      );
      const earlier = this.receivers.get(track);
      this.receivers.set(track, cryptor);
      if (earlier) dispose(earlier);
      cryptor.setEnabled(true).catch(() => {});
    } catch (error) {
      console.warn('[e2ee] could not decrypt a track', error);
    }
  }

  private clear() {
    this.senders.forEach(({ cryptor }) => dispose(cryptor));
    this.receivers.forEach(dispose);
    this.senders.clear();
    this.receivers.clear();
    if (!this.retired) return;
    this.keys.rooms.delete(this);
    this.keys.release();
  }

  private fail = (reason: unknown) => {
    if (this.retired) return;
    const error = reason instanceof Error ? reason : new Error(String(reason));
    // The room is given up for this; nothing else says why.
    console.warn('[e2ee]', error.message);
    this.emit(EncryptionEvent.EncryptionError, error, this.room?.localParticipant.identity);
  };
}

const failed = (state: unknown) =>
  // The native side sends names, the package's type says numbers.
  state === 'encryptionFailed' ||
  state === 'missingKey' ||
  state === RTCFrameCryptorState.FrameCryptorStateEncryptionFailed ||
  state === RTCFrameCryptorState.FrameCryptorStateMissingKey;

function dispose(cryptor: RTCFrameCryptor) {
  cryptor.dispose().catch(() => {});
}

/**
 * Looks like the web client's worker to the shared code, which asks it to
 * confirm the encryption before anything may be captured or sent.
 */
export function startMediaEncryption(provider: MediaKeyProvider): Worker {
  const keys = new MediaKeys();
  provider.running = keys;
  const events = new EventEmitter();
  let running = true;
  const worker = {
    addEventListener: (type: string, listener: (event: unknown) => void) => {
      events.on(type, listener);
    },
    removeEventListener: (type: string, listener: (event: unknown) => void) => {
      events.off(type, listener);
    },
    postMessage(message: { kind: string; data: { enabled: boolean } }) {
      if (message.kind !== 'enable' || !message.data.enabled) return;
      Promise.all([...keys.rooms].map((room) => room.verify()))
        .then((verified) => {
          if (!verified.every(Boolean)) throw new Error('Media encryption is not running');
          if (running) events.emit('message', { data: message });
        })
        .catch(() => {
          // An "error" event nobody listens to would throw.
          if (running && events.listenerCount('error')) events.emit('error', {});
        });
    },
    terminate() {
      running = false;
      events.removeAllListeners();
      if (provider.running === keys) provider.running = undefined;
      keys.terminate();
    },
  };
  return worker as unknown as Worker;
}

export function mediaEncryption(provider: MediaKeyProvider): RoomOptions['e2ee'] {
  if (!provider.running) throw new Error('Media encryption is not running');
  return { e2eeManager: new RoomEncryption(provider.running) };
}
