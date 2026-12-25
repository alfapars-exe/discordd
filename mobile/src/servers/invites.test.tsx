import Clipboard from '@react-native-clipboard/clipboard';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { getInviteUrl } from '../../../client/src/utils/constants';
import { Permissions } from '../../../client/src/utils/permissions';
import { channel, sent, server, signIn } from '../../test/app';
import { be, body, text, visit, visitSection } from './testing';

const day = 86_400_000;
const invite = (code: string, more: object = {}) => ({
  code,
  server_id: 's1',
  created_by: 'u1',
  max_uses: 0,
  uses: 0,
  created_at: new Date().toISOString(),
  expires_at: new Date(Date.now() + 7 * day).toISOString(),
  creator_username: 'ada',
  creator_display_name: 'Ada',
  ...more,
});
const friend = (id: string, username: string, display_name: string) => ({
  id: `f-${id}`,
  status: 'accepted',
  created_at: '2026-01-01T00:00:00Z',
  user_id: id,
  username,
  display_name,
  avatar_url: null,
  user_status: 'online',
  user_custom_status: null,
});
const dm = (id: string, other: string) => ({
  id,
  user1_id: 'u1',
  user2_id: other,
  other_user: { id: other, username: other, display_name: null, avatar_url: null },
  e2ee_enabled: false,
  is_pinned: false,
  is_muted: false,
  status: 'accepted',
  created_at: '2026-01-01T00:00:00Z',
});

function friends() {
  be(Permissions.ManageInvites);
  server.answers['GET /friends'] = [friend('u2', 'grace', 'Grace'), friend('u3', 'alan', 'Alan')];
  server.answers['GET /servers/s1/invites'] = [];
  server.answers['POST /servers/s1/invites'] = ({ body: raw }: { body: string }) => {
    const { max_uses, channel_id } = JSON.parse(raw);
    return [201, invite(max_uses ? `kisa${max_uses}` : 'hafta', { max_uses, channel_id })];
  };
  server.answers['POST /dms'] = ({ body: raw }: { body: string }) => {
    const { user_id } = JSON.parse(raw);
    return [201, dm(`d-${user_id}`, user_id)];
  };
}

test('joins with a pasted link; a wrong code is refused', async () => {
  let known = false;
  server.answers['POST /servers/join'] = () =>
    known ? [200, { id: 's2', name: 'Yeni', icon_url: null }] : [404, 'not found'];
  await signIn();
  await fireEvent.press(await screen.findByTestId('add-server'));
  await fireEvent.changeText(await screen.findByTestId('invite-code'), 'yanlis');
  await fireEvent.press(screen.getByTestId('join'));
  expect(await screen.findByText(text('servers:invalidInviteCode'))).toBeTruthy();
  known = true;
  await fireEvent.changeText(screen.getByTestId('invite-code'), getInviteUrl('abc'));
  await fireEvent.press(screen.getByTestId('join'));
  expect(await screen.findByTestId('server-s2')).toBeTruthy();
  expect(body(sent('POST', '/servers/join')[1])).toEqual({ invite_code: 'abc' });
});

test('an invite link shows the server before joining', async () => {
  server.answers['GET /invites/abc/preview'] = {
    server_name: 'Yeni',
    server_icon_url: null,
    member_count: 4,
  };
  server.answers['POST /servers/join'] = { id: 's2', name: 'Yeni', icon_url: null };
  await visit('Invite', { code: 'abc' });
  expect(await screen.findByText('Yeni')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('accept-invite'));
  expect(await screen.findByTestId('server-s2')).toBeTruthy();
});

test('an expired invite link says so', async () => {
  server.answers['GET /invites/abc/preview'] = () => [404, 'not found'];
  await visit('Invite', { code: 'abc' });
  expect(await screen.findByText(text('servers:inviteExpired'))).toBeTruthy();
  expect(screen.queryByTestId('accept-invite')).toBeNull();
});

test('sends friends the shown link, and again only to whom it did not reach', async () => {
  friends();
  server.answers['POST /dms/d-u2/messages'] = { id: 'x1', dm_channel_id: 'd-u2' };
  server.answers['POST /dms/d-u3/messages'] = () => [403, 'blocked'];
  await visit('InviteFriends', { serverId: 's1' });
  const url = getInviteUrl('hafta');
  expect(await screen.findByText(url)).toBeTruthy();
  expect(body(sent('POST', '/servers/s1/invites')[0])).toMatchObject({
    max_uses: 0,
    expires_in: 10080,
  });
  await fireEvent.press(screen.getByTestId('copy-invite'));
  await waitFor(() => expect(Clipboard.setString).toHaveBeenCalledWith(url));
  expect(await screen.findByText(text('servers:inviteLinkCopied'))).toBeTruthy();

  await fireEvent.press(await screen.findByTestId('select-all'));
  await fireEvent.press(screen.getByTestId('send-invites'));
  await waitFor(() =>
    expect(screen.getByTestId('invite-alan')).toHaveTextContent(text('servers:retryInvite')),
  );
  expect(screen.getByTestId('invite-grace')).toHaveTextContent(text('servers:inviteSent'));
  expect(screen.getByTestId('invite-grace')).toBeDisabled();

  server.answers['POST /dms/d-u3/messages'] = { id: 'x2', dm_channel_id: 'd-u3' };
  await fireEvent.press(screen.getByTestId('invite-alan'));
  await waitFor(() =>
    expect(screen.getByTestId('invite-alan')).toHaveTextContent(text('servers:inviteSent')),
  );
  expect(sent('POST', '/dms/d-u2/messages')).toHaveLength(1);
  expect(sent('POST', '/servers/s1/invites')).toHaveLength(1);
  for (const id of ['u2', 'u3'])
    expect(sent('POST', `/dms/d-${id}/messages`).at(-1)?.body).toContain(url);
});

