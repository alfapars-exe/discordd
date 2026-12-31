import { createHash } from 'node:crypto';
import { Platform } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { SERVER_URL } from '../../../client/src/utils/constants';
import { assetSource } from './assets';
import { decryptFile, encryptFile } from './crypto/fileEncryption';
import { pickedFile, uriOf } from './files';

const native = BlobUtil as unknown as {
  saved: { name: string; content: Buffer }[];
  answer(call: { url: string; headers: object }): { status: number; bytes: Uint8Array };
};
const text = (bytes: ArrayBuffer) => Buffer.from(bytes).toString();

async function picked(name: string, type: string, content: string) {
  const path = `${BlobUtil.fs.dirs.CacheDir}/seçilen ${content.length}`;
  await BlobUtil.fs.writeFile(path, content);
  return pickedFile(uriOf(path), { name, type, size: Buffer.byteLength(content) });
}

test('a file made from bytes can be read, cut and sent', async () => {
  const blob = new Blob([new TextEncoder().encode('merhaba')], { type: 'text/plain' });
  const file = new File([blob], 'a.txt', { type: blob.type });
  expect(file instanceof File && file instanceof Blob && !(blob instanceof File)).toBe(true);
  expect(file.size).toBe(7);
  expect(text(await file.arrayBuffer())).toBe('merhaba');
  expect(await file.slice(1, -2).text()).toBe('erha');
  expect({ ...file }).toMatchObject({
    name: 'a.txt',
    type: 'text/plain',
    uri: `data:application/octet-stream;base64,${btoa('merhaba')}`,
  });
});

test('names are sent as a browser sends them', async () => {
  const form = new FormData();
  form.append('files', await picked('çay "1".txt', 'text/plain', 'x'));
  form.append('content', 'selam');
  const [file, field] = (form as unknown as { getParts(): object[] }).getParts();
  expect(file).toMatchObject({
    uri: expect.stringMatching(/^file:\/\/.*\/se%C3%A7ilen%201$/),
    headers: {
      'content-disposition': 'form-data; name="files"; filename="çay %221%22.txt"',
      'content-type': 'text/plain',
    },
  });
  expect(field).toMatchObject({ string: 'selam' });
});

test('an encrypted attachment opens again, and only unchanged', async () => {
  const file = await picked('not.svg', 'image/svg+xml', '<svg/>');
  const { encryptedBlob, meta } = await encryptFile(file);
  expect(meta).toMatchObject({
    filename: 'not.svg',
    mimeType: 'image/svg+xml',
    originalSize: 6,
    digest: createHash('sha256').update('<svg/>').digest('hex'),
  });
  const bytes = new Uint8Array(await encryptedBlob.arrayBuffer());
  expect(bytes.length).toBe(encryptedBlob.size);
  expect(text(bytes.buffer)).not.toContain('svg');

  native.answer = () => ({ status: 200, bytes });
  const opened = await decryptFile('/api/uploads/x', meta);
  expect(text(await opened.arrayBuffer())).toBe('<svg/>');
  // What the sender calls a picture is not one here.
  expect(opened.type).toBe('application/octet-stream');

  bytes[0]! ^= 1;
  await expect(decryptFile('/api/uploads/x', meta)).rejects.toThrow('file_damaged');
  native.answer = () => ({ status: 403, bytes: new Uint8Array() });
  await expect(decryptFile('/api/uploads/x', meta)).rejects.toThrow('HTTP 403');
});

test('the name of an opened file cannot leave the cache folder', async () => {
  const { encryptedBlob, meta } = await encryptFile(await picked('a', '', 'x'));
  const bytes = new Uint8Array(await encryptedBlob.arrayBuffer());
  native.answer = () => ({ status: 200, bytes });
  const { uri } = (await decryptFile('/x', { ...meta, filename: '../../..\\a/b.png' })) as File & {
    uri: string;
  };
  expect(uri).toMatch(/\/opened-files\/[0-9a-f-]{36}\/[^/]*b\.png$/);
});

test('a clicked download link saves the file', async () => {
  jest.replaceProperty(Platform, 'OS', 'android');
  jest.spyOn(Platform, 'Version', 'get').mockReturnValue(36);
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob(['{}'], { type: 'application/json' }));
  link.download = 'veri.json';
  link.click();
  URL.revokeObjectURL(link.href);
  while (!native.saved.length) await new Promise(setImmediate);
  expect(native.saved[0]).toMatchObject({ name: 'veri.json', content: Buffer.from('{}') });
});

test('the token goes to the own server only', async () => {
  const { setTokens } = require('../../../client/src/api/client');
  setTokens(`x.${btoa(JSON.stringify({ exp: 4102444800, user_id: 'u1' }))}.x`, '');
  expect(assetSource('/api/uploads/a.png').headers).toHaveProperty('Authorization');
  expect(assetSource(`${SERVER_URL}/api/uploads/a.png`).headers).toHaveProperty('Authorization');
  expect(assetSource(`${SERVER_URL}.evil.example/api/a.png`).headers).toEqual({});
  expect(assetSource('https://media.example/a.gif').headers).toEqual({});
});
