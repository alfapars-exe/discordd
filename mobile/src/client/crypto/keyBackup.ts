/**
 * Stands in for the client's keyBackup.ts. The vault makes and opens the
 * backups, so the keys in them are never here; the recovery password is.
 */
import {
  assertCurrent,
  awaitScoped,
  captureScope,
  type AuthScope,
} from '../../../../client/src/crypto/backupAuthScope';
import { toBase64 } from '../bytes';
import { vault, vaultWork } from './vault';

const ALGORITHM = 'aes-256-gcm+pbkdf2-2000000';

const deriveKey = (scope: AuthScope, password: string, salt: string, algorithm: string) =>
  awaitScoped(scope, () => vaultWork<string>('deriveBackupKey', { password, salt, algorithm }));

export async function createBackup(recoveryPassword: string) {
  const scope = captureScope();
  const salt = toBase64(crypto.getRandomValues(new Uint8Array(32)));
  const key = await deriveKey(scope, recoveryPassword, salt, ALGORITHM);
  const sealed = vault<{ encryptedData: string; nonce: string }>('createBackup', {
    owner: scope.ownerId,
    key,
  });
  return { version: 1, algorithm: ALGORITHM, salt, ...sealed };
}

/** False if the password is wrong or the backup cannot be used. */
export async function restoreFromBackup(
  backup: { encryptedData: string; nonce: string; salt: string; algorithm?: string },
  recoveryPassword: string,
): Promise<boolean> {
  try {
    const scope = captureScope();
    const algorithm = backup.algorithm ?? 'aes-256-gcm';
    const key = await deriveKey(scope, recoveryPassword, backup.salt, algorithm);
    assertCurrent(scope);
    vault('restoreBackup', {
      owner: scope.ownerId,
      key,
      nonce: backup.nonce,
      data: backup.encryptedData,
    });
    return true;
  } catch {
    return false;
  }
}
