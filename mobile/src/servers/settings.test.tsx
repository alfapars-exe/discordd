/* eslint-disable no-bitwise -- permissions are bits */
import { Image } from 'react-native';
import ImageEditor from '@react-native-community/image-editor';
import BlobUtil from 'react-native-blob-util';
import { launchImageLibrary } from 'react-native-image-picker';
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { channel, push, sent, server, Socket } from '../../test/app';
import {
  be,
  beOwner,
  body,
  boss,
  everyone,
  flip,
  guest,
  helper,
  owner,
  text,
  visit,
  visitSection,
} from './testing';

jest.mock('@react-native-community/image-editor', () => ({
  __esModule: true,
  default: { cropImage: jest.fn() },
}));

const ev = {
  id: 's1',
  name: 'Ev',
  icon_url: null,
  owner_id: 'u1',
  invite_required: false,
  is_community: false,
  e2ee_enabled: false,
  livekit_instance_id: 'l1',
  afk_timeout_minutes: 60,
  member_count: 2,
  created_at: '2026-01-01T00:00:00Z',
};
const ok = { message: 'ok' };

test('general settings keep what could not be saved', async () => {
  beOwner();
  server.answers['GET /servers/s1'] = ev;
  server.answers['GET /servers/s1/livekit'] = { url: 'wss://lk.test', is_platform_managed: false };
  server.answers['PATCH /servers/s1'] = () => [500, 'database is locked'];
  await visitSection('server-general');
  await fireEvent.changeText(await screen.findByTestId('server-name'), 'Yuva');
  expect(screen.getByText(text('settings:unsavedChanges'))).toBeTruthy();
  await fireEvent.press(screen.getByTestId('save-server'));
  await waitFor(() => expect(sent('PATCH', '/servers/s1')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('save-server')).toBeEnabled());
  expect(screen.getByTestId('server-name').props.value).toBe('Yuva');
  server.answers['PATCH /servers/s1'] = { ...ev, name: 'Yuva' };
  await fireEvent.press(screen.getByTestId('save-server'));
  expect(await screen.findByText(text('settings:serverSaved'))).toBeTruthy();
  expect(body(sent('PATCH', '/servers/s1')[1])).toEqual({
    name: 'Yuva',
    invite_required: false,
    is_community: false,
    afk_timeout_minutes: 60,
  });
  expect(screen.getByTestId('save-server')).toBeDisabled();
});

test('the icon is cut to a square, a GIF is sent whole and a refusal is told', async () => {
  jest.spyOn(Image, 'getSize').mockResolvedValue({ width: 1000, height: 2000 } as never);
  const cropImage = jest.mocked(ImageEditor.cropImage);
  cropImage.mockResolvedValue({ uri: 'file:///cache/cut.png', size: 500 } as Awaited<
    ReturnType<typeof ImageEditor.cropImage>
  >);
  /** `head` is how the file begins. */
  const choose = async (fileName: string, head: string) => {
    const path = `${BlobUtil.fs.dirs.CacheDir}/${fileName}`;
    await BlobUtil.fs.writeFile(path, new TextEncoder().encode(head) as never);
    jest.mocked(launchImageLibrary).mockResolvedValueOnce({
      assets: [{ uri: `file://${path}`, fileName, type: 'image/png', fileSize: 1000 }],
    });
    await fireEvent.press(await screen.findByTestId('server-icon'));
  };
  const uploads = () => sent('POST', '/servers/s1/icon');
  // Without the notices of the test before.
  useToastStore.setState({ toasts: [] });
  beOwner();
  server.answers['GET /servers/s1'] = { ...ev, livekit_instance_id: null };
  server.answers['POST /servers/s1/icon'] = () => [413, 'too large'];
  await visitSection('server-general');

  await choose('icon.png', 'PNG');
  await waitFor(() => expect(screen.getByTestId('crop-apply')).toBeEnabled());
  expect(uploads()).toHaveLength(0);
  await fireEvent.press(screen.getByTestId('crop-apply'));
  await waitFor(() => expect(uploads()).toHaveLength(1));
  expect(screen.queryByTestId('crop-area')).toBeNull();
  expect(cropImage).toHaveBeenCalledWith(
    expect.stringContaining('icon.png'),
    expect.objectContaining({ offset: { x: 0, y: 500 }, size: { width: 1000, height: 1000 } }),
  );
  expect(await screen.findByText(text('settings:avatarUploadError'))).toBeTruthy();

  server.answers['POST /servers/s1/icon'] = { ...ev, icon_url: '/api/uploads/i.gif' };
  await choose('moving.gif', 'GIF89a');
  expect(await screen.findByText(text('settings:serverSaved'))).toBeTruthy();
  expect(uploads()).toHaveLength(2);
  expect(cropImage).toHaveBeenCalledTimes(1);
});

