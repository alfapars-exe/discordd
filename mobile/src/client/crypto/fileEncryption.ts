/**
 * Encrypted attachments, from file to file in Rust: neither the content nor
 * the encrypted bytes pass through JavaScript. The same format as the web's.
 */
import BlobUtil from 'react-native-blob-util';
import {
  isRenderableImageMime,
  sanitizeAttachmentMimeType,
} from '../../../../client/src/crypto/attachmentMime';
import type {
  EncryptedFileMeta,
  EncryptedFileResult,
} from '../../../../client/src/crypto/fileEncryption';
import { download } from '../assets';
import { cachePath, pathOfFile, pickedFile, uriOf } from '../files';
import { vaultWork } from './vault';

export { isRenderableImageMime, sanitizeAttachmentMimeType };
export type { EncryptedFileMeta, EncryptedFileResult };

const TAG = 16;

export async function encryptFile(file: File): Promise<EncryptedFileResult> {
  const target = await cachePath('encrypted.bin');
  const made = await vaultWork<{ key: string; iv: string; size: number; digest: string }>(
    'sealFile',
    { source: await pathOfFile(file), target },
  );
  return {
    encryptedBlob: pickedFile(uriOf(target), {
      size: made.size + TAG,
      type: 'application/octet-stream',
    }),
    meta: {
      key: made.key,
      iv: made.iv,
      filename: file.name,
      mimeType: file.type || 'application/octet-stream',
      originalSize: made.size,
      digest: made.digest,
    },
  };
}

/** The answer is a file in the app's cache, gone at the next start. */
export async function decryptFile(
  url: string,
  meta: EncryptedFileMeta,
  options?: { signal?: AbortSignal; maxBytes?: number },
): Promise<File> {
  const source = await download(url, 'encrypted.bin', options);
  try {
    const target = await cachePath(meta.filename);
    const { key, iv, digest } = meta;
    const { size } = await vaultWork<{ size: number }>('openFile', {
      source,
      target,
      key,
      iv,
      digest,
    });
    return pickedFile(uriOf(target), {
      name: meta.filename,
      size,
      // The sender's own word for the type is never taken.
      type: sanitizeAttachmentMimeType(meta.mimeType),
    });
  } finally {
    // Alone in a folder of its own, and of no more use.
    await BlobUtil.fs.unlink(source.slice(0, source.lastIndexOf('/'))).catch(() => {});
  }
}
