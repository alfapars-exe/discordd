import { act, configure, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { composerKey, useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { getCachedDecryptedMessage } from '../client/crypto/keyStorage';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { push, sent, server, user, type Call } from '../../test/app';
import {
  berk,
  body,
  cem,
  conversations,
  devices,
  friendship,
  group,
  groupMessage,
  history,
  openTalk,
  page,
  press,
  text,
  toasts,
  type,
} from './testing';

// Making and using real keys takes its time.
jest.setTimeout(30_000);
configure({ asyncUtilTimeout: 8_000 });

const POST = 'POST /group-dms/g1/messages';
const unavailable = () => text('common:encryptedMessageUnavailable');
/** The server keeps what it was sent, which is ciphertext. */
const kept = (id: string) => (call: Call) =>
  [201, groupMessage(id, { ...JSON.parse(call.body), user_id: 'u1', user })] as [number, unknown];
/** The request got nowhere, and the server says so when asked later. */
const lost = (call: Call): [number, unknown] => {
  const id = JSON.parse(call.body).client_request_id;
  server.answers[`GET /group-dms/g1/send-operations/${id}`] = () => [404, 'not found'];
  return [503, 'down'];
};

function one(more: object = {}) {
  conversations([], [group(more)]);
  server.answers['GET /group-dms/g1/messages'] = history([groupMessage('m1')]);
  server.answers['POST /group-dms/g1/read'] = null;
  devices('u2', 'u3');
}
beforeEach(() => one());
const open = async () => {
  await openTalk('g1', 'group-dm');
  await screen.findByTestId('composer');
  await waitFor(() => expect(useGroupDMStore.getState().restoreStatus).toBe('ready'));
};
const say = async (words: string) => {
  await type('composer', words);
  await press('send');
};
const written = () => screen.getByTestId('composer').props.value;

describe('a group conversation', () => {
  it('sends only ciphertext, shows the words here, and is read', async () => {
    one({ unread_count: 1 });
    server.answers[POST] = kept('m2');
    await open();
    expect(await screen.findByText(unavailable())).toBeTruthy();
    await waitFor(() => expect(body('POST', '/group-dms/g1/read').message_id).toBe('m1'));
    await say('gizli söz');
    expect(await screen.findByText('gizli söz')).toBeTruthy();
    await waitFor(() => expect(written()).toBe(''));
    const posted = body('POST', '/group-dms/g1/messages');
    expect(posted).toMatchObject({ key_epoch: 1 });
    expect(JSON.parse(posted.ciphertext).length).toBeGreaterThan(0);
    expect(server.calls.some((call) => call.body.includes('gizli'))).toBe(false);
    expect(screen.queryByTestId('pending-send')).toBeNull();
  });

  it('keeps an unconfirmed message until its result is known, and never sends it as another', async () => {
    server.answers[POST] = lost;
    await open();
    await say('belirsiz');
    await screen.findByTestId('pending-send');
    expect(written()).toBe('belirsiz');
    await say('başka bir söz');
    expect(await screen.findByText(text('common:groupSendPending'))).toBeTruthy();
    expect(sent('POST', '/group-dms/g1/messages')).toHaveLength(1);

    const first = body('POST', '/group-dms/g1/messages');
    server.answers[POST] = kept('m2');
    await press('pending-check');
    await waitFor(() => expect(screen.queryByTestId('pending-send')).toBeNull());
    for (const call of sent('POST', '/group-dms/g1/messages'))
      expect(JSON.parse(call.body)).toEqual(first);
    expect(await screen.findByText('belirsiz')).toBeTruthy();
  });

  it('cancels an unconfirmed message only when the server agrees', async () => {
    server.answers[POST] = lost;
    await open();
    await say('belirsiz');
    await screen.findByTestId('pending-send');
    const { id } = useGroupDMStore.getState().pendingSends.g1!;
    const cancel = `POST /group-dms/g1/send-operations/${id}/cancel`;
    server.answers[cancel] = () => [500, 'down'];
    await press('pending-cancel');
    await press('confirm-yes');
    expect(await screen.findByTestId('group-error')).toBeTruthy();
    expect(screen.getByTestId('pending-send')).toBeTruthy();
    server.answers[cancel] = {
      operation: {
        group_id: 'g1',
        request_id: id,
        message_id: 'm2',
        file_count: 0,
        phase: 'cancelled',
        failed_indices: [],
        created_at: '2026-12-20T09:00:00Z',
        updated_at: '2026-12-20T09:00:00Z',
      },
    };
    await press('pending-cancel');
    await press('confirm-yes');
    expect(await screen.findByText(text('common:groupSendCancelled'))).toBeTruthy();
    expect(screen.queryByTestId('pending-send')).toBeNull();
  });

  it('gives files that did not arrive back to the draft', async () => {
    await open();
    const file = new File(['x'], 'plan.txt', { type: 'text/plain' });
    await act(async () =>
      useGroupDMStore.setState({
        uploadRecoveries: {
          g1: [{ id: 'r1', messageId: 'm1', files: [file], retrying: false, retryable: true }],
        },
      }),
    );
    expect(await screen.findByText('plan.txt')).toBeTruthy();
    await press('files-review');
    await waitFor(() => expect(screen.queryByTestId('failed-files')).toBeNull());
    const drafts = useComposerDraftStore.getState().drafts;
    expect(drafts[composerKey('u1', 'group', 'g1')]?.files).toEqual([file]);
  });

  it('sends files that did not arrive again, encrypted, until they do', async () => {
    const fields = jest.spyOn(FormData.prototype, 'append');
    const field = (name: string) => fields.mock.calls.filter(([key]) => key === name);
    await open();
    server.answers[POST] = () => {
      const id = field('client_request_id').at(-1)![1];
      server.answers[`GET /group-dms/g1/send-operations/${id}`] = () => [404, 'not found'];
      return [503, 'down'];
    };
    const file = new File(['gizli plan'], 'plan.txt', { type: 'text/plain' });
    await act(async () =>
      useGroupDMStore.setState({
        uploadRecoveries: {
          g1: [{ id: 'r1', messageId: 'm1', files: [file], retrying: false, retryable: true }],
        },
      }),
    );
    await press('files-again');
    await screen.findByTestId('pending-send');
    expect(screen.getByTestId('failed-files')).toBeTruthy();

    server.answers[POST] = () => [201, groupMessage('m2', { user_id: 'u1', user })];
    await press('pending-check');
    await waitFor(() => expect(screen.queryByTestId('failed-files')).toBeNull());
    expect(screen.queryByTestId('pending-send')).toBeNull();
    expect(new Set(field('client_request_id').map(([, id]) => id)).size).toBe(1);
    for (const [, sentFile] of field('files')) {
      const words = await (sentFile as unknown as File).text();
      expect(words).not.toContain('gizli');
    }
    expect(field('files').length).toBeGreaterThan(1);
    fields.mockRestore();
  });

  it('can be written in right after it was made', async () => {
    conversations([], []);
    server.answers['GET /friends'] = [friendship('f1', berk)];
    server.answers['POST /group-dms'] = group();
    server.answers[POST] = kept('m2');
    await openTalk('g1', 'group-dm');
    expect(await screen.findByText(text('common:groupUnavailable'))).toBeTruthy();
    await act(async () => void (await useGroupDMStore.getState().create('Tatil', ['u2'])));
    await waitFor(() => expect(useGroupDMStore.getState().restoreStatus).toBe('ready'));
    await screen.findByTestId('composer');
    await say('ilk söz');
    expect(await screen.findByText('ilk söz')).toBeTruthy();
  });

  it('offers to load again when the messages did not come', async () => {
    server.answers['GET /group-dms/g1/messages'] = () => [500, 'down'];
    await open();
    await screen.findByTestId('load-failed');
    server.answers['GET /group-dms/g1/messages'] = history([groupMessage('m1')]);
    await press('load-again');
    expect(await screen.findByText(unavailable())).toBeTruthy();
  });

  it('closes to someone who was removed while it was open', async () => {
    await open();
    await push('group_dm_delete', { group_id: 'g1' });
    expect(await screen.findByText(text('common:groupUnavailable'))).toBeTruthy();
    expect(screen.queryByTestId('composer')).toBeNull();
  });

  it('encrypts for the new key after a member joined', async () => {
    server.answers[POST] = kept('m2');
    await open();
    await push('group_dm_update', group({ key_epoch: 2, members: [user, berk, cem] }));
    await say('yeni anahtar');
    await waitFor(() => expect(sent('POST', '/group-dms/g1/messages')).toHaveLength(1));
    const posted = body('POST', '/group-dms/g1/messages');
    expect(posted.key_epoch).toBe(2);
    const forDevices = JSON.stringify(JSON.parse(posted.ciphertext));
    expect(forDevices).toContain('device-u3');
  });

  it('leaves out the devices of a member who was removed', async () => {
    one({ members: [user, berk, cem] });
    server.answers[POST] = kept('m2');
    await open();
    await say('üçümüze');
    await waitFor(() => expect(sent('POST', '/group-dms/g1/messages')).toHaveLength(1));
    expect(body('POST', '/group-dms/g1/messages').ciphertext).toContain('device-u3');
    await waitFor(() => expect(written()).toBe(''));

    await push('group_dm_update', group({ key_epoch: 2, members: [user, berk] }));
    server.answers[POST] = kept('m3');
    await say('ikimize');
    await waitFor(() => expect(sent('POST', '/group-dms/g1/messages')).toHaveLength(2));
    const { ciphertext, key_epoch: epoch } = body('POST', '/group-dms/g1/messages');
    expect(epoch).toBe(2);
    expect(ciphertext).toContain('device-u2');
    expect(ciphertext).not.toContain('device-u3');
  });
});

describe('the members of a group', () => {
  const details = async () => {
    await open();
    await press('open-details');
    await screen.findByTestId('member-u2');
  };

  it('are changed by the owner, who is told when it fails', async () => {
    server.answers['GET /friends'] = [friendship('f1', berk), friendship('f2', cem)];
    server.answers['POST /group-dms/g1/members'] = () => [500, 'down'];
    await details();
    await press('add-member');
    await screen.findByTestId('add-u3');
    expect(screen.queryByTestId('add-u2')).toBeNull();
    await press('add-u3');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    server.answers['POST /group-dms/g1/members'] = group({
      key_epoch: 2,
      members: [user, berk, cem],
    });
    await press('add-u3');
    expect(await screen.findByTestId('member-u3')).toBeTruthy();
    expect(page()?.name).toBe('GroupDetails');

    server.answers['DELETE /group-dms/g1/members/u2'] = group({
      key_epoch: 3,
      members: [user, cem],
    });
    await press('remove-u2');
    await press('confirm-yes');
    await waitFor(() => expect(screen.queryByTestId('member-u2')).toBeNull());
    expect(useGroupDMStore.getState().groups[0]).toMatchObject({ key_epoch: 3 });
  });

  it('are only seen by someone who does not own it, who can leave', async () => {
    one({ owner_id: 'u2' });
    server.answers['POST /group-dms/g1/leave'] = () => [500, 'down'];
    await details();
    expect(screen.queryByTestId('add-member')).toBeNull();
    expect(screen.queryByTestId('remove-u2')).toBeNull();
    await press('group-leave');
    await press('confirm-yes');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    expect(page()?.name).toBe('GroupDetails');
    server.answers['POST /group-dms/g1/leave'] = null;
    conversations([], []);
    await press('group-leave');
    await press('confirm-yes');
    await waitFor(() => expect(page()?.name).toBe('Messages'));
    expect(screen.queryByTestId('group-g1')).toBeNull();
  });
});

describe('pins and search of a group', () => {
  const answers = (call: Call): [number, unknown] => [
    200,
    call.path.includes('around=')
      ? { messages: [groupMessage('m0')], has_more: false, has_more_after: true }
      : history([groupMessage('m1')]),
  ];

  it('shows a pinned message, goes to it and unpins', async () => {
    server.answers['GET /group-dms/g1/messages'] = answers;
    server.answers['GET /group-dms/g1/pinned'] = () => [500, 'down'];
    await open();
    await press('open-details');
    await press('open-pins');
    await screen.findByText(text('chat:groupPinsLoadFailed'));
    server.answers['GET /group-dms/g1/pinned'] = { messages: [groupMessage('m0')] };
    await press('retry');
    server.answers['DELETE /group-dms/g1/messages/m0/pin'] = () => [403, 'no'];
    await press('unpin-m0');
    await waitFor(() => expect(toasts()).toContain(text('chat:groupPinUpdateFailed')));
    server.answers['DELETE /group-dms/g1/messages/m0/pin'] = { status: 'unpinned' };
    await press('unpin-m0');
    expect(await screen.findByText(text('chat:noPinnedMessages'))).toBeTruthy();
    await push('group_dm_pins_update', { group_id: 'g1' });
    await press('found-m0');
    await waitFor(() => expect(page()?.name).toBe('GroupDm'));
    expect(useGroupDMStore.getState().messages.g1.map(({ id }) => id)).toEqual(['m0']);
  });

  it('reads older messages a page at a time, also after a jump', async () => {
    // Without ciphertext there is nothing to decrypt, which would take its time.
    const from = (first: number) =>
      Array.from({ length: 50 }, (_, index) =>
        groupMessage(`m${first + index}`, { ciphertext: null }),
      );
    const newest = from(200);
    const around = from(50);
    server.answers['GET /group-dms/g1/messages'] = (call: Call) => [
      200,
      call.path.includes('around=')
        ? { messages: around, has_more: true, has_more_after: true }
        : history(call.path.includes('before=m200') ? from(190).slice(0, 10) : newest),
    ];
    server.answers['GET /group-dms/g1/pinned'] = { messages: [around[15]] };
    await open();
    const older = () =>
      sent('GET', '/group-dms/g1/messages').filter(({ path }) => path.includes('before='));
    const top = async () => {
      const [shown] = await screen.findAllByText(unavailable());
      await fireEvent(shown, 'endReached');
    };
    await top();
    await waitFor(() => expect(older()).toHaveLength(1));
    await top();
    expect(older()).toHaveLength(1);
    await press('open-details');
    await press('open-pins');
    await press('found-m65');
    await waitFor(() => expect(page()?.name).toBe('GroupDm'));
    await top();
    await waitFor(() => expect(older()).toHaveLength(2));
  });

  it('finds words on this phone without telling them to the server', async () => {
    server.answers[POST] = kept('m2');
    await open();
    await say('Deniz kenarı');
    await screen.findByText('Deniz kenarı');
    await press('open-search');
    // What is stored on the phone is found even when the conversation is not loaded.
    await act(() => useGroupDMStore.setState({ messages: {}, hasMoreByGroup: {} }));
    await type('search', 'deniz');
    expect(await screen.findByTestId('found-m2')).toBeTruthy();
    expect(screen.queryByTestId('found-m1')).toBeNull();
    await fireEvent.press(screen.getByTestId('search-older'));
    await waitFor(() => expect(screen.queryByTestId('search-older')).toBeNull());
    expect(server.calls.some((call) => /deniz/i.test(call.path + call.body))).toBe(false);
  });

  it('does not find a deleted message, nor offers to look further when all is stored', async () => {
    server.answers[POST] = kept('m2');
    await open();
    await say('Deniz kenarı');
    await screen.findByText('Deniz kenarı');
    await press('open-search');
    await type('search', 'deniz');
    await screen.findByTestId('found-m2');
    expect(screen.queryByTestId('search-older')).toBeNull();
    await push('group_dm_message_delete', { id: 'm2', group_id: 'g1' });
    await waitFor(() => expect(screen.queryByTestId('found-m2')).toBeNull());
    await type('search', 'kenar');
    expect(await screen.findByText(text('chat:noSearchResults'))).toBeTruthy();
    await waitFor(async () => expect(await getCachedDecryptedMessage('m2')).toBeNull());
  });
});
