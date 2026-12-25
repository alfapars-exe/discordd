/**
 * Stands in for the client's keyStorage.ts. Private keys are not among the
 * answers; the shared code that runs on a phone reads only public ones.
 */
import type {
  CachedDecryptedMessage,
  RegistrationData,
  StoredSenderKey,
  TrustedIdentity,
} from '../../../../client/src/crypto/types';
import type { SenderKeyView } from './senderKeyProtocol';
import { fromBase64, toBase64 } from '../bytes';
import { sequencesOf } from '../../../../client/src/utils/dmSourceOrder';
import { vault } from './vault';

type IsCurrent = () => boolean;
const always: IsCurrent = () => true;

const read = <T>(store: string, key: string) => vault<T | null>('get', { store, key });
const write = (store: string, key: string, value: unknown) =>
  vault('put', { store, entries: [[key, value]] });

// This device.

const identity = () => vault<{ identityKey: string; signingKey: string | null } | null>('identity');

export async function getIdentityKeyPair(): Promise<{ publicKey: Uint8Array } | null> {
  const keys = identity();
  return keys && { publicKey: fromBase64(keys.identityKey) };
}

export async function getSigningKeyPair(): Promise<{ publicKey: Uint8Array } | null> {
  const signing = identity()?.signingKey;
  return signing ? { publicKey: fromBase64(signing) } : null;
}

export async function saveRegistrationData(data: RegistrationData): Promise<void> {
  write('registration', 'primary', data);
}

export async function getRegistrationData(): Promise<RegistrationData | null> {
  return read('registration', 'primary');
}

export async function hasLocalKeys(): Promise<boolean> {
  return identity() !== null && read('registration', 'primary') !== null;
}

export async function getAllSignedPreKeys() {
  type Key = { id: number; publicKey: string; signature: string; createdAt: number };
  return vault<Key[]>('signedPrekeys').map((key) => ({
    ...key,
    publicKey: fromBase64(key.publicKey),
    signature: fromBase64(key.signature),
  }));
}

export async function deleteSignedPreKey(id: number): Promise<void> {
  vault('deleteSignedPrekey', { id });
}

export async function clearAllE2EEData(options?: { resetSelfFanout: true }): Promise<void> {
  const entries = options?.resetSelfFanout ? [['self_fanout_reset', true]] : [];
  vault('clear', { store: 'metadata', entries });
}

// Sessions and sender keys.

export async function deleteSession(user: string, device: string): Promise<void> {
  vault('deleteSession', { user, device });
}

export async function clearAllSessions(): Promise<void> {
  vault('deleteSessions');
}

export async function getSenderKey(
  channel: string,
  user: string,
  device: string,
): Promise<Omit<StoredSenderKey, 'chainKey'> | null> {
  const key = vault<SenderKeyView | null>('senderKey', { channel, user, device });
  return (
    key && {
      channelId: channel,
      senderUserId: user,
      senderDeviceId: device,
      distributionId: key.distributionId,
      publicSigningKey: fromBase64(key.publicSigningKey),
      iteration: key.iteration,
      createdAt: key.createdAt,
      protocolVersion: key.protocolVersion ?? undefined,
      recipientFingerprint: key.recipientFingerprint ?? undefined,
      // Callers ask only whether there is one.
      initialChainKey: key.hasAnchor ? new Uint8Array(0) : undefined,
    }
  );
}

/** Takes the two changes that the shared code makes to a key it has read. */
export async function saveSenderKey(
  key: Omit<StoredSenderKey, 'chainKey'>,
  isCurrent = always,
): Promise<void> {
  if (!isCurrent()) return;
  const at = { channel: key.channelId, user: key.senderUserId, device: key.senderDeviceId };
  if (key.recipientFingerprint === undefined) vault('forgetRecipients', at);
  if (key.initialChainKey?.length) {
    vault('installDistribution', {
      ...at,
      distribution: {
        distributionId: key.distributionId,
        chainKey: toBase64(key.initialChainKey),
        publicSigningKey: toBase64(key.publicSigningKey),
        iteration: 0,
        version: key.protocolVersion ?? 1,
      },
    });
  }
}

// Other people's devices.

type StoredTrust = Omit<TrustedIdentity, 'identityKey'> & { identityKey: string };

function trusted(user?: string): TrustedIdentity[] {
  return vault<StoredTrust[]>('trusted', { user }).map((trust) => ({
    ...trust,
    identityKey: fromBase64(trust.identityKey),
  }));
}

export async function getTrustedIdentity(
  user: string,
  device: string,
): Promise<TrustedIdentity | null> {
  return trusted(user).find((trust) => trust.deviceId === device) ?? null;
}

export async function getAllTrustedIdentities(): Promise<TrustedIdentity[]> {
  return trusted();
}

export async function getTrustedDeviceIdsForUser(user: string): Promise<Set<string>> {
  return new Set(trusted(user).map((trust) => trust.deviceId));
}

export async function setTrustedIdentityVerified(
  user: string,
  device: string,
  verified: boolean,
): Promise<boolean> {
  return vault('setVerified', { user, device, verified });
}

// Read messages.

export async function cacheDecryptedMessages(
  messages: CachedDecryptedMessage[],
  isCurrent = always,
): Promise<void> {
  if (!isCurrent() || !messages.length) return;
  const entries = messages.map((message) => [message.messageId, message]);
  vault('put', { store: 'messages', entries });
}

export async function cacheDecryptedMessage(
  message: CachedDecryptedMessage,
  isCurrent = always,
): Promise<void> {
  return cacheDecryptedMessages([message], isCurrent);
}

