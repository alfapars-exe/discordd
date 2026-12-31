import { Linking, StyleSheet } from 'react-native';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react-native';
import { launchImageLibrary } from 'react-native-image-picker';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useBadgeStore } from '../../../client/src/stores/badgeStore';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { sent, server, signIn, push, Socket } from '../../test/app';
import { navigation } from '../navigation';

const role = (id: string, position: number, permissions = 0, more = {}) => ({
  id,
  name: id,
  color: '#3366ff',
  position,
  permissions,
  is_default: false,
  is_owner: false,
  mentionable: false,
  ...more,
});
const everyone = role('everyone', 0, 0, { is_default: true });
const helper = role('helper', 2);
const mod = role('mod', 5, 0);
const chief = role('chief', 9, Permissions.Admin);
const owner = role('owner', 10, Permissions.Admin, { is_owner: true });

const member = (id: string, username: string, roles: object[], permissions = 0, more = {}) => ({
  id,
  username,
  display_name: null,
  avatar_url: null,
  status: 'online',
  custom_status: null,
  nickname: null,
  created_at: '2024-03-05T12:00:00Z',
  roles,
  effective_permissions: permissions,
  ...more,
});
const POWERS =
  Permissions.KickMembers +
  Permissions.BanMembers +
  Permissions.TimeoutMembers +
  Permissions.ManageRoles +
  Permissions.ManageNicknames;

const me = (roles: object[] = [everyone, mod], permissions = POWERS) =>
  member('u1', 'ada', roles, permissions, { display_name: 'Ada' });
const berk = (more = {}) =>
  member('u2', 'berk', [everyone, helper], 0, { display_name: 'Berk', ...more });
const profile = (more = {}) => ({
  id: 'u2',
  username: 'berk',
  display_name: 'Berk',
  avatar_url: null,
  avatar_animated_url: null,
  banner_url: null,
  banner_animated_url: null,
  bio: 'Kahve ve kod',
  pronouns: null,
  accent_color: null,
  custom_status: null,
  is_bot: false,
  created_at: '2024-03-05T12:00:00Z',
  ...more,
});
const showcase = (more = {}) => ({
  theme: { primary: '#112233', secondary: '#445566' },
  watching: '',
  widgets: [],
  links: [],
  version: 1,
  ...more,
});
const friendship = (id: string, userId: string, username: string, more = {}) => ({
  id,
  status: 'accepted',
  created_at: '2026-01-01T00:00:00Z',
  user_id: userId,
  username,
  display_name: null,
  avatar_url: null,
  user_status: 'online',
  user_custom_status: null,
  ...more,
});

function withServer(members: object[], serverId = 's1') {
  server.answers[`GET /servers/${serverId}/members`] = members;
  server.answers[`GET /servers/${serverId}/roles`] = [everyone, helper, mod, chief, owner];
}
beforeEach(() => {
  withServer([me(), berk()]);
  server.answers['GET /users/u2/profile'] = profile();
  server.answers['GET /users/u2/profile-showcase'] = showcase();
  server.answers['GET /users/u2/note'] = { note: '', updated_at: null };
  server.answers['GET /friends'] = [];
  server.answers['GET /friends/requests'] = { incoming: [], outgoing: [] };
});

type Open = [name: 'Profile' | 'Members' | 'Friends' | 'ServerSettings', params?: object];
const go = (...to: Open) =>
  act(async () => (navigation.navigate as (...args: Open) => void)(...to));
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const type = async (id: string, text: string) =>
  fireEvent.changeText(await screen.findByTestId(id), text);
const body = (method: string, path: string) => JSON.parse(sent(method, path).at(-1)!.body);

