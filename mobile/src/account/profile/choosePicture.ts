import i18n from '../../../../client/src/i18n';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { sniffImageKind } from '../../../../client/src/utils/imageSniff';
import { pickPictures } from '../../client/pick';

const MAX_SIZE = 8 * 1024 * 1024;

/** A picture from the phone that the server will take; `failure` is said when it cannot be read. */
export async function choosePicture(failure: string) {
  const complain = (key: string) =>
    useToastStore.getState().addToast('error', i18n.t(`settings:${key}`));
  try {
    const [file] = await pickPictures();
    if (!file) return undefined;
    if (file.size > MAX_SIZE) {
      complain('avatarMaxSize');
      return undefined;
    }
    const kind = await sniffImageKind(file);
    if (kind === 'webp-animated') {
      complain('avatarAnimatedWebpUnsupported');
      return undefined;
    }
    return { file, kind };
  } catch {
    complain(failure);
    return undefined;
  }
}
