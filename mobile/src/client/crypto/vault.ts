/**
 * The way to this account's keys. They are kept and used by the Rust code in
 * mobile/core; what arrives here are results and public keys.
 */
import { sha256 } from '@noble/hashes/sha2.js';
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils.js';
import { getAuthSessionSnapshot } from '../../../../client/src/api/authSessionEvents';
import { SERVER_URL } from '../../../../client/src/utils/constants';
import NativeVault from './NativeVault';

let known: { owner: string; name: string } | undefined;

/** One vault for each account and server. */
function vaultName(): string {
  const owner = getAuthSessionSnapshot().ownerId;
  if (!owner?.trim() || owner.length > 256) throw new Error('e2ee_account_scope_unavailable');
  if (known?.owner !== owner) {
    const scope = JSON.stringify([SERVER_URL.replace(/\/+$/, ''), owner]);
    known = { owner, name: bytesToHex(sha256(utf8ToBytes(scope))) };
  }
  return known.name;
}

export function vault<T = null>(op: string, fields: object = {}): T {
  return read(NativeVault.call(vaultName(), JSON.stringify({ ...fields, op })));
}

/** Work on files, which takes longer and needs none of the kept keys. */
export async function vaultWork<T = null>(op: string, fields: object): Promise<T> {
  return read(await NativeVault.work(JSON.stringify({ ...fields, op })));
}

function read<T>(text: string): T {
  const answer = JSON.parse(text) as { value: T; error?: string };
  if (answer.error !== undefined) throw new Error(answer.error);
  return answer.value;
}