describe('members of a server', () => {
  it('groups them, folds the groups, finds a person and opens the profile', async () => {
    const hoisted = role('takım', 4, 0, { hoist: true });
    withServer([
      me(),
      berk({ roles: [everyone, hoisted] }),
      member('u3', 'cem', [everyone], 0, { status: 'offline' }),
    ]);
    await signIn();
    await go('Members', { serverId: 's1' });
    expect(await screen.findByTestId('member-u2')).toBeTruthy();
    expect(screen.getByTestId('group-offline')).toBeTruthy();
    expect(screen.queryByTestId('member-u3')).toBeNull();
    await press('group-offline');
    expect(screen.getByTestId('member-u3')).toBeTruthy();
    await press('group-offline');
    await type('member-search', 'CEM');
    expect(screen.getByTestId('member-u3')).toBeTruthy();
    expect(screen.queryByTestId('member-u2')).toBeNull();
    await type('member-search', 'yok');
    expect(screen.queryByTestId('member-u3')).toBeNull();
    await type('member-search', 'berk');
    await press('member-u2');
    expect(await screen.findByTestId('profile-roles')).toBeTruthy();
  });

  it('says when they cannot be loaded and tries again', async () => {
    let broken = true;
    server.answers['GET /servers/s1/members'] = () => (broken ? [500, 'down'] : [200, [me()]]);
    await signIn();
    await go('Members', { serverId: 's1' });
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    expect(await screen.findByTestId('member-u1')).toBeTruthy();
  });

  it('shows the members of the server it was opened for, not of the active one', async () => {
    withServer([me(), member('u9', 'zeki', [everyone])], 's2');
    const asset = { v: 1, stops: ['#112233', '#445566'], angle: 90, pattern: 'none' };
    const nameplate = { item_id: 'p', format: 'css', animated: false, asset };
    server.answers['GET /servers/s2/cosmetics'] = { users: { u9: { nameplate } } };
    await signIn();
    expect(useServerStore.getState().activeServerId).toBe('s1');
    await go('Members', { serverId: 's2' });
    expect(await screen.findByTestId('member-u9')).toBeTruthy();
    expect(screen.queryByTestId('member-u2')).toBeNull();
    expect(await screen.findByTestId('nameplate')).toBeTruthy();
  });
});

