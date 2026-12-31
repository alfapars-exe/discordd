/** Stands in for the client's senderKeyProtocol.ts: the same functions, in Rust. */
import { sha256 } from '@noble/hashes/sha2.js';
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils.js';
import type {
  SenderKeyDistributionData,
  SenderKeyMessage,
} from '../../../../client/src/crypto/types';
import { vault } from './vault';

type IsCurrent = () => boolean;
const always: IsCurrent = () => true;

function assertCurrent(isCurrent: IsCurrent) {
  if (!isCurrent()) throw new Error('Auth session changed during sender-key operation');
}

/** A sender key as the vault shows it: without its secrets. */
export type SenderKeyView = {
  distributionId: string;
  iteration: number;
  createdAt: number;
  protocolVersion: number | null;
  recipientFingerprint: string | null;
  publicSigningKey: string;
  hasAnchor: boolean;
  canSend: boolean;
};

export async function createDistribution(
  channel: string,
  user: string,
  device: string,
  fingerprint?: string,
  isCurrent = always,
): Promise<SenderKeyDistributionData> {
  assertCurrent(isCurrent);
  return vault('createDistribution', { channel, user, device, fingerprint });
}

export async function processDistribution(
  channel: string,
  user: string,
  device: string,
  distribution: SenderKeyDistributionData,
  isCurrent = always,
): Promise<void> {
  if (!isCurrent()) return;
  vault('installDistribution', { channel, user, device, distribution });
}

/** Tells whether the recipients changed. The same text as in the web client. */
export async function computeRecipientFingerprint(
  recipients: Array<{ userId: string; deviceId: string }>,
): Promise<string> {
  const lines = recipients.map((r) => `${r.userId}:${r.deviceId}`).sort((a, b) => (a < b ? -1 : 1));
  return bytesToHex(sha256(utf8ToBytes(lines.join('\n'))));
}

export async function encryptGroupMessage(
  channel: string,
  user: string,
  device: string,
  text: string,
  isCurrent = always,
): Promise<SenderKeyMessage> {
  assertCurrent(isCurrent);
  return vault('encryptGroup', { channel, user, device, text });
}

export async function decryptGroupMessage(
  channel: string,
  user: string,
  device: string,
  message: SenderKeyMessage,
  isCurrent = always,
): Promise<string> {
  assertCurrent(isCurrent);
  return vault('decryptGroup', { channel, user, device, message, history: false });
}

/** Reads a message that was accepted before, without touching the replay window. */
export async function decryptGroupHistory(
  channel: string,
  user: string,
  device: string,
  message: SenderKeyMessage,
  isCurrent = always,
): Promise<string> {
  assertCurrent(isCurrent);
  return vault('decryptGroup', { channel, user, device, message, history: true });
}

export async function needsSenderKeyRotation(
  channel: string,
  user: string,
  device: string,
  isCurrent = always,
): Promise<boolean> {
  assertCurrent(isCurrent);
  return !vault<SenderKeyView | null>('senderKey', { channel, user, device })?.canSend;
}

export async function clearChannelSenderKeys(channel: string, isCurrent = always): Promise<void> {
  assertCurrent(isCurrent);
  vault('deleteSenderKeys', { channel });
}
