/** Files on the server: pictures to show and attachments to download. */
import BlobUtil from 'react-native-blob-util';
import { ensureFreshToken, getAccessToken } from '../../../client/src/api/client';
import { resolveAssetUrl, SERVER_URL } from '../../../client/src/utils/constants';
import { cachePath } from './files';

/** What a phone downloads at most: the limit for encrypted files, and its tag. */
const LIMIT = 64 * 1024 * 1024 + 16;

/** This account's token for its own server, and for no other place. */
function authorization(url: string): Record<string, string> {
  const token = getAccessToken();
  return token && url.startsWith(`${SERVER_URL.replace(/\/+$/, '')}/api/`)
    ? { Authorization: `Bearer ${token}` }
    : {};
}

/** For <Image>: attachments need the account's token, which a browser sends as a cookie. */
export function assetSource(path: string) {
  // What a picker just chose is on the phone itself.
  const uri = /^(file|content):/.test(path) ? path : resolveAssetUrl(path);
  return { uri, headers: authorization(uri) };
}

/** Downloads to the app's cache and answers with the path. */
export async function download(
  address: string,
  name: string,
  { signal, maxBytes = LIMIT }: { signal?: AbortSignal; maxBytes?: number } = {},
): Promise<string> {
  const url = resolveAssetUrl(address);
  await ensureFreshToken();
  const path = await cachePath(name);
  const stopped = () => {
    if (signal?.aborted) throw new Error('media_analysis_cancelled');
  };
  stopped();
  const task = BlobUtil.config({ path, followRedirect: false }).fetch(
    'GET',
    url,
    authorization(url),
  );
  let tooLarge = false;
  task.progress({ interval: 200 }, (received) => {
    if (Number(received) <= maxBytes || tooLarge) return;
    tooLarge = true;
    void task.cancel();
  });
  const cancel = () => void task.cancel();
  signal?.addEventListener('abort', cancel);
  try {
    const { status } = (await task).info();
    if (status !== 200) throw new Error(`Failed to download file: HTTP ${status}`);
  } catch (error) {
    stopped();
    throw tooLarge ? new Error('file_too_large') : error;
  } finally {
    signal?.removeEventListener('abort', cancel);
  }
  return path;
}
