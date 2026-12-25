/**
 * Looks at the pictures of a message on the phone, as the web does in the
 * browser (hooks/useLocalMediaAnalysis.ts): the same models and thresholds.
 * Whatever cannot be looked at stays unclassified, so it stays hidden.
 */
import { useEffect, useState } from 'react';
import BlobUtil from 'react-native-blob-util';
import { getAuthGeneration } from '../../../client/src/api/client';
import type { LocalMediaInput } from '../../../client/src/hooks/useLocalMediaAnalysis';
import { aggregateMediaAnalysis } from '../../../client/src/media/aggregateMediaAnalysis';
import { interpretDisturbingProbabilities } from '../../../client/src/media/disturbingModelContract';
import { acquireMediaAnalysisSlot } from '../../../client/src/media/mediaAnalysisSlots';
import {
  MEDIA_MODEL,
  sexualVerdict,
  type MediaAnalysis,
} from '../../../client/src/media/mediaClassifierContract';
import { isSupportedStaticImage } from '../../../client/src/media/mediaInputSafety';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { resolveAssetUrl, SERVER_URL } from '../../../client/src/utils/constants';
import { download } from '../client/assets';
import { decryptFile } from '../client/crypto/fileEncryption';
import { pathOfFile, pickedFile, uriOf } from '../client/files';
import Classifier from './NativeClassifier';

export type { LocalMediaInput };
export type AnalysisStatus = 'none' | 'loading' | 'ready' | 'error';

const LIMIT = 12 * 1024 * 1024;
const TIME = 45_000;
/** Remembered while the app runs, for rows that scroll out of sight and back. */
const known = new Map<string, MediaAnalysis>();

/** A still picture on the account's own server; nothing else is ever fetched to look at it. */
function canLookAt({ url, mimeType, size, fileMeta }: LocalMediaInput): boolean {
  const server = SERVER_URL.replace(/\/+$/, '');
  const address = resolveAssetUrl(url);
  return (
    address.startsWith(`${server}/`) &&
    /^\/(api\/)?uploads\/[^?#\\]+$/.test(address.slice(server.length)) &&
    !/(^|\/)(\.|%2e)+(\/|$)/i.test(address.slice(server.length)) &&
    /^image\/(png|jpeg|webp|bmp)$/.test(fileMeta?.mimeType ?? mimeType) &&
    Number(size ?? 0) <= LIMIT + (fileMeta ? 16 : 0) &&
    Number(fileMeta?.originalSize ?? 0) <= LIMIT
  );
}

async function fetched({ url, mimeType, fileMeta }: LocalMediaInput, signal: AbortSignal) {
  if (fileMeta) {
    const file = await decryptFile(url, fileMeta, { signal, maxBytes: LIMIT + 16 });
    return { path: await pathOfFile(file), mime: fileMeta.mimeType };
  }
  return { path: await download(url, 'picture', { signal, maxBytes: LIMIT }), mime: mimeType };
}

async function lookAt(input: LocalMediaInput, signal: AbortSignal): Promise<MediaAnalysis> {
  const { path, mime } = await fetched(input, signal);
  try {
    // One byte more than allowed, to see that there is no more.
    const content = await pickedFile(uriOf(path), { size: LIMIT + 1 }).arrayBuffer();
    if (content.byteLength > LIMIT || !isSupportedStaticImage(new Uint8Array(content), mime)) {
      throw new Error('media_unsupported');
    }
    if (signal.aborted) throw new Error('media_analysis_cancelled');
    const { sexual, disturbing } = await Classifier!.classify(path);
    return {
      model: MEDIA_MODEL.id,
      sexual: sexualVerdict(sexual),
      sexualProbability: sexual,
      ...disturbingPart(disturbing),
    };
  } finally {
    // The file lies alone in a folder of its own.
    await BlobUtil.fs.unlink(path.slice(0, path.lastIndexOf('/'))).catch(() => {});
  }
}

function disturbingPart(
  values: number[],
): Pick<MediaAnalysis, 'disturbing' | 'disturbingAnalysis'> {
  try {
    const disturbingAnalysis = interpretDisturbingProbabilities(values);
    return { disturbing: disturbingAnalysis.verdict, disturbingAnalysis };
  } catch {
    return { disturbing: 'unknown' };
  }
}

async function analyse(inputs: LocalMediaInput[], signal: AbortSignal): Promise<MediaAnalysis> {
  // Given back only when the work has really ended, however long that takes.
  const release = await acquireMediaAnalysisSlot(signal);
  try {
    const results: MediaAnalysis[] = [];
    for (const input of inputs) {
      if (signal.aborted) throw new Error('media_analysis_cancelled');
      results.push(await lookAt(input, signal));
    }
    return aggregateMediaAnalysis(results);
  } finally {
    release();
  }
}

/** One verdict for all of `inputs`; none if just one of them cannot be looked at. */
export function useMediaAnalysis(inputs: LocalMediaInput[], wanted: boolean) {
  const owner = useAuthStore((s) => s.user?.id);
  const device = useE2EEStore((s) => s.localDeviceId);
  const generation = getAuthGeneration();
  const [ended, setEnded] = useState<{ key: string; analysis?: MediaAnalysis }>();
  const [attempt, setAttempt] = useState(0);
  const serialized = JSON.stringify(inputs);
  const key = JSON.stringify([owner, device, generation, serialized]);
  const possible =
    wanted &&
    !!Classifier &&
    !!owner &&
    inputs.length > 0 &&
    inputs.length <= 4 &&
    inputs.every((input) => canLookAt(input) && (!input.fileMeta || !!device));
  const analysis = possible ? known.get(key) : undefined;
  const run = possible && !analysis;

  useEffect(() => {
    if (!run) return;
    const controller = new AbortController();
    let active = true;
    const end = (result?: MediaAnalysis) => {
      if (!active || getAuthGeneration() !== generation) return;
      active = false;
      if (result) {
        if (known.size >= 500) known.clear();
        known.set(key, result);
      }
      setEnded({ key, analysis: result });
    };
    const timer = setTimeout(() => {
      end();
      controller.abort();
    }, TIME);
    analyse(JSON.parse(serialized), controller.signal).then(end, () => end());
    return () => {
      active = false;
      clearTimeout(timer);
      controller.abort();
    };
  }, [run, key, serialized, generation, attempt]);

  let status: AnalysisStatus = 'none';
  if (analysis) status = 'ready';
  else if (possible) status = ended?.key === key ? 'error' : 'loading';
  return {
    status,
    analysis,
    retry: () => {
      setEnded(undefined);
      setAttempt((count) => count + 1);
    },
  };
}