describe('a profile', () => {
  it('shows who it is, with granted badges, join date and roles of the server', async () => {
    server.answers['GET /users/u2/badges'] = [
      {
        id: 'ub1',
        user_id: 'u2',
        badge_id: 'b1',
        assigned_by: 'u1',
        assigned_at: '2026-01-01T00:00:00Z',
        badge: {
          id: 'b1',
          name: 'Kurucu',
          icon: 'star',
          icon_type: 'builtin',
          color1: '#aa0000',
          color2: null,
          created_by: 'u1',
          created_at: '2026-01-01T00:00:00Z',
        },
      },
    ];
    withServer([me(), berk({ nickname: 'Usta' })]);
    await signIn();
    await go('Profile', { userId: 'u2', serverId: 's1' });
    await waitFor(() => expect(screen.getByTestId('profile-name')).toHaveTextContent('Usta'));
    expect(screen.getByText('@berk')).toBeTruthy();
    expect(await screen.findByText('Kahve ve kod')).toBeTruthy();
    expect(await screen.findByLabelText('Kurucu')).toBeTruthy();
    expect(screen.getByText(/2024/)).toBeTruthy();
    expect(within(screen.getByTestId('profile-roles')).getByText('helper')).toBeTruthy();
  });

  it('has nothing of a server when none is given', async () => {
    await signIn();
    await go('Profile', { userId: 'u2' });
    expect(await screen.findByText('Kahve ve kod')).toBeTruthy();
    expect(screen.queryByTestId('profile-roles')).toBeNull();
    expect(screen.queryByTestId('member-kick')).toBeNull();
  });

  it('says when it cannot be loaded and tries again', async () => {
    let broken = true;
    server.answers['GET /users/u2/profile'] = () => (broken ? [500, 'down'] : [200, profile()]);
    await signIn();
    await go('Profile', { userId: 'u2' });
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    expect(await screen.findByText('Kahve ve kod')).toBeTruthy();
  });

  it('plays a moving banner, but keeps it still for whoever wants less motion', async () => {
    server.answers['GET /users/u2/profile'] = {
      ...profile(),
      banner_url: '/api/uploads/b.png',
      banner_animated_url: '/api/uploads/b.gif',
    };
    await signIn();
    await go('Profile', { userId: 'u2' });
    const banner = await screen.findByTestId('banner-picture');
    expect(banner.props.source.uri).toMatch(/b\.gif$/);
    await act(async () => useAccessibilityStore.setState({ reduceMotion: true }));
    expect(screen.getByTestId('banner-picture').props.source.uri).toMatch(/b\.png$/);
    await act(async () => useAccessibilityStore.setState({ reduceMotion: false }));
  });

  it('shows board, activity and wishlist, and opens only web links', async () => {
    const open = jest.spyOn(Linking, 'openURL').mockResolvedValue();
    server.answers['GET /users/u2/profile-showcase'] = showcase({
      watching: 'Satranç finali',
      widgets: [
        { id: 'w1', type: 'favorite_game', title: 'Portal' },
        { id: 'w2', type: 'liked_games', items: ['Doom', 'Quake'] },
        { id: 'w3', type: 'rotation_games', items: ['Tetris'] },
        { id: 'w4', type: 'wishlist', items: ['Myst'] },
        { id: 'w5', type: 'game_link', game: 'Go', url: 'https://example.org/go' },
      ],
      links: [
        { id: 'l1', label: 'Site', url: 'https://example.org', visible: true },
        { id: 'l2', label: 'Tuzak', url: 'intent://steal', visible: true },
        { id: 'l3', label: 'Gizli', url: 'https://example.org/x', visible: false },
      ],
    });
    await signIn();
    await go('Profile', { userId: 'u2' });
    expect(await screen.findByText('Portal')).toBeTruthy();
    expect(screen.getByText('Doom · Quake')).toBeTruthy();
    expect(screen.getByText('Tetris')).toBeTruthy();
    expect(screen.queryByText('Gizli')).toBeNull();
    await press('link-l2');
    expect(open).not.toHaveBeenCalled();
    await press('link-l1');
    expect(open).toHaveBeenCalledWith('https://example.org');
    const underline = (id: string) =>
      StyleSheet.flatten(within(screen.getByTestId(id)).getByText(/:\/\//).props.style)
        .textDecorationLine;
    expect(underline('link-l1')).toBeUndefined();
    await act(async () => useAccessibilityStore.setState({ alwaysUnderlineLinks: true }));
    expect(underline('link-l1')).toBe('underline');
    expect(underline('link-l2')).toBeUndefined();
    await act(async () => useAccessibilityStore.setState({ alwaysUnderlineLinks: false }));
    await press('widget-w5');
    expect(open).toHaveBeenLastCalledWith('https://example.org/go');
    await press('profile-tab-wishlist');
    expect(within(screen.getByTestId('wishlist')).getByText('Myst')).toBeTruthy();
    await press('profile-tab-activity');
    expect(screen.getByText(/Satranç finali/)).toBeTruthy();
    open.mockRestore();
  });

  it('says when the board is empty or could not be loaded', async () => {
    let broken = true;
    server.answers['GET /users/u2/profile-showcase'] = () =>
      broken ? [500, 'down'] : [200, showcase()];
    await signIn();
    await go('Profile', { userId: 'u2' });
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    expect(await screen.findByText(/Panoda|Nothing on the board/)).toBeTruthy();
  });

  it('saves the private note when leaving the page, and keeps it when that fails', async () => {
    server.answers['GET /users/u2/note'] = { note: 'eski', updated_at: '2026-01-01T00:00:00Z' };
    server.answers['PUT /users/u2/note'] = () => [500, 'down'];
    await signIn();
    await go('Profile', { userId: 'u2' });
    await type('profile-note', 'yeni');
    await fireEvent(screen.getByTestId('profile-note'), 'blur');
    await waitFor(() => expect(sent('PUT', '/users/u2/note')).toHaveLength(1));
    expect(screen.getByTestId('profile-note').props.value).toBe('yeni');
    server.answers['PUT /users/u2/note'] = { note: 'yeni', updated_at: '2026-01-02T00:00:00Z' };
    await act(async () => navigation.goBack());
    await waitFor(() => expect(sent('PUT', '/users/u2/note')).toHaveLength(2));
    expect(body('PUT', '/users/u2/note')).toEqual({ note: 'yeni' });
  });

  it('writes, calls, befriends and ignores', async () => {
    server.answers['POST /dms'] = {
      id: 'd1',
      other_user: { id: 'u2', username: 'berk', display_name: 'Berk' },
      created_at: '2026-01-01T00:00:00Z',
      last_message_at: null,
    };
    server.answers['POST /friends/requests'] = friendship('f1', 'u2', 'berk', {
      status: 'pending',
    });
    await signIn();
    await go('Profile', { userId: 'u2' });
    await press('friend-add');
    expect(await screen.findByTestId('friend-cancel')).toBeTruthy();
    expect(body('POST', '/friends/requests')).toEqual({ username: 'berk' });
    await press('profile-ignore');
    expect(usePreferencesStore.getState().get('privacy')).toMatchObject({
      ignoredUsers: { u2: true },
    });
    await press('profile-ignore');
    expect(usePreferencesStore.getState().get('privacy')).toMatchObject({
      ignoredUsers: { u2: false },
    });
    await press('profile-call');
    expect(Socket.last.sent.some((text) => text.includes('p2p_call_initiate'))).toBe(true);
    await press('profile-message');
    await waitFor(() => expect(sent('POST', '/dms')).toHaveLength(1));
  });

  it('blocks only after a yes and can take it back', async () => {
    await signIn();
    await go('Profile', { userId: 'u2' });
    await press('profile-block');
    await press('confirm-no');
    expect(sent('POST', '/users/u2/block')).toHaveLength(0);
    await press('profile-block');
    await press('confirm-yes');
    await waitFor(() => expect(useBlockStore.getState().blockedUserIds).toContain('u2'));
    await press('profile-block');
    await waitFor(() => expect(useBlockStore.getState().blockedUserIds).not.toContain('u2'));
  });

  it('changes only the own status on the own profile', async () => {
    server.answers['GET /users/u1/profile-showcase'] = showcase();
    await signIn();
    await go('Profile', { userId: 'u1' });
    await press('own-status');
    await press('own-status-dnd');
    expect(Socket.last.sent.map((text) => JSON.parse(text))).toContainEqual({
      op: 'presence_update',
      d: { status: 'dnd', is_auto: false },
    });
    expect(screen.queryByTestId('profile-message')).toBeNull();
    expect(screen.queryByTestId('profile-report')).toBeNull();
  });
});

describe('badges', () => {
  it('are given and taken only by those who run HiChat', async () => {
    const badge = {
      id: 'b1',
      name: 'Kurucu',
      icon: 'star',
      icon_type: 'builtin',
      color1: '#aa0000',
      color2: '#00aa00',
      created_by: 'u1',
      created_at: '2026-01-01T00:00:00Z',
    };
    useBadgeStore.setState({ userBadgesMap: {} });
    server.answers['GET /badges'] = [badge];
    server.answers['POST /badges/b1/assign'] = () => [500, 'down'];
    await signIn();
    await go('Profile', { userId: 'u2' });
    await screen.findByTestId('profile-report');
    expect(screen.queryByTestId('profile-badges')).toBeNull();
    const { user } = useAuthStore.getState();
    await act(async () => useAuthStore.setState({ user: { ...user!, is_platform_admin: true } }));
    await press('profile-badges');
    await press('badge-b1');
    await waitFor(() => expect(sent('POST', '/badges/b1/assign')).toHaveLength(1));
    expect(screen.getByTestId('badge-b1')).not.toBeSelected();
    server.answers['POST /badges/b1/assign'] = {
      id: 'ub1',
      user_id: 'u2',
      badge_id: 'b1',
      assigned_by: 'u1',
      assigned_at: '2026-01-01T00:00:00Z',
      badge,
    };
    await press('badge-b1');
    await waitFor(() => expect(screen.getByTestId('badge-b1')).toBeSelected());
  });
});

describe('moderation on a profile', () => {
  const open = async () => {
    await signIn();
    await go('Profile', { userId: 'u2', serverId: 's1' });
    await screen.findByTestId('profile-roles');
  };

  it('is not offered against someone of the same or a higher rank', async () => {
    withServer([me(), berk({ roles: [everyone, mod] })]);
    await open();
    for (const id of ['member-roles', 'member-timeout', 'member-kick', 'member-ban'])
      expect(screen.queryByTestId(id)).toBeNull();
    // Nicknames follow the permission alone, as on the server.
    expect(screen.getByTestId('member-nickname')).toBeTruthy();
  });

  it('disappears with the permission, together with an open sheet', async () => {
    await open();
    await press('member-ban');
    expect(await screen.findByTestId('ban-send')).toBeTruthy();
    await push('member_update', me([everyone, mod], 0));
    expect(screen.queryByTestId('ban-send')).toBeNull();
    expect(screen.queryByTestId('member-kick')).toBeNull();
  });

  it('gives roles below the own one, without powers the giver lacks', async () => {
    const strong = role('strong', 3, Permissions.ManageChannels);
    withServer([me(), berk()]);
    server.answers['GET /servers/s1/roles'] = [everyone, helper, strong, mod, chief, owner];
    server.answers['PATCH /servers/s1/members/u2/roles'] = berk({ roles: [everyone] });
    await open();
    await press('member-roles');
    expect(await screen.findByTestId('role-strong')).toBeDisabled();
    for (const id of ['role-mod', 'role-chief', 'role-owner', 'role-everyone'])
      expect(screen.queryByTestId(id)).toBeNull();
    await fireEvent(screen.getByTestId('role-helper'), 'valueChange', false);
    await press('roles-save');
    await waitFor(() => expect(screen.queryByTestId('roles-save')).toBeNull());
    expect(body('PATCH', '/servers/s1/members/u2/roles')).toEqual({ role_ids: ['everyone'] });
  });

  it('sets a nickname, and says in the sheet when that is refused', async () => {
    server.answers['PATCH /servers/s1/members/u2/nickname'] = () => [403, 'missing permission'];
    await open();
    await press('member-nickname');
    await type('nickname', ' Usta ');
    await press('nickname-save');
    await waitFor(() => expect(sent('PATCH', '/servers/s1/members/u2/nickname')).toHaveLength(1));
    expect(await screen.findByTestId('nickname-save')).toBeTruthy();
    server.answers['PATCH /servers/s1/members/u2/nickname'] = berk({ nickname: 'Usta' });
    await press('nickname-save');
    await waitFor(() => expect(screen.queryByTestId('nickname-save')).toBeNull());
    expect(body('PATCH', '/servers/s1/members/u2/nickname')).toEqual({ nickname: 'Usta' });
  });

  it('times out and lifts it again', async () => {
    await open();
    await press('member-timeout');
    await press('duration-3600');
    await type('reason', 'gürültü');
    await press('timeout-send');
    await waitFor(() => expect(screen.queryByTestId('timeout-send')).toBeNull());
    expect(body('PUT', '/servers/s1/members/u2/timeout')).toEqual({
      duration_seconds: 3600,
      reason: 'gürültü',
    });
    await push('member_timeout', {
      server_id: 's1',
      user_id: 'u2',
      expires_at: new Date(Date.now() + 3600_000).toISOString(),
    });
    expect(await screen.findByTestId('timed-out')).toBeTruthy();
    await press('member-timeout-remove');
    await waitFor(() => expect(sent('DELETE', '/servers/s1/members/u2/timeout')).toHaveLength(1));
  });

  it('stays on the page when a kick fails and leaves it when it works', async () => {
    server.answers['DELETE /servers/s1/members/u2'] = () => [500, 'down'];
    await open();
    await press('member-kick');
    await press('confirm-yes');
    await waitFor(() => expect(sent('DELETE', '/servers/s1/members/u2')).toHaveLength(1));
    expect(screen.getByTestId('member-kick')).toBeTruthy();
    server.answers['DELETE /servers/s1/members/u2'] = { message: 'ok' };
    await press('member-kick');
    await press('confirm-yes');
    await waitFor(() => expect(screen.queryByTestId('profile-name')).toBeNull());
  });

  it('bans for a while or for good, with the reason', async () => {
    server.answers['POST /servers/s1/members/u2/ban'] = () => [500, 'down'];
    await open();
    await press('member-ban');
    await press('duration-604800');
    await type('reason', 'reklam');
    await press('ban-send');
    await waitFor(() => expect(sent('POST', '/servers/s1/members/u2/ban')).toHaveLength(1));
    expect(screen.getByTestId('ban-send')).toBeTruthy();
    expect(body('POST', '/servers/s1/members/u2/ban')).toEqual({
      reason: 'reklam',
      duration_seconds: 604800,
    });
    server.answers['POST /servers/s1/members/u2/ban'] = { message: 'ok' };
    await press('duration-0');
    await press('ban-send');
    await waitFor(() => expect(screen.queryByTestId('profile-name')).toBeNull());
    expect(body('POST', '/servers/s1/members/u2/ban').duration_seconds).toBeUndefined();
  });
});

describe('a report', () => {
  it('needs a reason and a text, keeps them on failure and sends pictures', async () => {
    jest.mocked(launchImageLibrary).mockResolvedValue({
      assets: [{ uri: 'file:///kanit.png', fileName: 'kanit.png', type: 'image/png', fileSize: 3 }],
    });
    server.answers['POST /users/u2/report'] = () => [500, 'down'];
    await signIn();
    await go('Profile', { userId: 'u2' });
    await press('profile-report');
    expect(await screen.findByTestId('report-send')).toBeDisabled();
    await press('reason-spam');
    await type('report-text', 'kısa');
    expect(screen.getByTestId('report-send')).toBeDisabled();
    await type('report-text', 'sürekli reklam atıyor');
    await press('report-add');
    expect(await screen.findByTestId('report-picture-0')).toBeTruthy();
    await press('report-send');
    await waitFor(() => expect(sent('POST', '/users/u2/report')).toHaveLength(1));
    expect(screen.getByTestId('report-text').props.value).toBe('sürekli reklam atıyor');
    server.answers['POST /users/u2/report'] = { id: 'r1' };
    await press('report-send');
    await waitFor(() => expect(screen.queryByTestId('report-send')).toBeNull());
  });
});

describe('friends', () => {
  it('lists friends by tab, finds them and opens a profile', async () => {
    server.answers['GET /friends'] = [
      friendship('f1', 'u2', 'berk'),
      friendship('f2', 'u3', 'cem', { user_status: 'offline' }),
    ];
    await signIn();
    await go('Friends');
    expect(await screen.findByTestId('friend-u2')).toBeTruthy();
    expect(screen.queryByTestId('friend-u3')).toBeNull();
    await press('friends-tab-all');
    expect(screen.getByTestId('friend-u3')).toBeTruthy();
    await type('friend-search', 'ber');
    expect(screen.queryByTestId('friend-u3')).toBeNull();
    await press('friend-u2');
    expect(await screen.findByTestId('friend-remove')).toBeTruthy();
  });

  it('answers requests, and says when the friends cannot be loaded', async () => {
    server.answers['GET /friends/requests'] = {
      incoming: [friendship('f1', 'u2', 'berk', { status: 'pending' })],
      outgoing: [friendship('f2', 'u3', 'cem', { status: 'pending' })],
    };
    server.answers['POST /friends/requests/f1/accept'] = friendship('f1', 'u2', 'berk');
    server.answers['DELETE /friends/requests/f2'] = { message: 'ok' };
    let broken = true;
    server.answers['GET /friends'] = () => (broken ? [500, 'down'] : [200, []]);
    await signIn();
    await go('Friends');
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    await waitFor(() => expect(screen.queryByTestId('retry')).toBeNull());
    await press('friends-tab-pending');
    await press('decline-u3');
    await waitFor(() => expect(screen.queryByTestId('request-u3')).toBeNull());
    await press('accept-u2');
    await waitFor(() => expect(screen.queryByTestId('request-u2')).toBeNull());
    await press('friends-tab-all');
    expect(screen.getByTestId('friend-u2')).toBeTruthy();
  });

  it('adds by name and keeps the name when nobody has it', async () => {
    server.answers['POST /friends/requests'] = () => [404, 'user not found'];
    server.answers['GET /users/me/recommendations'] = { enabled: true, items: ['add_friend'] };
    await signIn();
    await go('Friends');
    expect(await screen.findByText(/Sana özel|Suggestions for you/)).toBeTruthy();
    await press('friends-add');
    await type('add-friend-name', 'berk ');
    await press('add-friend-send');
    expect(await screen.findByText(/kullanıcı yok|no user with/)).toBeTruthy();
    server.answers['POST /friends/requests'] = friendship('f1', 'u2', 'berk', {
      status: 'pending',
    });
    await press('add-friend-send');
    await waitFor(() => expect(screen.getByTestId('add-friend-name').props.value).toBe(''));
    expect(body('POST', '/friends/requests')).toEqual({ username: 'berk' });
  });

  it('says when requests or blocked people cannot be loaded, and why a request is refused', async () => {
    let broken = true;
    const answers = { incoming: [], outgoing: [] };
    server.answers['GET /friends/requests'] = () => (broken ? [500, 'down'] : [200, answers]);
    server.answers['GET /users/blocked'] = () => (broken ? [500, 'down'] : [200, []]);
    server.answers['POST /friends/requests'] = () => [403, 'no'];
    await signIn();
    await go('Friends');
    for (const tab of ['pending', 'blocked']) {
      broken = true;
      await press(`friends-tab-${tab}`);
      await screen.findByTestId('retry');
      broken = false;
      await press('retry');
      await waitFor(() => expect(screen.queryByTestId('retry')).toBeNull());
    }
    await press('friends-add');
    await type('add-friend-name', 'berk');
    await press('add-friend-send');
    expect(await screen.findByText(/kabul etmiyor|does not accept/)).toBeTruthy();
  });

  it('shows blocked people and lets them go', async () => {
    server.answers['GET /users/blocked'] = [friendship('b1', 'u2', 'berk', { status: 'blocked' })];
    await signIn();
    await go('Friends');
    await press('friends-tab-blocked');
    await press('unblock-u2');
    await waitFor(() => expect(sent('DELETE', '/users/u2/block')).toHaveLength(1));
  });
});

describe('people in the server settings', () => {
  const section = (id?: string) => go('ServerSettings', { serverId: 's1', section: id });

  it('offers only what the account may do', async () => {
    withServer([me([everyone], Permissions.KickMembers), berk()]);
    await signIn();
    await section();
    expect(await screen.findByTestId('section-members')).toBeTruthy();
    expect(screen.queryByTestId('section-bans')).toBeNull();
    expect(screen.queryByTestId('section-ownership')).toBeNull();
  });

  it('finds a member and opens the profile where they are managed', async () => {
    await signIn();
    await section('members');
    await type('member-search', 'berk');
    expect(screen.queryByTestId('member-u1')).toBeNull();
    await press('member-u2');
    expect(await screen.findByTestId('member-kick')).toBeTruthy();
  });

  it('lists bans with their details and lifts one', async () => {
    const ban = (id: string, username: string, more = {}) => ({
      server_id: 's1',
      user_id: id,
      username,
      reason: 'reklam',
      banned_by: 'u1',
      created_at: '2026-01-01T00:00:00Z',
      expires_at: null,
      ...more,
    });
    let broken = true;
    server.answers['GET /servers/s1/bans'] = () =>
      broken
        ? [500, 'down']
        : [200, [ban('u5', 'spamci'), ban('u6', 'eski', { expires_at: '2020-01-01T00:00:00Z' })]];
    server.answers['DELETE /servers/s1/bans/u5'] = () => [500, 'down'];
    await signIn();
    await section('bans');
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    await press('ban-u5');
    expect(screen.queryByTestId('ban-u6')).toBeNull();
    expect(screen.getByText(/Ada/)).toBeTruthy();
    await press('unban');
    await press('confirm-yes');
    await waitFor(() => expect(sent('DELETE', '/servers/s1/bans/u5')).toHaveLength(1));
    expect(screen.getByTestId('ban-u5')).toBeTruthy();
    server.answers['DELETE /servers/s1/bans/u5'] = { message: 'ok' };
    await press('ban-u5');
    await press('unban');
    await press('confirm-yes');
    await waitFor(() => expect(screen.queryByTestId('ban-u5')).toBeNull());
  });

  describe('ownership', () => {
    const own = { id: 's1', name: 'Ev', owner_id: 'u1', e2ee_enabled: false };
    const fill = async () => {
      withServer([me([everyone, owner], Permissions.Admin), berk()]);
      server.answers['GET /servers/s1'] = own;
      await signIn();
      await section();
      await press('section-ownership');
      await press('owner-target');
      await press('owner-u2');
      await type('owner-password', 'parola');
      await type('owner-text', 'TRANSFER');
      expect(screen.getByTestId('owner-send')).toBeDisabled();
      await fireEvent(screen.getByTestId('owner-consent'), 'valueChange', true);
      await press('owner-send');
    };
    const path = '/servers/s1/transfer-ownership';

    it('is given only after a yes, and then the section is gone', async () => {
      server.answers[`POST ${path}`] = { ...own, owner_id: 'u2' };
      await fill();
      await press('confirm-no');
      expect(sent('POST', path)).toHaveLength(0);
      await press('owner-send');
      withServer([me([everyone]), berk({ roles: [everyone, owner] })]);
      await press('confirm-yes');
      await waitFor(() => expect(screen.queryByTestId('owner-send')).toBeNull());
      expect(body('POST', path)).toMatchObject({ password: 'parola' });
      await waitFor(() => expect(screen.queryByTestId('section-ownership')).toBeNull());
    });

    it('asks again who owns the server after a failure', async () => {
      server.answers[`POST ${path}`] = () => [403, 'wrong password'];
      await fill();
      await press('confirm-yes');
      await screen.findByTestId('retry');
      expect(screen.queryByTestId('owner-send')).toBeNull();
      await press('retry');
      expect(await screen.findByTestId('owner-target')).toBeTruthy();
    });
  });
});