export async function getCachedDecryptedMessage(
  messageId: string,
): Promise<CachedDecryptedMessage | null> {
  return read('messages', messageId);
}

async function deleteMessage(
  messageId: string,
  isCurrent: IsCurrent,
  matches: (message: CachedDecryptedMessage) => boolean,
): Promise<boolean> {
  if (!isCurrent()) return false;
  const message = read<CachedDecryptedMessage>('messages', messageId);
  if (!message || !matches(message)) return false;
  vault('delete', { store: 'messages', key: messageId });
  return true;
}

export function deleteCachedDMMessage(
  messageId: string,
  dmChannelId: string,
  isCurrent: IsCurrent,
) {
  return deleteMessage(messageId, isCurrent, (message) => message.dmChannelId === dmChannelId);
}

export function deleteCachedChannelMessage(
  messageId: string,
  channelId: string,
  isCurrent: IsCurrent,
) {
  return deleteMessage(
    messageId,
    isCurrent,
    (message) => message.dmChannelId === null && message.channelId === channelId,
  );
}

export async function getCachedDMSequences(dmChannelId: string): Promise<Map<string, bigint>> {
  const rows = vault<[string, CachedDecryptedMessage][]>('entries', {
    store: 'messages',
    prefix: '',
  });
  return sequencesOf(
    rows.map(([, message]) => message).filter((message) => message.dmChannelId === dmChannelId),
  );
}

// Everything else.

export async function setMetadata(key: string, value: unknown): Promise<void> {
  write('metadata', key, value);
}

export async function getMetadata<T>(key: string): Promise<T | null> {
  return read('metadata', key);
}

// Group messages that are still being sent.

const scope = (...ids: string[]) => JSON.stringify(ids);
const contextChanged = () => new Error('pending_send_context_changed');

/** Sealed parts hold ArrayBuffers, which JSON does not know. */
function pack(value: unknown): unknown {
  if (Object.prototype.toString.call(value) === '[object ArrayBuffer]') {
    return { $bytes: toBase64(new Uint8Array(value as ArrayBuffer)) };
  }
  if (Array.isArray(value)) return value.map(pack);
  if (!value || typeof value !== 'object') return value;
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, pack(item)]));
}

function unpack(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(unpack);
  if (!value || typeof value !== 'object') return value;
  if ('$bytes' in value) return fromBase64(value.$bytes as string).buffer;
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, unpack(item)]));
}

export async function getPendingGroupSendKey(
  account: string,
  device: string,
): Promise<CryptoKey | null> {
  const stored = read<string>('pendingKey', scope(account, device));
  if (!stored) return null;
  const raw = fromBase64(stored) as Uint8Array<ArrayBuffer>;
  return crypto.subtle.importKey('raw', raw, { name: 'AES-GCM', length: 256 }, false, [
    'encrypt',
    'decrypt',
  ]);
}

export async function getOrCreatePendingGroupSendKey(
  account: string,
  device: string,
  isCurrent: IsCurrent,
): Promise<CryptoKey> {
  if (!isCurrent()) throw contextChanged();
  const at = scope(account, device);
  if (!read('pendingKey', at)) {
    if (vault<unknown[]>('entries', { store: 'pending', prefix: at }).length) {
      throw new Error('pending_send_key_missing');
    }
    write('pendingKey', at, toBase64(crypto.getRandomValues(new Uint8Array(32))));
  }
  return (await getPendingGroupSendKey(account, device))!;
}

const pendingKey = (account: string, device: string, group: string, request: string) =>
  scope(account, device) + scope(group, request);

const writeToken = (value: unknown) => {
  const token = (value as { writeToken?: unknown } | null)?.writeToken;
  return typeof token === 'string' && token ? token : null;
};

export async function putPendingGroupSendRecord(
  account: string,
  device: string,
  group: string,
  request: string,
  value: unknown,
  isCurrent: IsCurrent,
): Promise<void> {
  if (!writeToken(value)) throw new Error('pending_send_invalid_record');
  if (!isCurrent()) throw contextChanged();
  const key = pendingKey(account, device, group, request);
  if (read('pending', key) !== null) throw new Error('pending_send_already_stored');
  write('pending', key, pack(value));
}

export async function listPendingGroupSendRecords(account: string, device: string) {
  const prefix = scope(account, device);
  return vault<Array<[string, unknown]>>('entries', { store: 'pending', prefix }).map(
    ([key, value]) => {
      const [groupId, requestId] = JSON.parse(key.slice(prefix.length)) as [string, string];
      return { groupId, requestId, value: unpack(value) };
    },
  );
}

export async function getPendingGroupSendRecord(
  account: string,
  device: string,
  group: string,
  request: string,
): Promise<unknown | null> {
  return unpack(read('pending', pendingKey(account, device, group, request)));
}

export async function replacePendingGroupSendRecord(
  account: string,
  device: string,
  group: string,
  request: string,
  expectedToken: string,
  value: unknown,
  isCurrent: IsCurrent,
): Promise<boolean> {
  const next = writeToken(value);
  if (!expectedToken || !next || next === expectedToken) {
    throw new Error('pending_send_invalid_record');
  }
  if (!isCurrent()) throw contextChanged();
  const key = pendingKey(account, device, group, request);
  if (writeToken(read('pending', key)) !== expectedToken) return false;
  write('pending', key, pack(value));
  return true;
}

export async function deletePendingGroupSendRecord(
  account: string,
  device: string,
  group: string,
  request: string,
): Promise<void> {
  vault('delete', { store: 'pending', key: pendingKey(account, device, group, request) });
}
