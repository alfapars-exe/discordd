import { act, screen, waitFor, within } from '@testing-library/react-native';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { useCosmeticsStore } from '../../../client/src/stores/cosmeticsStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import type { CosmeticSlots } from '../../../client/src/types/cosmetics';
import { sent, server, signIn, user } from '../../test/app';
import { navigation } from '../navigation';
import {
  berk,
  body,
  cem,
  conversations,
  dm,
  friendship,
  group,
  hold,
  page,
  person,
  press,
  text,
  toasts,
  type,
} from './testing';

beforeEach(() => {
  conversations(
    [dm('d2', berk, { unread_count: 3 }), dm('d3', cem, { is_muted: true })],
    [group({ unread_count: 2 })],
  );
  server.answers['GET /friends'] = [friendship('f2', berk), friendship('f3', cem)];
  server.answers['GET /friends/requests'] = { incoming: [], outgoing: [] };
});

async function openList() {
  await signIn();
  await press('tab-messages');
  await screen.findByTestId('my-notes');
}

describe('the list of conversations', () => {
  it('has the notes, the groups and the people, and finds one by name', async () => {
    await openList();
    expect(await screen.findByTestId('group-g1')).toBeTruthy();
    expect(await screen.findByTestId('dm-d2')).toBeTruthy();
    expect(screen.getByText('3')).toBeTruthy();
    await type('conversation-search', 'BERK');
    expect(screen.getByTestId('dm-d2')).toBeTruthy();
    expect(screen.queryByTestId('dm-d3')).toBeNull();
    expect(screen.queryByTestId('group-g1')).toBeNull();
    await type('conversation-search', 'yok');
    expect(screen.getByText(text('common:noResults'))).toBeTruthy();
  });

  it('shows the frame and the plate a person wears, the plate only once accepted', async () => {
    const wears = {
      avatar_frame: {
        item_id: 'f',
        format: 'svg',
        animated: true,
        asset: { v: 1, frame: 'aurora' },
      },
      nameplate: {
        item_id: 'p',
        format: 'css',
        animated: false,
        asset: { v: 1, stops: ['#112233', '#445566'], angle: 90, pattern: 'none' },
      },
    } as CosmeticSlots;
    conversations([dm('d2', berk), dm('d3', cem, { status: 'pending', initiated_by: 'u1' })]);
    await openList();
    await screen.findByTestId('dm-d3');
    await act(async () => useCosmeticsStore.setState({ global: { u2: wears, u3: wears } }));
    const accepted = within(screen.getByTestId('dm-d2'));
    const waiting = within(screen.getByTestId('dm-d3'));
    expect(accepted.getByTestId('frame')).toBeTruthy();
    expect(accepted.getByTestId('nameplate')).toBeTruthy();
    expect(waiting.getByTestId('frame')).toBeTruthy();
    expect(waiting.queryByTestId('nameplate')).toBeNull();
  });

  it('keeps requests of others out of the list, behind a row to the inbox', async () => {
    conversations([
      dm('d2', berk, { status: 'pending', initiated_by: 'u2' }),
      dm('d3', cem, { status: 'pending', initiated_by: 'u1' }),
    ]);
    await openList();
    expect(await screen.findByTestId('dm-d3')).toBeTruthy();
    expect(screen.queryByTestId('dm-d2')).toBeNull();
    await press('message-requests');
    await waitFor(() => expect(page()?.name).toBe('Inbox'));
  });

  it('says when it cannot be loaded and tries again', async () => {
    let broken = true;
    server.answers['GET /dms'] = () => (broken ? [500, 'down'] : [200, [dm('d2', berk)]]);
    server.answers['GET /group-dms'] = { group_dms: [] };
    await openList();
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    expect(await screen.findByTestId('dm-d2')).toBeTruthy();
  });

  it('makes the notes to oneself when they are first opened', async () => {
    server.answers['POST /dms/self'] = dm('d1', user);
    await openList();
    await press('my-notes');
    await waitFor(() => expect(page()).toMatchObject({ name: 'Dm', params: { channelId: 'd1' } }));
  });
});

