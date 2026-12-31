import { StyleSheet } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import type { Message } from '../../../client/src/types';
import { decryptFile, encryptFile, type EncryptedFileMeta } from '../client/crypto/fileEncryption';
import { channel, message, openChannel, server, signIn } from '../../test/app';

const native = BlobUtil as unknown as {
  answer: () => { status: number; bytes: Uint8Array };
  open: { file: jest.Mock };
  fs: { read(path: string, range: object): Promise<Uint8Array> };
};
const WRITE = 0x7fffff;
const SECRET = 'yalnız bizim gördüğümüz resim';
const content = new TextEncoder().encode(SECRET);
const read = (path: string) => native.fs.read(path, { position: 0, length: 1000 });
const bytesOf = async (file: Blob) => new Uint8Array(await file.arrayBuffer());

/** The channel with one more message, which has a picture. */
async function open(secret?: EncryptedFileMeta) {
  server.encrypted = !!secret;
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: '', name: '', position: 0 },
      channels: [
        { ...channel, effective_permissions: WRITE },
        { ...channel, id: 'c2', name: 'duyuru', effective_permissions: WRITE },
      ],
    },
  ];
  await signIn();
  await openChannel();
  await act(async () =>
    useMessageStore.getState().handleMessageCreate({
      ...message('m5', secret ? 'gizli not' : ''),
      attachments: [
        {
          id: 'a1',
          filename: secret ? 'encrypted.bin' : 'kedi.png',
          file_url: '/api/uploads/a1',
          file_size: 3,
          mime_type: secret ? 'application/octet-stream' : 'image/png',
        },
      ],
      ...(secret && { encryption_version: 1, e2ee_file_keys: [secret] }),
    } as unknown as Message),
  );
}
const seal = () => encryptFile(new File([content], 'tatil.png', { type: 'image/png' }));
const choose = async (item: string) => {
  await fireEvent.press(screen.getByTestId('viewer-menu'));
  await fireEvent.press(await screen.findByTestId(item));
};

beforeEach(() => {
  native.open = { file: jest.fn(async () => {}) };
});

test('the original of a picture opens outside the app; a failure is told', async () => {
  native.answer = () => ({ status: 200, bytes: new Uint8Array([1, 2, 3]) });
  await open();
  await fireEvent.press(await screen.findByTestId('picture-kedi.png'));
  await choose('viewer-original');
  await waitFor(() =>
    expect(native.open.file).toHaveBeenCalledWith(expect.stringMatching(/kedi\.png$/), {
      mime: 'image/png',
    }),
  );
  expect([...(await read(native.open.file.mock.calls[0][0]))]).toEqual([1, 2, 3]);

  const toast = jest.spyOn(useToastStore.getState(), 'addToast');
  native.open.file.mockRejectedValueOnce(new Error('ENOAPP'));
  await choose('viewer-original');
  await waitFor(() => expect(toast).toHaveBeenCalledWith('error', expect.any(String)));
});

test('the original of an encrypted picture is the decrypted file', async () => {
  const sealed = await seal();
  const bytes = await bytesOf(sealed.encryptedBlob);
  native.answer = () => ({ status: 200, bytes });
  await open(sealed.meta);
  await fireEvent.press(await screen.findByTestId('picture-tatil.png'));
  await choose('viewer-original');
  await waitFor(() => expect(native.open.file).toHaveBeenCalled());
  const [path, { mime }] = native.open.file.mock.calls[0];
  expect(mime).toBe('image/png');
  expect(new TextDecoder().decode(await read(path))).toBe(SECRET);
});

