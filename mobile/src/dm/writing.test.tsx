import { act, configure, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { composerKey, useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { sent, server, user, type Call } from '../../test/app';
import {
  berk,
  body,
  cem,
  conversations,
  devices,
  dm,
  group,
  groupMessage,
  history,
  openTalk,
  page,
  press,
  type,
} from './testing';

// Making and using real keys takes its time.
jest.setTimeout(30_000);
configure({ asyncUtilTimeout: 8_000 });

const POST = 'POST /group-dms/g1/messages';
/** The server keeps what it was sent, which is ciphertext. */
const kept = (id: string) => (call: Call) =>
  [201, groupMessage(id, { ...JSON.parse(call.body), user_id: 'u1', user })] as [number, unknown];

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

const choose = async (id: string, action: string) => {
  await fireEvent(await screen.findByTestId(`message-row-${id}`), 'longPress');
  await press(`message-${action}`);
};
it('replies, reports, reacts and pins', async () => {
  server.answers[POST] = kept('m2');
  server.answers['PATCH /group-dms/g1/messages/m2'] = (call: Call) => [
    200,
    groupMessage('m2', {
      ...JSON.parse(call.body),
      user_id: 'u1',
      user,
      edited_at: '2026-12-20T10:00:00Z',
    }),
  ];
  server.answers['DELETE /group-dms/g1/messages/m2'] = null;
  server.answers['POST /group-dms/g1/messages/m1/pin'] = { status: 'pinned' };
  server.answers['POST /group-dms/g1/messages/m1/reactions'] = { status: 'added' };
  await open();
  await choose('m1', 'reply');
  await screen.findByTestId('cancel-reply');
  await say('ilk hali');
  await screen.findByText('ilk hali');
  expect(body('POST', '/group-dms/g1/messages').reply_to_id).toBe('m1');
  await choose('m1', 'pin');
  await waitFor(() => expect(sent('POST', '/group-dms/g1/messages/m1/pin')).toHaveLength(1));
  await fireEvent(await screen.findByTestId('message-row-m1'), 'longPress');
  await screen.findByTestId('message-report');
  for (const id of ['thread', 'copy-link', 'save', 'reminder', 'applications', 'edit'])
    expect(screen.queryByTestId(`message-${id}`)).toBeNull();
  await press('message-report');
  await act(async () => void useGroupDMStore.getState().toggleReaction('g1', 'm1', '👍'));
  expect(sent('POST', '/group-dms/g1/messages/m1/reactions')).toHaveLength(1);
}, 60000);
it('edits and deletes', async () => {
  server.answers[POST] = kept('m2');
  server.answers['PATCH /group-dms/g1/messages/m2'] = (call: Call) => [
    200,
    groupMessage('m2', {
      ...JSON.parse(call.body),
      user_id: 'u1',
      user,
      edited_at: '2026-12-20T10:00:00Z',
    }),
  ];
  server.answers['DELETE /group-dms/g1/messages/m2'] = null;
  await open();
  await say('ilk hali');
  await screen.findByText('ilk hali');
  await choose('m2', 'edit');
  await screen.findByTestId('cancel-edit');
  await say('ikinci hali');
  await waitFor(() => expect(sent('PATCH', '/group-dms/g1/messages/m2')).toHaveLength(1));
  await screen.findByText(/ikinci hali/);
  expect(server.calls.some((call) => /hali/.test(call.body))).toBe(false);
  await choose('m2', 'delete');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('message-row-m2')).toBeNull());
}, 60000);
it('sends a file encrypted', async () => {
  server.answers[POST] = () => [201, groupMessage('m3', { user_id: 'u1', user })];
  await open();
  await act(async () =>
    useComposerDraftStore.getState().patch(composerKey('u1', 'group', 'g1'), {
      files: [new File(['gizli icerik'], 'plan.txt', { type: 'text/plain' })],
    }),
  );
  await press('send');
  await waitFor(() => expect(sent('POST', '/group-dms/g1/messages')).toHaveLength(1));
  await waitFor(() =>
    expect(
      useComposerDraftStore.getState().drafts[composerKey('u1', 'group', 'g1')]?.files ?? [],
    ).toEqual([]),
  );
  expect(screen.queryByTestId('group-error')).toBeNull();
}, 60000);

it('keeps what was being written, for that conversation only', async () => {
  conversations([dm('d2', berk), dm('d3', cem)]);
  server.answers['GET /dms/d3/messages'] = history([]);
  await openTalk('d2');
  await type('composer', 'yarım kalan');
  const go = (id: string) => act(async () => useUIStore.getState().openTab(id, 'dm', 'Sohbet'));
  await go('d3');
  await waitFor(() => expect(page()).toMatchObject({ params: { channelId: 'd3' } }));
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
  await go('d2');
  await waitFor(() => expect(page()).toMatchObject({ params: { channelId: 'd2' } }));
  await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe('yarım kalan'));
  expect(server.calls.some((call) => call.body.includes('yarım'))).toBe(false);
});
