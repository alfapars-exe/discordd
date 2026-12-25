/**
 * Stands in for the client's keyBackup.ts, which needs the private keys in
 * JavaScript. Not on the phone yet: the vault has to make and open backups.
 */
export async function createBackup(): Promise<never> {
  throw new Error('key_backup_not_on_phone_yet');
}

export async function restoreFromBackup(): Promise<never> {
  throw new Error('key_backup_not_on_phone_yet');
}
