import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useEntranceStore } from '../../../../client/src/stores/entranceStore';
import { usePreferencesStore } from '../../../../client/src/stores/preferencesStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { DEFAULT_ENTRANCE_PRESET } from '../../../../client/src/utils/entrancePreset';
import { Permissions } from '../../../../client/src/utils/permissions';
import { be, text, visit } from '../../servers/testing';
import { push, sent, server } from '../../../test/app';
import { decodeAs, fields, pickSound, played } from '../soundboard/testing';

const mockClip = (id: string, name = 'Gong') => ({
  id,
  name,
  url: '/api/uploads/entrance/0123456789abcdef.wav',
  duration_ms: 1200,
  size: 57644,
  created_at: '2026-12-01T09:00:00Z',
});
// The settings and the member menu are other areas: this page shows only the parts.
let mockUser = 'u2';
jest.mock('../routes', () => {
  const { useState } = jest.requireActual('react');
  const { ScrollView } = jest.requireActual('react-native');
  const { Menu } = jest.requireActual('../../ui/Menu');
  const { Button } = jest.requireActual('../../ui/controls');
  const { DEFAULT_ENTRANCE_PRESET: preset } = jest.requireActual(
    '../../../../client/src/utils/entrancePreset',
  );
  const { ClipPreview, ClipUploader, PresetPreview, useEntranceMute } = jest.requireActual('.');
  const Page = () => {
    const [open, setOpen] = useState(false);
    const mute = useEntranceMute({ serverId: 's1', userId: mockUser, name: 'Bora' }, open);
    return (
      <ScrollView>
        <ClipUploader />
        <ClipPreview clip={mockClip('c1')} />
        <PresetPreview preset={preset} testID="preset-preview" />
        <Button title="menu" onPress={() => setOpen(true)} testID="menu" />
        <Menu open={open} onClose={() => setOpen(false)} items={[mute]} />
      </ScrollView>
    );
  };
  return { voicePages: [{ name: 'Voice', component: Page }] };
});

const path = '/users/me/entrance-sounds';
const mutes = '/servers/s1/entrance-mutes';
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const open = async (permissions: number = Permissions.MuteMembers) => {
  be(permissions);
  await visit('Voice', { serverId: 's1', channelId: 'v1', name: 'Oda' });
};

let restore: () => void;
beforeEach(() => {
  mockUser = 'u2';
  restore = decodeAs(8);
});
afterEach(() => {
  restore();
  jest.restoreAllMocks();
});

test('a file becomes a clip of at most five seconds with a name', async () => {
  const forms: Record<string, unknown>[] = [];
  const real = globalThis.fetch;
  jest.spyOn(globalThis, 'fetch').mockImplementation((url, init) => {
    if (init?.method === 'POST' && String(url).endsWith(path)) forms.push(fields(init.body));
    return real(url as string, init);
  });
  server.answers[`POST ${path}`] = () => [201, mockClip('new', 'Fanfar')];
  await open();
  await pickSound('Fanfar.m4a');
  expect(await screen.findByTestId('clip-length')).toHaveTextContent(/5\.0/);
  await fireEvent.changeText(screen.getByTestId('clip-new-name'), ' ');
  expect(screen.getByTestId('clip-upload')).toBeDisabled();
  await fireEvent.changeText(screen.getByTestId('clip-new-name'), ' Fanfar ');
  await press('clip-start-forward');
  await press('clip-upload');
  await waitFor(() => expect(useEntranceStore.getState().sounds).toHaveLength(1));
  expect(forms).toEqual([
    { name: 'Fanfar', file: expect.objectContaining({ name: 'clip.wav', type: 'audio/wav' }) },
  ]);
  // The form is empty again.
  expect(screen.queryByTestId('clip-upload')).toBeNull();
});

