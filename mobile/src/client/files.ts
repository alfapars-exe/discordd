/**
 * Files and blobs for the shared client code. React Native's own cannot be
 * made from bytes, and its uploads want an address. Here a file has both: an
 * address (`uri`) and its content on request, read only when asked for.
 */
import { PermissionsAndroid, Platform, Share } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { toBase64 } from './bytes';

type Content = {
  /** Where uploads and <Image> find it. */
  uri: string;
  size: number;
  read(start: number, end: number): Promise<Uint8Array>;
};
type Description = { name?: string; type?: string; size?: number };
type Options = { type?: string; lastModified?: number };

const web = globalThis as unknown as Record<string, unknown>;
const NativeBlob = globalThis.Blob;
const nativeUrl = URL.createObjectURL;
const contents = new WeakMap<object, Content>();

const blobPrototype = Object.assign(Object.create(NativeBlob.prototype), {
  async arrayBuffer(this: Blob) {
    const { read, size } = contentOf(this);
    const bytes = await read(0, size);
    return bytes.byteLength === bytes.buffer.byteLength ? bytes.buffer : bytes.slice().buffer;
  },
  async text(this: Blob) {
    return new TextDecoder().decode(await this.arrayBuffer());
  },
  slice(this: Blob, start = 0, end = this.size, type = '') {
    const { read, size } = contentOf(this);
    const at = (place: number) => Math.min(Math.max(place < 0 ? size + place : place, 0), size);
    const from = at(start);
    const length = Math.max(at(end) - from, 0);
    const part: Content = {
      get uri(): string {
        throw new Error('A part of a file has no address');
      },
      size: length,
      read: (first, last) => read(from + first, from + last),
    };
    return make(blobPrototype, part, { type });
  },
});
const filePrototype = Object.create(blobPrototype);

/** The properties are the object's own: uploads copy nothing else. */
function make(prototype: object, content: Content, known: object): File {
  const file = Object.create(prototype, {
    uri: { enumerable: true, get: () => content.uri },
    size: { enumerable: true, value: content.size },
  });
  contents.set(file, content);
  // Defined, not assigned: the native prototype has getters of these names.
  for (const [name, value] of Object.entries(known)) {
    Object.defineProperty(file, name, { enumerable: true, value });
  }
  return file;
}

function contentOf(blob: object): Content {
  const known = contents.get(blob);
  if (known) return known;
  // One of React Native's, such as the body of a response.
  const native = blob as Blob;
  return {
    uri: nativeUrl(native),
    size: native.size,
    read: (start, end) =>
      new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => {
          resolve(new Uint8Array(reader.result as ArrayBuffer).slice(start, end));
        };
        reader.onerror = () => reject(reader.error ?? new Error('file_not_readable'));
        reader.readAsArrayBuffer(native);
      }),
  };
}

function inMemory(bytes: Uint8Array): Content {
  let uri: string | undefined;
  return {
    get uri() {
      return (uri ??= `data:application/octet-stream;base64,${toBase64(bytes)}`);
    },
    size: bytes.length,
    read: async (start, end) => bytes.slice(start, end),
  };
}

function join(parts: unknown[]): Content {
  const [first] = parts;
  if (parts.length === 1 && first instanceof NativeBlob) return contentOf(first);
  const pieces = parts.map((part) => {
    if (part instanceof NativeBlob) throw new Error('Blobs cannot be joined on a phone');
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    }
    return typeof part === 'string'
      ? new TextEncoder().encode(part)
      : new Uint8Array(part as ArrayBuffer);
  });
  const bytes = new Uint8Array(pieces.reduce((size, piece) => size + piece.length, 0));
  let at = 0;
  for (const piece of pieces) {
    bytes.set(piece, at);
    at += piece.length;
  }
  return inMemory(bytes);
}

function PhoneBlob(parts: unknown[] = [], options: Options = {}) {
  return make(blobPrototype, join(parts), { type: options.type ?? '' });
}
function PhoneFile(parts: unknown[], name: string, options: Options = {}) {
  return make(filePrototype, join(parts), {
    name,
    type: options.type ?? '',
    lastModified: options.lastModified ?? Date.now(),
  });
}
// React Native's fetch recognises blobs by this prototype.
PhoneBlob.prototype = NativeBlob.prototype;
PhoneFile.prototype = filePrototype;