describe('the menu of a conversation', () => {
  it('pins, mutes for a time and hides', async () => {
    await openList();
    await hold('dm-d2');
    await press('dm-pin');
    await waitFor(() => expect(sent('POST', '/dms/channels/d2/pin-conversation')).toHaveLength(1));
    await hold('dm-d2');
    await press('dm-mute');
    await press('mute-8h');
    await waitFor(() => expect(body('POST', '/dms/channels/d2/mute')).toEqual({ duration: '8h' }));
    await hold('dm-d2');
    await press('dm-close');
    await waitFor(() => expect(screen.queryByTestId('dm-d2')).toBeNull());
  });

  it('marks as read', async () => {
    await openList();
    await hold('dm-d2');
    await press('dm-read');
    await waitFor(() => expect(useDMStore.getState().dmUnreadCounts.d2).toBeUndefined());
    expect(screen.queryByText('3')).toBeNull();
  });

  it('says so when the server refuses', async () => {
    server.answers['POST /dms/channels/d2/pin-conversation'] = () => [500, 'down'];
    await openList();
    await hold('dm-d2');
    await press('dm-pin');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    expect(useDMStore.getState().channels.find((c) => c.id === 'd2')?.is_pinned).toBe(false);
  });

  it('blocks only after asking', async () => {
    await openList();
    await hold('dm-d2');
    await press('dm-block');
    await press('confirm-yes');
    await waitFor(() => expect(useBlockStore.getState().blockedUserIds).toContain('u2'));
    await hold('dm-d2');
    expect(await screen.findByText(text('dm:unblockUser'))).toBeTruthy();
  });

  it('mutes a group', async () => {
    server.answers['PATCH /group-dms/g1/settings'] = { is_muted: true, revision: 1 };
    await openList();
    await hold('group-g1');
    await press('group-mute');
    await waitFor(() => expect(sent('PATCH', '/group-dms/g1/settings')).toHaveLength(1));
  });
});

describe('a new conversation', () => {
  it('begins with the words that go with a friend request', async () => {
    const request = { ...friendship('f4', person('u4', 'deniz')), status: 'pending' };
    server.answers['POST /friends/requests'] = request;
    server.answers['POST /dms'] = dm('d4', person('u4', 'deniz'));
    await openList();
    await press('open-friends');
    await press('friends-add');
    await type('add-friend-name', 'deniz');
    await type('add-friend-intro', 'Merhaba, ben Ada');
    await press('add-friend-send');
    await waitFor(() => expect(sent('POST', '/dms/d4/messages')).toHaveLength(1));
    expect(body('POST', '/friends/requests')).toEqual({ username: 'deniz' });
    expect(body('POST', '/dms/d4/messages')).toMatchObject({ content: 'Merhaba, ben Ada' });
  });

  it('opens the one with a friend in place of the page', async () => {
    server.answers['POST /dms'] = dm('d3', cem);
    await openList();
    await press('new-conversation');
    await press('choose-u3');
    await waitFor(() => expect(page()).toMatchObject({ name: 'Dm', params: { channelId: 'd3' } }));
    await act(async () => navigation.goBack());
    expect(page()?.name).toBe('Messages');
  });

  it('says when the friend cannot be written to', async () => {
    server.answers['POST /dms'] = () => [403, 'dm not allowed'];
    await openList();
    await press('new-conversation');
    await press('choose-u3');
    await waitFor(() => expect(toasts()).toContain(text('common:dmOpenFailed')));
    expect(page()?.name).toBe('NewConversation');
  });

  it('makes a group of the chosen friends', async () => {
    server.answers['POST /group-dms'] = group({
      id: 'g2',
      name: 'Oyun',
      members: [user, berk, cem],
    });
    await openList();
    await press('new-conversation');
    await press('conversation-kind-group');
    await type('group-name', ' Oyun ');
    expect(screen.getByTestId('create-group')).toBeDisabled();
    await press('choose-u2');
    await press('choose-u3');
    await press('create-group');
    await waitFor(() =>
      expect(page()).toMatchObject({ name: 'GroupDm', params: { channelId: 'g2' } }),
    );
    expect(body('POST', '/group-dms')).toEqual({ name: 'Oyun', user_ids: ['u2', 'u3'] });
  });

  it('takes nine friends at most and keeps what was chosen when it fails', async () => {
    const many = Array.from({ length: 10 }, (_, i) => person(`p${i}`, `kisi${i}`) as typeof berk);
    server.answers['GET /friends'] = many.map((who) => friendship(`f-${who.id}`, who));
    server.answers['POST /group-dms'] = () => [500, 'down'];
    await openList();
    await press('new-conversation');
    await press('conversation-kind-group');
    await type('group-name', 'Kalabalık');
    for (const who of many.slice(0, 9)) await press(`choose-${who.id}`);
    expect(screen.getByTestId('choose-p9')).toBeDisabled();
    await press('create-group');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    expect(screen.getByText('9/9')).toBeTruthy();
    expect(useGroupDMStore.getState().groups).toHaveLength(1);
  });
});
