/**
 * Looks at the pictures and short videos of a message on the phone, as the web does in the
 * browser (hooks/useLocalMediaAnalysis.ts): the same models, thresholds and frames.
 * Whatever cannot be looked at stays unclassified, so it stays hidden.
 */
import { useEffect, useState } from 'react';
import { Platform } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { getAuthGeneration } from '../../../client/src/api/client';
import type { LocalMediaInput } from '../../../client/src/hooks/useLocalMediaAnalysis';
import { aggregateMediaAnalysis } from '../../../client/src/media/aggregateMediaAnalysis';
import { interpretDisturbingProbabilities } from '../../../client/src/media/disturbingModelContract';
import {
  LOCAL_VIDEO_ANALYSIS_TIMEOUT_MS,
  localVideoMime,
  videoSampleTimestamps,
} from '../../../client/src/media/localVideoSampling';
import { acquireMediaAnalysisSlot } from '../../../client/src/media/mediaAnalysisSlots';
import {
  MEDIA_MODEL,
  sexualVerdict,
  type MediaAnalysis,
} from '../../../client/src/media/mediaClassifierContract';
import {
  inspectAnimatedRaster,
  isSupportedStaticImage,
  MAX_MEDIA_PIXELS,
  sampleFrameIndexes,
} from '../../../client/src/media/mediaInputSafety';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { resolveAssetUrl, SERVER_URL } from '../../../client/src/utils/constants';
import { download } from '../client/assets';
import { decryptFile } from '../client/crypto/fileEncryption';
import { pathOfFile, pickedFile, uriOf } from '../client/files';
import Classifier, { type Answer } from './NativeClassifier';

export type { LocalMediaInput };
export type AnalysisStatus = 'none' | 'loading' | 'ready' | 'error';

const LIMIT = 12 * 1024 * 1024;
const TIME = 45_000;
/** Remembered while the app runs, for rows that scroll out of sight and back. */
const known = new Map<string, MediaAnalysis>();

/** What this phone can decode; iOS has no WebM. */
const canDecode = (mime: string) =>
  /^image\/(png|jpeg|webp|bmp|gif)$/.test(mime) ||
  (Platform.OS === 'ios' ? localVideoMime(mime) === 'video/mp4' : !!localVideoMime(mime));

/** Something on the account's own server; nothing else is ever fetched to look at it. */
function canLookAt({ url, mimeType, size, fileMeta }: LocalMediaInput): boolean {
  const server = SERVER_URL.replace(/\/+$/, '');
  const address = resolveAssetUrl(url);
  return (
    address.startsWith(`${server}/`) &&
    /^\/(api\/)?uploads\/[^?#\\]+$/.test(address.slice(server.length)) &&
    !/(^|\/)(\.|%2e)+(\/|$)/i.test(address.slice(server.length)) &&
    canDecode(fileMeta?.mimeType ?? mimeType) &&
    Number(size ?? 0) <= LIMIT + (fileMeta ? 16 : 0) &&
    Number(fileMeta?.originalSize ?? 0) <= LIMIT
  );
}

async function fetched({ url, mimeType, fileMeta }: LocalMediaInput, signal: AbortSignal) {
  const mime = fileMeta?.mimeType ?? mimeType;
  // An iPhone tells the format of a video by the name of its file.
  const name = localVideoMime(mime)?.replace('/', '.') ?? 'picture';
  if (fileMeta) {
    const about = { ...fileMeta, filename: name };
    const file = await decryptFile(url, about, { signal, maxBytes: LIMIT + 16 });
    return { path: await pathOfFile(file), mime };
  }
  return { path: await download(url, name, { signal, maxBytes: LIMIT }), mime };
}

async function lookAt(input: LocalMediaInput, signal: AbortSignal): Promise<MediaAnalysis> {
  const { path, mime } = await fetched(input, signal);
  try {
    // One byte more than allowed, to see that there is no more.
    const content = await pickedFile(uriOf(path), { size: LIMIT + 1 }).arrayBuffer();
    if (content.byteLength > LIMIT) throw new Error('media_unsupported');
    if (signal.aborted) throw new Error('media_analysis_cancelled');
    if (localVideoMime(mime)) return await lookAtVideo(path, signal);
    const bytes = new Uint8Array(content);
    if (isSupportedStaticImage(bytes, mime)) return verdict(await Classifier!.classify(path));
    // Android has no exact frames of a moving PNG.
    const possible = Platform.OS === 'ios' || mime !== 'image/png';
    const animation = possible && inspectAnimatedRaster(bytes, mime);
    if (!animation) throw new Error('media_unsupported');
    const { frameCount, width, height } = animation;
    const indexes = sampleFrameIndexes(frameCount);
    const analysis = await lookAtFrames(indexes, signal, Date.now(), (index) =>
      Classifier!.classifyFrame(path, index, frameCount, width, height),
    );
    const sampledFrameCount = indexes.length;
    analysis.frameSampling = {
      sampledFrameCount,
      totalFrameCount: frameCount,
      attachmentCount: 1,
    };
    return analysis;
  } finally {
    // The file lies alone in a folder of its own.
    await BlobUtil.fs.unlink(path.slice(0, path.lastIndexOf('/'))).catch(() => {});
  }
}

async function lookAtVideo(path: string, signal: AbortSignal): Promise<MediaAnalysis> {
  const start = Date.now();
  const { duration, width, height } = await Classifier!.videoInfo(path);
  const times = videoSampleTimestamps(duration);
  if (times.length < 2 || !(width >= 1 && height >= 1 && width * height <= MAX_MEDIA_PIXELS)) {
    throw new Error('media_dimensions');
  }
  const analysis = await lookAtFrames(times, signal, start, (seconds) =>
    Classifier!.classifyVideoFrame(path, seconds, width, height),
  );
  analysis.videoSampling = {
    sampledFrameCount: times.length,
    durationSeconds: duration,
    attachmentCount: 1,
  };
  return analysis;
}

/** The caller notes how much was sampled; for that, `analyse` takes back what was cleared. */
async function lookAtFrames(
  places: number[],
  signal: AbortSignal,
  start: number,
  look: (place: number) => Promise<Answer>,
): Promise<MediaAnalysis> {
  const results: MediaAnalysis[] = [];
  for (const place of places) {
    if (signal.aborted) throw new Error('media_analysis_cancelled');
    results.push(verdict(await look(place)));
    if (Date.now() - start >= LOCAL_VIDEO_ANALYSIS_TIMEOUT_MS) {
      throw new Error('media_analysis_timeout');
    }
  }
  return aggregateMediaAnalysis(results);
}

const verdict = ({ sexual, disturbing }: Answer): MediaAnalysis => ({
  model: MEDIA_MODEL.id,
  sexual: sexualVerdict(sexual),
  sexualProbability: sexual,
  ...disturbingPart(disturbing),
});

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