test('the owner changes the voice server and deletes the server by typing its name', async () => {
  beOwner();
  server.answers['GET /servers/s1'] = ev;
  server.answers['GET /servers/s1/livekit'] = { url: 'wss://lk.test', is_platform_managed: false };
  server.answers['PATCH /servers/s1'] = ev;
  server.answers['DELETE /servers/s1'] = ok;
  await visitSection('server-general');
  await fireEvent.changeText(await screen.findByTestId('livekit-key'), 'test-key');
  expect(screen.getByTestId('save-livekit')).toBeDisabled();
  await fireEvent.changeText(screen.getByTestId('livekit-secret'), 'test-secret');
  await fireEvent.press(screen.getByTestId('save-livekit'));
  await waitFor(() => expect(screen.getByTestId('livekit-secret').props.value).toBe(''));
  expect(body(sent('PATCH', '/servers/s1')[0]).livekit_url).toBe('wss://lk.test');

  await fireEvent.changeText(screen.getByTestId('delete-server-name'), 'ev');
  expect(screen.getByTestId('delete-server')).toBeDisabled();
  await fireEvent.changeText(screen.getByTestId('delete-server-name'), 'Ev');
  await fireEvent.press(screen.getByTestId('delete-server'));
  await waitFor(() => expect(sent('DELETE', '/servers/s1')).toHaveLength(1));
  expect(await screen.findByTestId('join-first-server')).toBeTruthy();
});

test('general settings are for administrators only', async () => {
  be(Permissions.ManageRoles);
  await visitSection('server-general');
  expect(await screen.findByText(text('settings:noPermission'))).toBeTruthy();
  expect(screen.queryByTestId('server-name')).toBeNull();
});

test('nobody changes a role at or above their own, nor gives what they do not have', async () => {
  be(Permissions.ManageRoles, [everyone, helper]);
  server.answers['GET /servers/s1/roles'] = [owner, boss, helper, guest, everyone];
  await visit('RoleSettings', { serverId: 's1', roleId: 'r4' });
  expect(await screen.findByText(text('settings:roleCannotEdit'))).toBeTruthy();
  expect(screen.queryByTestId('save-role')).toBeNull();
  expect(screen.getByTestId('permKickMembers')).toBeDisabled();
});

test('saves only what changed in a role', async () => {
  be(Permissions.ManageRoles | Permissions.KickMembers, [everyone, helper]);
  server.answers['GET /servers/s1/roles'] = [owner, boss, helper, guest, everyone];
  server.answers['PATCH /servers/s1/roles/r2'] = () => [403, 'no'];
  await visitSection('roles');
  await fireEvent.press(await screen.findByTestId('role-Guest'));
  await fireEvent.press(await screen.findByTestId('color-#E91E63'));
  // Banning is not theirs to give; kicking is.
  expect(screen.getByTestId('permBanMembers')).toBeDisabled();
  await flip('permKickMembers');
  await fireEvent.press(screen.getByTestId('save-role'));
  expect(await screen.findByText(text('settings:roleSaveError'))).toBeTruthy();
  const change = {
    color: '#E91E63',
    permissions: Permissions.ReadMessages | Permissions.KickMembers,
  };
  server.answers['PATCH /servers/s1/roles/r2'] = { ...guest, ...change };
  await fireEvent.press(screen.getByTestId('save-role'));
  expect(await screen.findByText(text('settings:roleSaved'))).toBeTruthy();
  expect(body(sent('PATCH', '/servers/s1/roles/r2')[1])).toEqual(change);
  expect(screen.getByTestId('save-role')).toBeDisabled();
});