test('another limit or channel makes another link, with a warning for a private channel', async () => {
  friends();
  server.answers['GET /servers/s1/channels/c1/permissions'] = [
    { channel_id: 'c1', role_id: 'r1', allow: 0, deny: Permissions.ViewChannel },
  ];
  await visit('InviteFriends', { serverId: 's1' });
  expect(await screen.findByText(getInviteUrl('hafta'))).toBeTruthy();
  await fireEvent.press(screen.getByTestId('invite-uses'));
  await fireEvent.press(await screen.findByTestId('invite-uses-5'));
  expect(screen.queryByText(getInviteUrl('hafta'))).toBeNull();
  await fireEvent.press(screen.getByTestId('invite-target'));
  await fireEvent.press(await screen.findByTestId('invite-target-c1'));
  expect(await screen.findByTestId('private-warning')).toHaveTextContent(
    text('servers:invitePrivateChannelWarning', { channel: channel.name }),
  );
  await fireEvent.press(screen.getByTestId('copy-invite'));
  expect(await screen.findByText(getInviteUrl('kisa5'))).toBeTruthy();
  expect(body(sent('POST', '/servers/s1/invites')[1])).toMatchObject({
    max_uses: 5,
    channel_id: 'c1',
  });
});

test('a slow answer neither changes the shown link nor sends it twice', async () => {
  friends();
  server.answers['POST /dms/d-u2/messages'] = { id: 'x1', dm_channel_id: 'd-u2' };
  server.answers['POST /dms/d-u3/messages'] = { id: 'x2', dm_channel_id: 'd-u3' };
  const quick = globalThis.fetch;
  const waiting: (() => void)[] = [];
  let slow = (url: string, init?: RequestInit) =>
    url.endsWith('/servers/s1/invites') && String(init?.body).includes('"max_uses":0');
  globalThis.fetch = (async (url: string, init?: RequestInit) => {
    if (slow(url, init)) await new Promise<void>((done) => waiting.push(done));
    return quick(url, init);
  }) as typeof fetch;
  const answer = () => act(async () => waiting.splice(0).forEach((done) => done()));
  try {
    await visit('InviteFriends', { serverId: 's1' });
    await waitFor(() => expect(waiting).toHaveLength(1));
    await fireEvent.press(screen.getByTestId('invite-uses'));
    await fireEvent.press(await screen.findByTestId('invite-uses-5'));
    await fireEvent.press(screen.getByTestId('copy-invite'));
    expect(await screen.findByText(getInviteUrl('kisa5'))).toBeTruthy();
    await answer();
    expect(screen.getByTestId('invite-link')).toHaveTextContent(getInviteUrl('kisa5'));

    slow = (url) => url.endsWith('/dms/d-u2/messages');
    await fireEvent.press(await screen.findByTestId('select-all'));
    await fireEvent.press(screen.getByTestId('invite-grace'));
    await waitFor(() => expect(waiting).toHaveLength(1));
    await fireEvent.press(screen.getByTestId('send-invites'));
    await waitFor(() => expect(sent('POST', '/dms/d-u3/messages')).toHaveLength(1));
    await answer();
    await waitFor(() =>
      expect(screen.getByTestId('invite-grace')).toHaveTextContent(text('servers:inviteSent')),
    );
    expect(sent('POST', '/dms/d-u2/messages')).toHaveLength(1);
  } finally {
    globalThis.fetch = quick;
  }
});

test('finds a friend, and tells when the link could not be made', async () => {
  friends();
  server.answers['POST /servers/s1/invites'] = () => [500, 'no'];
  await visit('InviteFriends', { serverId: 's1' });
  await fireEvent.changeText(await screen.findByTestId('search-friends'), 'GRA');
  expect(await screen.findByTestId('invite-grace')).toBeTruthy();
  expect(screen.queryByTestId('invite-alan')).toBeNull();
  await fireEvent.press(screen.getByTestId('invite-grace'));
  await waitFor(() =>
    expect(screen.getByTestId('invite-grace')).toHaveTextContent(text('servers:retryInvite')),
  );
  expect(sent('POST', '/dms')).toHaveLength(0);
});

test('the settings make an invite and delete one after a question', async () => {
  be(Permissions.Admin);
  server.answers['GET /servers/s1/invites'] = [invite('eski', { max_uses: 5, uses: 2 })];
  server.answers['POST /servers/s1/invites'] = invite('yeni');
  server.answers['DELETE /servers/s1/invites/eski'] = () => [500, 'no'];
  await visitSection('invites');
  expect(await screen.findByTestId('invite-eski')).toHaveTextContent(/2\/5/);
  await fireEvent.press(screen.getByTestId('invite-expiry'));
  await fireEvent.press(await screen.findByTestId('invite-expiry-60'));
  await fireEvent.press(screen.getByTestId('create-invite'));
  await waitFor(() =>
    expect(body(sent('POST', '/servers/s1/invites')[0])).toMatchObject({ expires_in: 60 }),
  );
  await fireEvent.press(await screen.findByTestId('delete-invite-eski'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  expect(await screen.findByText(text('settings:inviteDeleteError'))).toBeTruthy();
  server.answers['DELETE /servers/s1/invites/eski'] = { message: 'ok' };
  await fireEvent.press(screen.getByTestId('delete-invite-eski'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(screen.queryByTestId('invite-eski')).toBeNull());
});

test('without the permission there are no invites to see', async () => {
  be(Permissions.ManageRoles);
  await visitSection('invites');
  expect(await screen.findByText(text('settings:noPermission'))).toBeTruthy();
  expect(sent('GET', '/servers/s1/invites')).toHaveLength(0);
});
