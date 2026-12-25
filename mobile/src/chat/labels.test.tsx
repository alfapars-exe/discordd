import { createHash } from 'node:crypto';
import type { ComponentProps } from 'react';
import { Text } from 'react-native';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react-native';
import BlobUtil from 'react-native-blob-util';
import { ChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { message, openChannel, push, sent, server, signIn, user, type Call } from '../../test/app';
import {
  berk,
  conversations,
  dm,
  dmMessage,
  friendship,
  group,
  groupMessage,
  history,
  openTalk,
} from '../dm/testing';
import { encryptFile } from '../client/crypto/fileEncryption';
import { MediaGate } from './MediaGate';
import Classifier from './NativeClassifier';

jest.mock('./NativeClassifier', () => ({ __esModule: true, default: { classify: jest.fn() } }));

const PATH = '/users/me/media-label';
const classify = Classifier!.classify as jest.Mock;
const web = BlobUtil as unknown as { answer: () => { status: number; bytes: Uint8Array } };
const CLEAN = { sexual: 0.01, disturbing: [0.01, 0.01, 0.98] };
const chunk = (type: string, content: string) => {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(content.length);
  return Buffer.concat([length, Buffer.from(type + content), Buffer.alloc(4)]);
};
const PNG = Buffer.concat([
  Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
  chunk('IHDR', 'x'.repeat(13)),
  chunk('IDAT', 'secret content'),
  chunk('IEND', ''),
]);

const VERSION = 'a'.repeat(32);
/** The account's labels on the server, by fingerprint. */
let labels: Record<string, string>;
const queryOf = ({ path }: Call) => Object.fromEntries(new URLSearchParams(path.split('?')[1]));
const asked = () => sent('GET', PATH).map(queryOf);
const print = (kind: string, channel: string, id: string, revision: string, identity: string) =>
  createHash('sha256')
    .update(JSON.stringify([kind, channel, id, revision, identity]))
    .digest('hex');
/** What the web calls the pictures of message p1. */
const OF_P1 = print('channel', 'c1', 'p1', 'original', 'p1:a1');

const defaults = web.answer;
beforeEach(() => {
  labels = {};
  web.answer = () => ({ status: 200, bytes: PNG });
  classify.mockReset().mockResolvedValue(CLEAN);
  server.answers[`GET ${PATH}`] = (call: Call) => {
    const reference = queryOf(call);
    const label = labels[reference.fingerprint!];
    return [200, { annotation: label ? { ...reference, label, version: VERSION } : null }];
  };
  const write = ({ body }: Call): [number, unknown] => {
    const { fingerprint, label } = JSON.parse(body);
    if (label) labels[fingerprint] = label;
    else delete labels[fingerprint];
    return [200, { success: true }];
  };
  server.answers[`PUT ${PATH}`] = write;
  server.answers[`DELETE ${PATH}`] = write;
});
afterEach(() => {
  web.answer = defaults;
  usePreferencesStore.setState({ data: {} });
  useE2EEStore.setState({ localDeviceId: null });
});

const file = {
  id: 'a1',
  filename: 'a.png',
  file_url: '/api/uploads/a.png',
  file_size: PNG.length,
  mime_type: 'image/png',
};
const theirs = (more: object = {}) =>
  push('message_create', {
    ...message('p1', ''),
    user_id: 'u2',
    author: { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null },
    attachments: [file],
    ...more,
  });
const enter = async () => {
  await signIn();
  await openChannel();
};
const changed = () =>
  push('media_label_changed', {
    user_id: 'u1',
    source_kind: 'channel',
    channel_id: 'c1',
    message_id: 'p1',
    revision: 'original',
    fingerprint: OF_P1,
  });
const settle = () => act(async () => new Promise((done) => setTimeout(done, 100)));
const hidden = () => expect(screen.queryByTestId('picture-a.png')).toBeNull();
const pick = async (label: string) => {
  await fireEvent.press(await screen.findByTestId('media-label'));
  await fireEvent.press(await screen.findByTestId(`media-label-${label}`));
};

test('a label wins over the classifier, whichever of the two is stricter', async () => {
  labels[OF_P1] = 'sexual';
  await enter();
  await theirs();
  expect(await screen.findByText(/^Kendi etiketinize .* gizlendi/)).toBeTruthy();
  await settle();
  hidden();
  expect(classify).not.toHaveBeenCalled();

  classify.mockResolvedValue({ ...CLEAN, sexual: 0.9 });
  labels[OF_P1] = 'ordinary';
  await changed();
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  expect(classify).not.toHaveBeenCalled();
});

test('each kind of label follows its own setting', async () => {
  labels[OF_P1] = 'sexual';
  await enter();
  await act(async () =>
    usePreferencesStore.setState((s) => ({
      data: {
        ...s.data,
        privacy: { sensitiveMedia: { channels: 'show' }, disturbingMedia: { channels: 'block' } },
      },
    })),
  );
  await theirs();
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  for (const label of ['disturbing', 'both']) {
    labels[OF_P1] = label;
    await changed();
    expect(await screen.findByText(/^Kendi etiketinize .* engellendi/)).toBeTruthy();
    hidden();
    expect(screen.queryByTestId('reveal-media')).toBeNull();
  }
});

test('nothing is cleared before the label is known, nor when it cannot be read', async () => {
  let answer!: () => void;
  const { fetch } = globalThis;
  globalThis.fetch = (async (url: string, init?: RequestInit) => {
    if (String(url).includes('media-label')) await new Promise<void>((done) => (answer = done));
    return fetch(url, init);
  }) as typeof fetch;
  try {
    await enter();
    await theirs();
    await waitFor(() => expect(answer).toBeDefined());
    await settle();
    hidden();
    expect(classify).not.toHaveBeenCalled();
    await act(async () => answer());
    expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  } finally {
    globalThis.fetch = fetch;
  }

  server.answers[`GET ${PATH}`] = () => [500, 'down'];
  await changed();
  await settle();
  hidden();
  await fireEvent.press(screen.getByTestId('media-label'));
  server.answers[`GET ${PATH}`] = { annotation: null };
  await fireEvent.press(await screen.findByTestId('media-label-again'));
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
});

test('an answer about something else clears nothing', async () => {
  server.answers[`GET ${PATH}`] = (call: Call) => [
    200,
    { annotation: { ...queryOf(call), message_id: 'p2', label: 'ordinary', version: VERSION } },
  ];
  await enter();
  await theirs();
  await waitFor(() => expect(asked()).toHaveLength(1));
  await settle();
  hidden();
  expect(classify).not.toHaveBeenCalled();
});

test('a label is chosen, changed with the version seen, and removed', async () => {
  await enter();
  await theirs();
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  await pick('disturbing');
  await waitFor(() => expect(labels[OF_P1]).toBe('disturbing'));
  await waitFor(hidden);
  const reference = {
    source_kind: 'channel',
    channel_id: 'c1',
    message_id: 'p1',
    revision: 'original',
    fingerprint: OF_P1,
  };
  expect(JSON.parse(sent('PUT', PATH)[0]!.body)).toEqual({
    ...reference,
    label: 'disturbing',
    expected_version: '',
  });
  await waitFor(() =>
    expect(screen.getByTestId('media-label-disturbing').props.accessibilityState.selected).toBe(
      true,
    ),
  );
  await waitFor(() =>
    expect(screen.getByTestId('media-label-none').props.accessibilityState.disabled).toBeFalsy(),
  );
  await fireEvent.press(screen.getByTestId('media-label-none'));
  await waitFor(() => expect(sent('DELETE', PATH)).toHaveLength(1));
  expect(JSON.parse(sent('DELETE', PATH)[0]!.body)).toEqual({
    ...reference,
    expected_version: VERSION,
  });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
});

test('a label that changed elsewhere meanwhile is not overwritten', async () => {
  await enter();
  await theirs();
  await screen.findByTestId('picture-a.png');
  server.answers[`PUT ${PATH}`] = () => [409, 'changed'];
  const { fetch } = globalThis;
  globalThis.fetch = (async (url: string, init?: RequestInit) =>
    init?.method === 'PUT'
      ? new Response(JSON.stringify({ success: false, error: 'changed', code: 'CONFLICT' }), {
          status: 409,
          headers: { 'Content-Type': 'application/json' },
        })
      : fetch(url, init)) as typeof fetch;
  try {
    await pick('ordinary');
    expect(await screen.findByText(/^Bu etiket başka bir oturumda değişti/)).toBeTruthy();
  } finally {
    globalThis.fetch = fetch;
  }
  hidden();
  labels[OF_P1] = 'both';
  await fireEvent.press(screen.getByTestId('media-label-again'));
  await waitFor(() =>
    expect(screen.getByTestId('media-label-both').props.accessibilityState.selected).toBe(true),
  );
  hidden();
});

test('a change on another device hides the picture and closes it in the viewer', async () => {
  await enter();
  await theirs();
  await fireEvent.press(await screen.findByTestId('picture-a.png'));
  expect(await screen.findByTestId('viewer-picture')).toBeTruthy();
  labels[OF_P1] = 'sexual';
  await changed();
  await waitFor(() => expect(screen.queryByTestId('viewer-picture')).toBeNull());
  hidden();
  await screen.findByText(/^Kendi etiketinize .* gizlendi/);
  await fireEvent.press(screen.getByTestId('reveal-media'));
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  // What was revealed is hidden again once the label changes.
  labels[OF_P1] = 'both';
  await changed();
  await settle();
  hidden();
});

/** Holds back the answers about labels until they are let go, one by one. */
function holdAnswers() {
  const held: (() => void)[] = [];
  const { fetch } = globalThis;
  globalThis.fetch = (async (url: string, init?: RequestInit) => {
    const answer = await fetch(url, init);
    if (String(url).includes('media-label')) await new Promise<void>((done) => held.push(done));
    return answer;
  }) as typeof fetch;
  return { held, restore: () => void (globalThis.fetch = fetch) };
}

test('an answer for what was the device before is dropped', async () => {
  labels[OF_P1] = 'ordinary';
  await enter();
  const { held, restore } = holdAnswers();
  try {
    await theirs();
    await waitFor(() => expect(held).toHaveLength(1));
    labels = { [OF_P1]: 'sexual' };
    await act(async () => useE2EEStore.setState({ localDeviceId: 'other' }));
    await waitFor(() => expect(held).toHaveLength(2));
    await act(async () => held[0]!());
    await settle();
    hidden();
    await act(async () => held[1]!());
    expect(await screen.findByText(/^Kendi etiketinize .* gizlendi/)).toBeTruthy();
    hidden();
  } finally {
    restore();
  }
});

test('the label of one account says nothing to the next', async () => {
  labels[OF_P1] = 'ordinary';
  await signIn();
  const as = (id: string) =>
    act(async () => useAuthStore.setState({ user: { ...user, id } as never }));
  const context = { channelId: 'c1' } as ComponentProps<typeof ChatContext.Provider>['value'];
  await render(
    <ChatContext.Provider value={context}>
      <MediaGate
        message={{ ...message('p1', ''), user_id: 'u2' } as unknown as ChatMessage}
        kind="channel"
        identity="p1:a1"
      >
        {(shown) => <Text>{shown ? 'shown' : 'hidden'}</Text>}
      </MediaGate>
    </ChatContext.Provider>,
  );
  expect(await screen.findByText('shown')).toBeTruthy();
  const { held, restore } = holdAnswers();
  try {
    await as('u3');
    await waitFor(() => expect(held).toHaveLength(1));
    expect(screen.getByText('hidden')).toBeTruthy();
    // The account changes again: what u3 called it must not reach u4.
    labels = {};
    await as('u4');
    await waitFor(() => expect(held).toHaveLength(2));
    await act(async () => held.forEach((answer) => answer()));
    await settle();
    expect(screen.getByText('hidden')).toBeTruthy();
  } finally {
    restore();
  }
});

test('the pictures of a message have the names the web gives them, each its own', async () => {
  const emoji = 'e'.repeat(16);
  const url = 'https://example.com/page';
  const content = `bak <:kedi:${emoji}> ${url}`;
  const edited_at = '2026-12-25T10:00:00Z';
  const reaction = `<:${emoji}>`;
  await enter();
  await theirs({
    content,
    edited_at,
    reactions: [{ emoji: reaction, count: 2, users: ['u9', 'u2'] }],
  });
  const media = [{ url: `/api/uploads/emojis/${emoji}.png`, mimeType: 'image/png' }];
  const of = (identity: string) => print('channel', 'c1', 'p1', edited_at, identity);
  const expected = [
    of('p1:a1'),
    of(JSON.stringify(['channel', 'c1', 'p1', 'body', media])),
    of(`p1:${url}`),
    of(
      JSON.stringify(['channel', 'c1', 'p1', 'reaction', reaction, ['u2', 'u9'], 2, ['channels']]),
    ),
  ];
  await waitFor(() =>
    expect(new Set(asked().map(({ fingerprint }) => fingerprint))).toEqual(new Set(expected)),
  );
  // A link is never cleared by the classifier, and holds back nothing else.
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  expect(screen.queryByTestId('link-card')).toBeNull();
  // The label of a reaction is behind a long press.
  const row = within(screen.getByTestId('message-row-p1'));
  await fireEvent(row.getByTestId(/^reaction-/), 'longPress');
  await fireEvent.press(await screen.findByTestId('media-label-sexual'));
  await waitFor(() => expect(labels).toEqual({ [expected[3]!]: 'sexual' }));
});

test("one's own pictures have no label, and neither do the reactions to them", async () => {
  await enter();
  await theirs({
    user_id: 'u1',
    author: user,
    reactions: [{ emoji: `<:${'e'.repeat(16)}>`, count: 1, users: ['u2'] }],
  });
  expect(await screen.findByTestId('picture-a.png')).toBeTruthy();
  await settle();
  expect(asked()).toEqual([]);
  expect(screen.queryByTestId('media-label')).toBeNull();
});

test('of an encrypted picture the server learns only where it is and what it was called', async () => {
  useE2EEStore.setState({ localDeviceId: 'phone' });
  const { encryptedBlob, meta } = await encryptFile(
    new File([PNG], 'a.png', { type: 'image/png' }),
  );
  const sealed = new Uint8Array(await encryptedBlob.arrayBuffer());
  web.answer = () => ({ status: 200, bytes: sealed });
  await enter();
  await act(async () => useE2EEStore.setState({ localDeviceId: 'phone' }));
  await theirs({
    encryption_version: 1,
    content: 'gizli not',
    e2ee_file_keys: [meta],
    attachments: [{ ...file, filename: 'encrypted.bin', mime_type: 'application/octet-stream' }],
  });
  await screen.findByTestId('picture-a.png');
  await pick('both');
  await waitFor(() => expect(labels[OF_P1]).toBe('both'));
  const calls = server.calls.filter(({ path }) => path.startsWith(PATH));
  for (const call of calls.filter(({ method }) => method === 'GET'))
    expect(Object.keys(queryOf(call)).sort()).toEqual([
      'channel_id',
      'fingerprint',
      'message_id',
      'revision',
      'source_kind',
    ]);
  const written = JSON.stringify(calls);
  for (const secret of ['gizli', 'a.png', 'secret content', meta.key, meta.digest!, 'uploads'])
    expect(written).not.toContain(secret);
});

test('in a group each picture is its own, also in the viewer', async () => {
  const picture = (id: string) => ({
    id,
    group_message_id: 'p1',
    filename: 'encrypted.bin',
    file_url: `/api/uploads/${id}.bin`,
    file_size: 1,
    mime_type: 'application/octet-stream',
    created_at: '2026-12-20T09:00:00Z',
  });
  const { encryptedBlob, meta } = await encryptFile(
    new File([PNG], 'bir.png', { type: 'image/png' }),
  );
  const sealed = new Uint8Array(await encryptedBlob.arrayBuffer());
  web.answer = () => ({ status: 200, bytes: sealed });
  const [first, second] = ['a1', 'a2'].map((id) =>
    print('group', 'g1', 'p1', 'original', `g1:p1:${id}`),
  );
  labels = { [first!]: 'ordinary', [second!]: 'both' };
  conversations([], [group()]);
  server.answers['GET /group-dms/g1/messages'] = history([]);
  await openTalk('g1', 'group-dm');
  await screen.findByTestId('composer');
  await waitFor(() => expect(useGroupDMStore.getState().restoreStatus).toBe('ready'));
  const url = 'https://example.com/page';
  await act(async () =>
    useGroupDMStore.setState({
      messages: {
        g1: [
          groupMessage('p1', {
            content: url,
            attachments: [picture('a1'), picture('a2')],
            e2ee_file_keys: [meta, { ...meta, filename: 'iki.png' }],
            reactions: [{ emoji: `<:${'e'.repeat(16)}>`, count: 1, users: ['u2'] }],
          }),
        ] as never,
      },
    }),
  );
  await fireEvent.press(await screen.findByTestId('picture-bir.png'));
  expect(await screen.findByTestId('viewer-picture')).toBeTruthy();
  expect(screen.queryByTestId('picture-iki.png')).toBeNull();
  // One picture to look at, so nothing to go on to.
  expect(screen.queryByTestId('viewer-next')).toBeNull();
  expect(screen.queryByText('1 / 2')).toBeNull();
  // The web has no link cards in groups and shows reactions as text: no labels for those.
  expect(new Set(asked().map(({ fingerprint }) => fingerprint))).toEqual(new Set([first, second]));
  expect(screen.queryByTestId('link-card')).toBeNull();
});

test('in a direct chat a picture and a reaction have the names the web gives them', async () => {
  const reaction = `<a:${'e'.repeat(16)}>`;
  conversations([dm('d2', berk)]);
  server.answers['GET /friends'] = [friendship('f1', berk)];
  server.answers['GET /dms/d2/messages'] = history([
    dmMessage('p1', 'd2', '', {
      attachments: [file],
      reactions: [{ emoji: reaction, count: 1, users: ['u2'] }],
    }),
  ]);
  await openTalk('d2');
  await screen.findByTestId('message-row-p1');
  await act(async () =>
    usePreferencesStore.setState((s) => ({
      data: { ...s.data, privacy: { sensitiveMedia: { friendDMs: 'blur' } } },
    })),
  );
  const expected = [
    print('dm', 'd2', 'p1', 'original', 'p1:a1'),
    print(
      'dm',
      'd2',
      'p1',
      'original',
      JSON.stringify(['dm', 'd2', 'p1', 'reaction', reaction, ['u2'], 1, ['friendDMs']]),
    ),
  ];
  await waitFor(() =>
    expect(asked().map(({ fingerprint }) => fingerprint)).toEqual(expect.arrayContaining(expected)),
  );
  expect(asked().every(({ source_kind }) => source_kind === 'dm')).toBe(true);
});
