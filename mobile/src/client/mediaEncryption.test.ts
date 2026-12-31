import {
  ConnectionState,
  EncryptionEvent,
  ParticipantEvent,
  Room,
  RoomEvent,
  type BaseE2EEManager,
} from 'livekit-client';
import { IndexedVoiceKeyProvider } from '../../../client/src/audio/voiceEncryptionKeys';
import { mediaEncryption, startMediaEncryption } from '../../../client/src/audio/mediaEncryption';

const webrtc = jest.requireActual('@livekit/react-native-webrtc');
const { log, cryptors } = webrtc;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

/** A room as useEncryptedRoomAdmission makes it, with key `epoch` installed. */
async function call(epoch = 0) {
  const provider = new IndexedVoiceKeyProvider('scope');
  const worker = startMediaEncryption(provider);
  await provider.setIndexedKey('secret', epoch % 256, epoch, () => true);
  const e2ee = mediaEncryption(provider, worker);
  const room = new Room({ e2ee });
  room.localParticipant.identity = 'me';
  const manager = (e2ee as { e2eeManager: BaseE2EEManager }).e2eeManager;
  const errors: unknown[] = [];
  room.on(RoomEvent.EncryptionError, (error) => errors.push(error));
  const send = (id: string) => {
    const sender = { id };
    const track = { sender, mediaStreamTrack: { enabled: true } };
    room.localParticipant.emit(
      ParticipantEvent.LocalSenderCreated,
      sender as never,
      track as never,
    );
    return track as { sender?: unknown; mediaStreamTrack: { enabled: boolean } };
  };
  const confirm = () =>
    new Promise((resolve) => {
      worker.addEventListener('message', (event) => resolve(event.data));
      worker.addEventListener('error', () => resolve('error'));
      worker.postMessage({
        kind: 'enable',
        data: { enabled: true, participantIdentity: 'me', hichatRequestId: 'r' },
      });
    });
  return { provider, worker, room, manager, errors, send, confirm };
}

beforeEach(() => {
  log.length = 0;
  webrtc.broken = false;
});

test('uses the web client key settings', async () => {
  await call();
  // livekit-client's defaults with keyringSize 256, see its KEY_PROVIDER_DEFAULTS.
  expect(webrtc.RTCFrameCryptorFactory.options).toMatchObject({
    sharedKey: true,
    ratchetSalt: 'LKFrameEncryptionKey',
    ratchetWindowSize: 0,
    failureTolerance: -1,
    keyRingSize: 256,
    discardFrameWhenCryptorNotReady: true,
  });
});

test('encrypts a track as soon as it has a sender, with the current key', async () => {
  const { send, confirm } = await call(511);
  send('mic');
  // Asked for before the event returns: the negotiation comes after it.
  expect(log.slice(-2)).toEqual(['send me mic index 255', 'send me mic on']);
  expect(await confirm()).toEqual({
    kind: 'enable',
    data: { enabled: true, participantIdentity: 'me', hichatRequestId: 'r' },
  });
});

test('moves every sender to a new key, after the key is there', async () => {
  const { provider, send, confirm } = await call(1);
  send('mic');
  send('camera');
  log.length = 0;
  expect(await provider.setIndexedKey('next', 2, 2, () => true)).toBe(true);
  expect(log).toEqual([
    expect.stringMatching(/key 2 next$/),
    'send me mic index 2',
    'send me camera index 2',
  ]);
  expect(await confirm()).toMatchObject({ kind: 'enable' });
});

test('keeps the old key when the call moved on meanwhile', async () => {
  const { provider, send } = await call(1);
  send('mic');
  expect(await provider.setIndexedKey('next', 2, 2, () => false)).toBe(false);
  expect(cryptors['send me mic'].index).toBe(1);
});

test('does not confirm, and reports, when a sender is not encrypted', async () => {
  webrtc.broken = true;
  const { send, confirm, errors } = await call();
  const track = send('mic');
  expect(await confirm()).toBe('error');
  expect(errors).toHaveLength(1);
  expect(track.mediaStreamTrack.enabled).toBe(false);
});

test('reports frames that could not be encrypted', async () => {
  const { send, errors } = await call();
  send('mic');
  cryptors['send me mic'].listeners[0]({ state: 'ok' });
  expect(errors).toHaveLength(0);
  cryptors['send me mic'].listeners[0]({ state: 'encryptionFailed' });
  expect(errors).toHaveLength(1);
});

test('decrypts encrypted tracks only', async () => {
  const { room } = await call();
  const subscribe = (id: string, isEncrypted: boolean) =>
    room.emit(
      RoomEvent.TrackSubscribed,
      { receiver: { id } } as never,
      { isEncrypted } as never,
      { identity: 'other' } as never,
    );
  subscribe('music', false);
  subscribe('voice', true);
  await settle();
  expect(cryptors['receive other music']).toBeUndefined();
  expect(cryptors['receive other voice'].enabled).toBe(true);
});

test('lets go of a track once it is no longer sent', async () => {
  const { room, send } = await call();
  const mic = send('mic');
  send('camera');
  mic.sender = undefined;
  room.localParticipant.emit(ParticipantEvent.LocalTrackUnpublished, {} as never);
  expect(log).toContain('send me mic gone');
  expect(log).not.toContain('send me camera gone');
});

test('keeps encrypting until the room has hung up', async () => {
  const { room, worker, send } = await call();
  send('mic');
  room.state = ConnectionState.Connected;
  worker.terminate();
  await settle();
  expect(log.filter((line: string) => line.endsWith('gone'))).toEqual([]);
  room.state = ConnectionState.Disconnected;
  room.emit(RoomEvent.Disconnected);
  await settle();
  expect(log.filter((line: string) => line.endsWith('gone'))).toEqual([
    'send me mic gone',
    expect.stringMatching(/^keys\d+ gone$/),
  ]);
});

test('starts again after it was stopped', async () => {
  const { provider, worker } = await call(3);
  worker.terminate();
  await expect(provider.setIndexedKey('secret', 3, 3, () => true)).rejects.toThrow('not running');
  startMediaEncryption(provider);
  expect(await provider.setIndexedKey('secret', 3, 3, () => true)).toBe(true);
});

test('tells the room that it is encrypted', async () => {
  const { room, manager } = await call();
  const states: boolean[] = [];
  manager.on(EncryptionEvent.ParticipantEncryptionStatusChanged, (enabled) => {
    states.push(enabled);
  });
  await room.setE2EEEnabled(true);
  expect(room.isE2EEEnabled).toBe(true);
  expect(states).toEqual([true]);
});