test('a picture is enlarged with two fingers, two taps or an accessibility action', async () => {
  await open();
  await fireEvent.press(await screen.findByTestId('picture-kedi.png'));
  const stage = () => screen.getByTestId('viewer-picture');
  const scale = () => {
    const picture = stage().children[0] as unknown as { props: { style: object } };
    const { transform } = StyleSheet.flatten(picture.props.style) as {
      transform: Record<string, number>[];
    };
    return transform.find((one) => 'scale' in one)!.scale;
  };
  let time = 0;
  const touch = (...xs: number[]) => {
    time += 10;
    const touchBank = xs.map((x) => ({
      touchActive: true,
      currentTimeStamp: time,
      currentPageX: x,
      currentPageY: 0,
      previousPageX: x,
      previousPageY: 0,
    }));
    return {
      nativeEvent: { touches: xs.map((pageX) => ({ pageX, pageY: 0 })) },
      touchHistory: {
        touchBank,
        numberActiveTouches: xs.length,
        indexOfSingleActiveTouch: 0,
        mostRecentTimeStamp: time,
      },
    };
  };
  const perform = (actionName: string) =>
    fireEvent(stage(), 'accessibilityAction', { nativeEvent: { actionName } });
  const tap = async () => {
    await fireEvent(stage(), 'responderGrant', touch(5));
    await fireEvent(stage(), 'responderRelease', touch());
  };

  expect(scale()).toBe(1);
  await perform('increment');
  expect(scale()).toBe(2);
  await perform('decrement');
  expect(scale()).toBe(1);

  await fireEvent(stage(), 'responderGrant', touch(0, 100));
  await fireEvent(stage(), 'responderMove', touch(0, 100));
  await fireEvent(stage(), 'responderMove', touch(0, 300));
  expect(scale()).toBe(3);
  await fireEvent(stage(), 'responderRelease', touch());
  await perform('activate');
  expect(scale()).toBe(1);

  await tap();
  await tap();
  expect(scale()).toBe(2.5);
  await tap();
  await tap();
  expect(scale()).toBe(1);
});

test('forwarding an encrypted message encrypts its file anew and sends nothing readable', async () => {
  const sealed = await seal();
  const before = await bytesOf(sealed.encryptedBlob);
  let served: Uint8Array = before;
  native.answer = () => ({ status: 200, bytes: served });
  await open(sealed.meta);
  server.answers['POST /servers/s1/channels/c2/messages'] = {
    ...message('m9', ''),
    channel_id: 'c2',
    content: null,
    encryption_version: 1,
  };
  const { fetch } = globalThis;
  const forms: { getParts(): { fieldName: string; string?: string; uri?: string }[] }[] = [];
  globalThis.fetch = ((url: string, init?: RequestInit) => {
    if (init?.body instanceof FormData) forms.push(init.body as never);
    return fetch(url, init);
  }) as typeof fetch;
  try {
    await fireEvent(screen.getByTestId('message-row-m5'), 'longPress');
    await fireEvent.press(await screen.findByTestId('message-forward'));
    await fireEvent.press(await screen.findByTestId('forward-channel-c2'));
    // Real keys and ciphers take a while on a busy computer.
    await waitFor(() => expect(screen.queryByTestId('forward')).toBeNull(), { timeout: 15_000 });
  } finally {
    globalThis.fetch = fetch;
  }

  expect(forms).toHaveLength(1);
  const parts = forms[0]!.getParts();
  const [file] = parts.filter(({ uri }) => uri);
  served = await read(decodeURIComponent(file!.uri!.slice('file://'.length)));
  expect(Buffer.from(served).equals(Buffer.from(before))).toBe(false);

  const { e2ee_file_keys: keys } = useMessageStore
    .getState()
    .messagesByChannel.c2!.find(({ id }) => id === 'm9')!;
  const [renewed] = keys!;
  expect(renewed!.key).not.toBe(sealed.meta.key);
  expect(new TextDecoder().decode(await bytesOf(await decryptFile('/new', renewed!)))).toBe(SECRET);
  await expect(decryptFile('/new', sealed.meta)).rejects.toThrow();

  const written = JSON.stringify([parts, server.calls]) + Buffer.from(served).toString();
  for (const secret of [SECRET, 'gizli not', 'tatil.png', sealed.meta.key, renewed!.key])
    expect(written).not.toContain(secret);
  expect(parts.find(({ fieldName }) => fieldName === 'encryption_version')?.string).toBe('1');
}, 30_000);
