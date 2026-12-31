/** Stands in for the client's signalProtocol.ts: the same functions, in Rust. */
import type { IdentityKeyChange } from '../../../../client/src/crypto/signalProtocol';
import { PREKEY_BATCH_SIZE, type SignalWireMessage } from '../../../../client/src/crypto/types';
import { vault } from './vault';

export { fromBase64, toBase64 } from '../bytes';

type IsCurrent = () => boolean;
const always: IsCurrent = () => true;
type PublicPreKey = { id: number; publicKey: string };
type SignedPreKey = PublicPreKey & { signature: string };

// A vault call cannot be interrupted, so asking once before it is enough.
function assertCurrent(isCurrent: IsCurrent) {
  if (!isCurrent()) throw new Error('Auth session changed during Signal operation');
}

const changes: IdentityKeyChange[] = [];
const listeners = new Set<() => void>();

export function drainIdentityKeyChanges(): IdentityKeyChange[] {
  return changes.splice(0);
}

export function onIdentityKeyChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}

function reportChange(
  userId: string,
  deviceId: string,
  previousKey: string | null,
  newKey: string | undefined,
) {
  if (!previousKey || !newKey) return;
  changes.push({ userId, deviceId, previousKey, newKey, detectedAt: Date.now() });
  for (const listener of [...listeners]) {
    try {
      listener();
    } catch (error) {
      console.error('[signalProtocol] Identity observer failed', error);
    }
  }
}

export async function generateAllKeys(isCurrent = always) {
  assertCurrent(isCurrent);
  return vault<{
    identityPublicKey: string;
    signingPublicKey: string;
    signedPreKey: SignedPreKey;
    oneTimePreKeys: PublicPreKey[];
    registrationId: number;
  }>('generate');
}

export async function generateMorePreKeys(
  start: number,
  count = PREKEY_BATCH_SIZE,
  isCurrent = always,
) {
  assertCurrent(isCurrent);
  return vault<PublicPreKey[]>('morePrekeys', { start, count });
}

export async function rotateSignedPreKey(id: number, isCurrent = always) {
  assertCurrent(isCurrent);
  return vault<SignedPreKey>('rotateSignedPrekey', { id });
}

export async function processPreKeyBundle(
  user: string,
  device: string,
  bundle: {
    identityKey: string;
    signingKey: string;
    signedPrekeyId: number;
    signedPrekey: string;
    signedPrekeySignature: string;
    oneTimePrekeyId?: number;
    oneTimePrekey?: string;
    registrationId: number;
  },
  isCurrent = always,
): Promise<void> {
  assertCurrent(isCurrent);
  const { previousIdentity } = vault<{ previousIdentity: string | null }>('startSession', {
    user,
    device,
    bundle,
  });
  reportChange(user, device, previousIdentity, bundle.identityKey);
}

export async function encryptMessage(
  user: string,
  device: string,
  text: string,
  isCurrent = always,
): Promise<SignalWireMessage> {
  assertCurrent(isCurrent);
  return vault('encrypt', { user, device, text });
}

export async function decryptMessage(
  user: string,
  device: string,
  wire: SignalWireMessage,
  isCurrent = always,
): Promise<string> {
  assertCurrent(isCurrent);
  const opened = vault<{ text: string; previousIdentity: string | null }>('decrypt', {
    user,
    device,
    wire,
  });
  reportChange(user, device, opened.previousIdentity, wire.preKeyInfo?.identityKey);
  return opened.text;
}

export async function hasSessionFor(user: string, device: string, isCurrent = always) {
  assertCurrent(isCurrent);
  return vault<boolean>('hasSession', { user, device });
}

export async function deleteSessionFor(
  user: string,
  device: string,
  isCurrent = always,
): Promise<void> {
  assertCurrent(isCurrent);
  vault('deleteSession', { user, device });
}

export async function deleteAllSessionsFor(user: string, isCurrent = always): Promise<void> {
  assertCurrent(isCurrent);
  vault('deleteSessions', { user });
}
