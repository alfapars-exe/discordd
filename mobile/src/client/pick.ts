/** Lets the person choose files, as the shared code's File objects. */
import { keepLocalCopy, isErrorWithCode, errorCodes, pick } from '@react-native-documents/picker';
import {
  launchCamera,
  launchImageLibrary,
  type ImagePickerResponse,
} from 'react-native-image-picker';
import { pickedFile } from './files';

function chosen({ assets = [], errorCode, errorMessage }: ImagePickerResponse): File[] {
  if (errorCode) throw new Error(errorMessage ?? errorCode);
  return assets.flatMap(({ uri, fileName, type, fileSize }) =>
    uri ? [pickedFile(uri, { name: fileName, type, size: fileSize ?? 0 })] : [],
  );
}

/** From the photo library; `limit` 0 means any number. */
export async function pickPictures(limit = 1, kind: 'photo' | 'mixed' = 'photo'): Promise<File[]> {
  return chosen(
    await launchImageLibrary({
      mediaType: kind,
      selectionLimit: limit,
      assetRepresentationMode: 'compatible',
    }),
  );
}

export async function takePicture(): Promise<File[]> {
  return chosen(await launchCamera({ mediaType: 'photo' }));
}

export async function pickFiles(): Promise<File[]> {
  const picked = await pick({ allowMultiSelection: true }).catch((error: unknown) => {
    if (isErrorWithCode(error) && error.code === errorCodes.OPERATION_CANCELED) return undefined;
    throw error;
  });
  if (!picked) return [];
  const [first, ...rest] = picked.map(({ uri, name }) => ({ uri, fileName: name ?? 'file' }));
  const copies = await keepLocalCopy({ files: [first!, ...rest], destination: 'cachesDirectory' });
  return copies.map((copy, index) => {
    if (copy.status === 'error') throw new Error(copy.copyError);
    const { name, type, size } = picked[index]!;
    return pickedFile(copy.localUri, {
      name: name ?? undefined,
      type: type ?? undefined,
      size: size ?? 0,
    });
  });
}