test('a refused or unreadable clip is said, and five are enough', async () => {
  server.answers[`POST ${path}`] = () => [413, 'too large'];
  await open();
  await pickSound('broken.ogg', '');
  expect(await screen.findByTestId('clip-unreadable')).toBeTruthy();
  await pickSound('Fanfar.m4a');
  await press('clip-upload');
  expect(await screen.findByTestId('clip-problem')).toHaveTextContent(
    text('entrance:errors.tooLarge'),
  );
  expect(screen.getByTestId('clip-upload')).toBeEnabled();
  await act(async () =>
    useEntranceStore.setState({ sounds: ['1', '2', '3', '4', '5'].map((id) => mockClip(id)) }),
  );
  expect(screen.getByText(text('entrance:errors.limit'))).toBeTruthy();
  expect(screen.queryByTestId('clip-choose')).toBeNull();
});

test('a clip and a ready-made sound are tried, one at a time', async () => {
  await open();
  const label = (id: string) => screen.getByTestId(id).props.accessibilityLabel;
  await press('clip-preview-c1');
  await waitFor(() => expect(played).toHaveLength(1));
  expect(label('clip-preview-c1')).toBe(`${text('entrance:stop')}: Gong`);
  await press('preset-preview');
  expect(label('clip-preview-c1')).toBe(`${text('entrance:preview')}: Gong`);
  expect(played[0]!.stop).toHaveBeenCalled();
  expect(label('preset-preview')).toBe(text('entrance:stop'));
  await waitFor(() => expect(label('preset-preview')).toBe(text('entrance:preview')), {
    timeout: DEFAULT_ENTRANCE_PRESET.duration_ms + 1000,
  });
});

test('a clip that cannot be loaded is said', async () => {
  await open();
  const real = globalThis.fetch;
  jest
    .spyOn(globalThis, 'fetch')
    .mockImplementation(async (url, init) =>
      String(url).endsWith('.wav') ? new Response('', { status: 404 }) : real(url as string, init),
    );
  await press('clip-preview-c1');
  expect(await screen.findByText(text('soundboard:playbackFailed'))).toBeTruthy();
  expect(played).toHaveLength(0);
});

test('somebody’s clip is heard on entering, unless the listener turned that off', async () => {
  await open();
  await act(async () =>
    useVoiceStore.setState({
      currentVoiceServerId: 's1',
      currentVoiceChannelId: 'v1',
      isDeafened: false,
    }),
  );
  const enters = () =>
    push('entrance_sound_play', {
      channel_id: 'v1',
      user_id: 'u2',
      kind: 'clip',
      sound_url: mockClip('x').url,
      play_ms: 1200,
    });
  await enters();
  await waitFor(() => expect(played).toHaveLength(1));
  await act(async () =>
    usePreferencesStore.setState({ data: { entrance_sounds: { enabled: false, volume: 70 } } }),
  );
  await enters();
  await act(async () => {});
  expect(played).toHaveLength(1);
  await act(async () =>
    useVoiceStore.setState({ currentVoiceServerId: null, currentVoiceChannelId: null }),
  );
});

test('a moderator mutes and unmutes a member; a refusal is said', async () => {
  let muted: string[] = [];
  server.answers[`GET ${mutes}`] = () => [200, { user_ids: muted }];
  server.answers[`PUT ${mutes}/u2`] = () => [200, null];
  server.answers[`DELETE ${mutes}/u2`] = () => [403, 'role hierarchy'];
  await open();
  await press('menu');
  await press('member-entrance-mute');
  expect(await screen.findByText(text('entrance:mutedToast', { name: 'Bora' }))).toBeTruthy();
  muted = ['u2'];
  await press('menu');
  expect(await screen.findByText(text('entrance:unmuteEntrance'))).toBeTruthy();
  await press('member-entrance-mute');
  expect(await screen.findByText(text('entrance:errors.generic'))).toBeTruthy();
  expect(sent('PUT', `${mutes}/u2`)).toHaveLength(1);
});

test.each([
  ['without the permission', 'u2', 0],
  ['for oneself', 'u1', Permissions.MuteMembers],
])('the mute is not offered %s', async (_name, member, permissions) => {
  mockUser = member;
  await open(permissions);
  await press('menu');
  await act(async () => {});
  expect(screen.queryByTestId('member-entrance-mute')).toBeNull();
  expect(sent('GET', mutes)).toHaveLength(0);
});