for (const [name, value] of Object.entries({ Blob: PhoneBlob, File: PhoneFile })) {
  Object.defineProperty(web, name, { value, configurable: true, writable: true });
}

URL.createObjectURL = (blob) => {
  const { uri } = contentOf(blob);
  addressed.set(uri, blob as Blob);
  return uri;
};
URL.revokeObjectURL = (uri) => void addressed.delete(uri);
const addressed = new Map<string, Blob>();

// File names as browsers send them; React Native would percent-encode them,
// and the server would keep them that way.
type Part = { name?: string; fieldName: string; headers: Record<string, string> };
const form = FormData.prototype as unknown as { getParts(): Part[] };
const getParts = form.getParts;
form.getParts = function () {
  return getParts.call(this).map((part) => {
    const { name } = part;
    if (typeof name !== 'string') return part;
    const escaped = name.replace(
      /["\r\n]/g,
      (character) => ({ '"': '%22', '\r': '%0D', '\n': '%0A' }[character]!),
    );
    const disposition = `form-data; name="${part.fieldName}"; filename="${escaped}"`;
    return { ...part, headers: { ...part.headers, 'content-disposition': disposition } };
  });
};

/** What a picker chose, as a file the shared code can send. */
export function pickedFile(uri: string, about: Description & { size: number }): File {
  const content: Content = {
    uri,
    size: about.size,
    read: async (start, end) =>
      start >= end
        ? new Uint8Array()
        : BlobUtil.fs.read(pathOf(uri), {
            position: start,
            length: end - start,
            encoding: 'bytes',
          }),
  };
  return make(filePrototype, content, {
    name: about.name ?? 'file',
    type: about.type ?? '',
    lastModified: Date.now(),
  });
}

const pathOf = (uri: string) =>
  uri.startsWith('file://') ? decodeURIComponent(uri.slice('file://'.length)) : uri;
export const uriOf = (path: string) =>
  `file://${path.split('/').map(encodeURIComponent).join('/')}`;

const folder = `${BlobUtil.fs.dirs.CacheDir}/opened-files`;
/** Decrypted files last only as long as the app runs. */
const emptied = BlobUtil.fs
  .unlink(folder)
  .catch(() => {}) // There was none.
  .then(() => BlobUtil.fs.mkdir(folder));

/** A place for a new file in the app's private cache. The name comes from others. */
export async function cachePath(name: string): Promise<string> {
  await emptied;
  const own = `${folder}/${crypto.randomUUID()}`;
  await BlobUtil.fs.mkdir(own);
  // eslint-disable-next-line no-control-regex
  const safe = name.replace(/[\u0000-\u001f\u007f\\/:*?"<>|%#]/g, '_').replace(/^\.+/, '_');
  // The end holds the extension. Names have at most 255 bytes.
  return `${own}/${[...safe].slice(-60).join('') || 'file'}`;
}

/** The path of a file's content, which is written to the cache if it is not in a file. */
export async function pathOfFile(file: Blob): Promise<string> {
  const content = contentOf(file);
  if (content.uri.startsWith('file://')) return pathOf(content.uri);
  const path = await cachePath((file as File).name ?? 'file');
  await BlobUtil.fs.writeFile(path, await content.read(0, content.size));
  return path;
}

/** Keeps a file for the person: in Downloads, or where they choose on an iPhone. */
export async function saveFile(file: Blob, name: string): Promise<void> {
  const path = await pathOfFile(file);
  if (Platform.OS === 'ios') {
    await Share.share({ url: uriOf(path) });
    return;
  }
  if (Number(Platform.Version) < 29) {
    const permission = PermissionsAndroid.PERMISSIONS.WRITE_EXTERNAL_STORAGE!;
    const answer = await PermissionsAndroid.request(permission);
    if (answer !== 'granted') throw new Error('storage_permission_denied');
  }
  const mime = file.type || 'application/octet-stream';
  await BlobUtil.media.copyToMediaStore({ name, mime }, 'Download', path);
}

/** What the shared code does to save a file: a link with `download`, clicked. */
export function downloadLink() {
  return {
    href: '',
    download: '',
    rel: '',
    style: {},
    click() {
      const file = addressed.get(this.href);
      // A failure is nobody's: errors.ts tells the person.
      if (file) void saveFile(file, this.download);
    },
    remove() {},
  };
}