test('makes, orders and deletes roles', async () => {
  beOwner();
  server.answers['GET /servers/s1/roles'] = [owner, helper, guest, everyone];
  server.answers['POST /servers/s1/roles'] = { ...guest, id: 'r9', name: 'New Role' };
  server.answers['PATCH /servers/s1/roles/reorder'] = [owner, guest, helper, everyone];
  server.answers['DELETE /servers/s1/roles/r9'] = ok;
  await visitSection('roles');
  expect(await screen.findByTestId('role-Owner')).toBeTruthy();
  expect(screen.queryByTestId('more-Owner')).toBeNull();
  await fireEvent.press(screen.getByTestId('more-Guest'));
  await fireEvent.press(await screen.findByTestId('role-up'));
  await waitFor(() =>
    expect(body(sent('PATCH', '/servers/s1/roles/reorder')[0])).toMatchObject({
      items: [
        { id: 'r2', position: 3 },
        { id: 'r3', position: 2 },
      ],
    }),
  );
  await fireEvent.press(screen.getByTestId('create-role'));
  await fireEvent.press(await screen.findByTestId('delete-role'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(sent('DELETE', '/servers/s1/roles/r9')).toHaveLength(1));
  await waitFor(() => expect(screen.queryByTestId('delete-role')).toBeNull());
});

test('a role is dragged to its place, and goes back when the server refuses', async () => {
  beOwner();
  server.answers['GET /servers/s1/roles'] = [owner, boss, helper, guest, everyone];
  server.answers['PATCH /servers/s1/roles/reorder'] = () => [500, 'down'];
  await visitSection('roles');
  // Screen readers use the menu, so the grips are hidden from them.
  const hidden = { includeHiddenElements: true };
  const grip = (name: string) => screen.queryByTestId(`drag-${name}`, hidden);
  const names = () => screen.getAllByTestId(/^role-/).map((row) => row.props.testID.slice(5));
  const drag = async (name: string, distance: number) => {
    const at = (pageY: number) => ({ nativeEvent: { pageY } });
    for (const line of screen.getAllByTestId(/^drag-/, hidden))
      await fireEvent(line, 'layout', { nativeEvent: { layout: { height: 50 } } });
    await fireEvent(grip(name)!, 'responderGrant', at(300));
    await fireEvent(grip(name)!, 'responderMove', at(300 + distance));
  };
  const drop = (name: string) => fireEvent(grip(name)!, 'responderRelease');

  expect(await screen.findByTestId('drag-Guest', hidden)).toBeTruthy();
  expect(grip('Owner')).toBeNull();
  expect(grip('everyone')).toBeNull();
  await drag('Guest', -400);
  expect(names()).toEqual(['Owner', 'Guest', 'Boss', 'Helper', 'everyone']);
  await drop('Guest');
  expect(await screen.findByText(text('settings:roleReorderError'))).toBeTruthy();
  await waitFor(() => expect(names()).toEqual(['Owner', 'Boss', 'Helper', 'Guest', 'everyone']));

  server.answers['PATCH /servers/s1/roles/reorder'] = [
    owner,
    { ...helper, position: 4 },
    { ...boss, position: 3 },
    guest,
    everyone,
  ];
  await drag('Boss', 55);
  await drop('Boss');
  await waitFor(() => expect(sent('PATCH', '/servers/s1/roles/reorder')).toHaveLength(2));
  expect(body(sent('PATCH', '/servers/s1/roles/reorder')[1]).items).toEqual([
    { id: 'r3', position: 4 },
    { id: 'r4', position: 3 },
    { id: 'r2', position: 2 },
  ]);
  await waitFor(() => expect(names()).toEqual(['Owner', 'Helper', 'Boss', 'Guest', 'everyone']));
});

test('a role changed elsewhere shows at once', async () => {
  const live = (op: string, d: object) =>
    act(async () => Socket.last.onmessage?.({ data: JSON.stringify({ op, server_id: 's1', d }) }));
  be(Permissions.Admin, [everyone, { ...owner, permissions: Permissions.Admin }]);
  server.answers['GET /servers/s1/roles'] = [owner, guest, everyone];
  await visitSection('roles');
  await screen.findByTestId('role-Guest');
  server.answers['GET /servers/s1/roles'] = [owner, { ...guest, name: 'Konuk' }, everyone];
  await live('role_update', { ...guest, name: 'Konuk' });
  expect(await screen.findByTestId('role-Konuk')).toBeTruthy();
  await live('role_delete', { id: 'r2' });
  await waitFor(() => expect(screen.queryByTestId('role-Konuk')).toBeNull());
});

const emoji = {
  id: '0123456789abcdef',
  server_id: 's1',
  name: 'kedi',
  display_name: 'Kedi',
  animated: false,
  url: '/api/uploads/emojis/0123456789abcdef.png',
  animated_url: null,
  copyable: false,
  cloned_from: null,
  created_by: 'u1',
  created_at: '2026-01-01T00:00:00Z',
};
const picture = (fileSize: number) =>
  jest.mocked(launchImageLibrary).mockResolvedValue({
    assets: [{ uri: 'file:///kus.png', fileName: 'kus.png', type: 'image/png', fileSize }],
  });

test('uploads an emoji once its name is free, and refuses a file that is too large', async () => {
  be(Permissions.ManageExpressions);
  server.answers['GET /servers/s1/emojis'] = [emoji];
  server.answers['POST /servers/s1/emojis'] = () => [409, 'taken'];
  await visitSection('emojis');
  expect(await screen.findByTestId('expression-kedi')).toBeTruthy();
  picture(600 * 1024);
  await fireEvent.press(screen.getByTestId('choose-picture'));
  expect(await screen.findByText(text('expressions:fileTooLarge'))).toBeTruthy();
  picture(1000);
  await fireEvent.press(screen.getByTestId('choose-picture'));
  expect((await screen.findByTestId('shortcode')).props.value).toBe('kus');
  await fireEvent.press(screen.getByTestId('upload'));
  expect(await screen.findByText(text('expressions:nameTaken'))).toBeTruthy();
  server.answers['POST /servers/s1/emojis'] = { ...emoji, id: 'fedcba9876543210', name: 'kus2' };
  await fireEvent.changeText(screen.getByTestId('shortcode'), 'KUS2');
  await fireEvent.press(screen.getByTestId('upload'));
  expect(await screen.findByTestId('expression-kus2')).toBeTruthy();
});

test('renames, licenses and deletes a sticker', async () => {
  be(Permissions.ManageExpressions);
  const sticker = { ...emoji, description: 'uyuyor', tags: ['kedi'] };
  server.answers['GET /servers/s1/stickers'] = [sticker];
  server.answers[`PATCH /servers/s1/stickers/${emoji.id}`] = (call: { body: string }) => [
    200,
    { ...sticker, ...JSON.parse(call.body) },
  ];
  server.answers[`DELETE /servers/s1/stickers/${emoji.id}`] = ok;
  await visitSection('stickers');
  await fireEvent.press(await screen.findByTestId('expression-kedi'));
  await fireEvent.changeText(screen.getByTestId('tags'), 'kedi, uyku');
  await fireEvent.press(screen.getByTestId('save-expression'));
  await waitFor(() => expect(screen.queryByTestId('save-expression')).toBeNull());
  const patches = () => sent('PATCH', `/servers/s1/stickers/${emoji.id}`).map(body);
  expect(patches()).toEqual([{ tags: ['kedi', 'uyku'] }]);
  await fireEvent.press(screen.getByTestId('expression-kedi'));
  await flip('item-copyable');
  await waitFor(() => expect(patches()[1]).toEqual({ copyable: true }));
  await waitFor(() => expect(screen.getByTestId('delete-expression')).toBeEnabled());
  await fireEvent.press(screen.getByTestId('delete-expression'));
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  await waitFor(() => expect(screen.queryByTestId('expression-kedi')).toBeNull());
});

test('copies an emoji from another server', async () => {
  be(Permissions.ManageExpressions);
  server.answers['GET /servers/s1/emojis'] = [];
  const other = { ...emoji, id: 'aaaaaaaaaaaaaaaa', server_id: 's2', name: 'kus', copyable: true };
  server.answers['GET /users/me/emojis'] = [
    other,
    { ...other, id: 'bbbbbbbbbbbbbbbb', name: 'gizli', copyable: false },
  ];
  server.answers['POST /servers/s1/emojis/clone'] = {
    ...other,
    id: 'cccccccccccccccc',
    server_id: 's1',
    cloned_from: other.id,
  };
  await visitSection('emojis');
  await push('server_create', { id: 's2', name: 'İş', icon_url: null });
  await fireEvent.press(await screen.findByTestId('copy-kus'));
  expect(await screen.findByTestId('expression-kus')).toBeTruthy();
  expect(screen.queryByTestId('copy-gizli')).toBeNull();
  await waitFor(() => expect(screen.getByTestId('copy-kus')).toBeDisabled());
});

test('sets the entrance sounds of the server and unmutes a member', async () => {
  be(Permissions.ManageSoundboard | Permissions.MuteMembers);
  const voice = { ...channel, id: 'v1', name: 'Oda', type: 'voice' };
  server.answers['GET /servers/s1/channels'] = [
    { category: { id: '', name: '', position: 0 }, channels: [voice] },
  ];
  const settings = {
    server_id: 's1',
    enabled: true,
    max_duration_ms: 3000,
    disabled_channel_ids: null,
  };
  server.answers['GET /servers/s1/entrance-settings'] = settings;
  server.answers['PATCH /servers/s1/entrance-settings'] = () => [500, 'no'];
  server.answers['PUT /servers/s1/channels/v1/entrance'] = ok;
  server.answers['GET /servers/s1/entrance-mutes'] = { user_ids: ['u1'] };
  server.answers['DELETE /servers/s1/entrance-mutes/u1'] = ok;
  await visitSection('entrance-sounds');
  await screen.findByTestId('entrance-enabled');
  await flip('entrance-enabled');
  await waitFor(() => expect(sent('PATCH', '/servers/s1/entrance-settings')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('entrance-Oda')).toBeEnabled());
  await flip('entrance-Oda');
  await waitFor(() =>
    expect(body(sent('PUT', '/servers/s1/channels/v1/entrance')[0])).toEqual({ enabled: false }),
  );
  await fireEvent.press(screen.getByTestId('unmute-u1'));
  expect(await screen.findByText(text('entrance:noMuted'))).toBeTruthy();
});

test('installs and revokes an application', async () => {
  be(Permissions.ManageApplications);
  const installed = {
    application_id: 'app1',
    application_name: 'Bot',
    server_id: 's1',
    scopes: ['send_response'],
    installed_by: 'u1',
    installed_at: '2026-01-01T00:00:00Z',
  };
  server.answers['GET /servers/s1/applications'] = { applications: [installed] };
  await visitSection('server-applications');
  expect(screen.queryByTestId('section-roles')).toBeNull();
  await fireEvent.changeText(await screen.findByTestId('application-id'), 'app1');
  await flip('application-respond');
  expect(screen.getByTestId('install-application')).toBeDisabled();
  await flip('application-read');
  await fireEvent.press(screen.getByTestId('install-application'));
  await waitFor(() =>
    expect(server.calls.some((call) => call.body.includes('read_message'))).toBe(true),
  );
  await fireEvent.press(await screen.findByTestId('revoke-app1'));
  server.answers['GET /servers/s1/applications'] = {
    applications: [{ ...installed, revoked_at: '2026-02-01T00:00:00Z' }],
  };
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  expect(await screen.findByText(text('settings:serverApplications.revokedState'))).toBeTruthy();
});
