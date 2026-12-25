import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { playSoundboardAudio } from '../../../../client/src/audio/soundboardPlayback';
import { useEmojiStore } from '../../../../client/src/stores/emojiStore';
import { useSoundboardStore } from '../../../../client/src/stores/soundboardStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { ServerEmoji } from '../../../../client/src/types/expression';
import { Permissions } from '../../../../client/src/utils/permissions';
import { be, body, text, visit } from '../../servers/testing';
import { push, sent, server, type Call } from '../../../test/app';
import { moveEnd } from './range';
import { decodeAs, fields, pickSound, played } from './testing';

// The room is not part of this area: its page shows only the soundboard here.
let mockPart: 'sheet' | 'admin' = 'sheet';
const mockClose = jest.fn();
jest.mock('../routes', () => {
  const { ScrollView } = jest.requireActual('react-native');
  const { SoundboardAdmin, SoundboardSheet } = jest.requireActual('.');
  const Room = () => (
    <ScrollView>
      {mockPart === 'sheet' ? (
        <SoundboardSheet open onClose={mockClose} />
      ) : (
        <SoundboardAdmin serverId="s1" />
      )}
    </ScrollView>
  );
  return { voicePages: [{ name: 'Voice', component: Room }] };
});

const path = '/servers/s1/soundboard/sounds';
const sound = (id: string, name: string, more: object = {}) => ({
  id,
  server_id: 's1',
  name,
  emoji: null,
  file_url: `/api/uploads/soundboard/${id}.wav`,
  file_size: 9000,
  duration_ms: 1500,
  uploaded_by: 'u1',
  created_at: '2026-12-01T09:00:00Z',
  uploader_username: 'ada',
  ...more,
});
const all = [sound('a', 'Gong'), sound('b', 'Korna'), sound('c', 'Alkış'), sound('d', 'Davul')];
const everything = Permissions.UseSoundboard + Permissions.ManageSoundboard;
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const step = async (id: string, actionName: 'increment' | 'decrement') =>
  fireEvent(await screen.findByTestId(id), 'accessibilityAction', { nativeEvent: { actionName } });

async function open(part: 'sheet' | 'admin', permissions = everything) {
  mockPart = part;
  be(permissions);
  server.answers[`GET ${path}`] ??= all;
  await visit('Voice', { serverId: 's1', channelId: 'v1', name: 'Oda' });
  await act(async () => {
    useVoiceStore.setState(
      part === 'sheet'
        ? { currentVoiceServerId: 's1', currentVoiceChannelId: 'v1', isDeafened: false }
        : { currentVoiceServerId: null, currentVoiceChannelId: null, isDeafened: false },
    );
  });
}

let restore: () => void;
beforeEach(() => {
  restore = decodeAs(10);
  useSoundboardStore.setState({ volume: 0.5, muted: false });
});
afterEach(async () => {
  restore();
  await act(async () => {
    useVoiceStore.setState({ currentVoiceServerId: null, currentVoiceChannelId: null });
  });
});

test('an emoji of a server cannot stand for a sound', async () => {
  const kedi = { id: '0123456789abcdef', server_id: 's1', name: 'drumcat', animated: false };
  await open('admin');
  await act(async () => useEmojiStore.setState({ byServer: { s1: [kedi as ServerEmoji] } }));
  await press('sound-edit-a');
  await press('sound-emoji');
  await fireEvent.changeText(await screen.findByTestId('emoji-search'), 'drum');
  expect(screen.getByTestId('emoji-drum_with_drumsticks')).toBeTruthy();
  expect(screen.queryByTestId('emoji-drumcat')).toBeNull();
});

async function pickDrum() {
  await press('sound-emoji');
  await fireEvent.changeText(await screen.findByTestId('emoji-search'), 'drum');
  await press('emoji-drum_with_drumsticks');
  expect(screen.queryByTestId('emoji-picker')).toBeNull();
}

test('sounds are searched and played, and who plays one is shown', async () => {
  await open('sheet');
  await press('sound-a');
  await waitFor(() => expect(sent('POST', `${path}/a/play`)).toHaveLength(1));
  await push('soundboard_play', {
    sound_id: 'a',
    sound_name: 'Gong',
    sound_url: '/api/uploads/soundboard/a.wav',
    user_id: 'u2',
    username: 'bora',
    server_id: 's1',
    channel_id: 'v1',
  });
  expect(await screen.findByTestId('sound-playing-a')).toHaveTextContent('bora');
  await act(async () => played[0]!.onended!());
  expect(screen.queryByTestId('sound-playing-a')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('soundboard-search'), 'kor');
  expect(screen.queryByTestId('sound-a')).toBeNull();
  expect(screen.getByTestId('sound-b')).toBeTruthy();
  await fireEvent.changeText(screen.getByTestId('soundboard-search'), 'yok');
  expect(screen.getByText(text('soundboard:noResults'))).toBeTruthy();
});

test('its volume is this person’s own', async () => {
  await open('sheet');
  await step('soundboard-volume', 'increment');
  expect(useSoundboardStore.getState().volume).toBeCloseTo(0.55);
  await press('soundboard-mute');
  expect(useSoundboardStore.getState().muted).toBe(true);
  await step('soundboard-volume', 'increment');
  expect(useSoundboardStore.getState()).toMatchObject({ muted: false, volume: 0.05 });
});

test('changes by others appear at once', async () => {
  await open('sheet');
  await screen.findByTestId('sound-a');
  await push('soundboard_sound_create', sound('e', 'Zil'));
  await push('soundboard_sound_update', sound('a', 'Büyük gong'));
  await push('soundboard_sound_delete', { id: 'b', server_id: 's1' });
  expect(screen.getByText('Zil')).toBeTruthy();
  expect(screen.getByText('Büyük gong')).toBeTruthy();
  expect(screen.queryByTestId('sound-b')).toBeNull();
});

test('without the permissions nothing can be played or changed', async () => {
  await open('sheet', Permissions.ReadMessages);
  expect(await screen.findByTestId('sound-a')).toBeDisabled();
  expect(screen.queryByTestId('soundboard-add')).toBeNull();
  expect(screen.queryByTestId('sound-edit-a')).toBeNull();
});

test('a refused sound and a failed list are said, and the list is asked again', async () => {
  server.answers[`POST ${path}/a/play`] = () => [429, 'slow down'];
  await open('sheet');
  await press('sound-a');
  expect(await screen.findByText(text('soundboard:playFailed'))).toBeTruthy();
  server.answers[`GET ${path}`] = () => [500, 'down'];
  await act(async () => {
    useSoundboardStore.setState({ sounds: [] });
    await useSoundboardStore.getState().fetchSounds();
  });
  server.answers[`GET ${path}`] = all;
  // Said once, with the way to ask again.
  expect(screen.getAllByText(text('soundboard:loadFailed'))).toHaveLength(1);
  await press('retry');
  expect(await screen.findByTestId('sound-a')).toBeTruthy();
});

test('a file is cut, listened to and uploaded', async () => {
  const forms: Record<string, unknown>[] = [];
  const real = globalThis.fetch;
  jest.spyOn(globalThis, 'fetch').mockImplementation((url, init) => {
    if (init?.method === 'POST' && String(url).endsWith(path)) forms.push(fields(init.body));
    return real(url as string, init);
  });
  let full = true;
  server.answers[`POST ${path}`] = () => (full ? [400, 'full'] : [201, sound('n', 'Uzun ses')]);
  await open('sheet');
  await press('soundboard-add');
  expect(await screen.findByTestId('sound-save')).toBeDisabled();
  await pickSound('Uzun ses.mp3');
  // Ten seconds are too long: the first seven are kept until one end is moved.
  expect(await screen.findByTestId('clip-length')).toHaveTextContent(/7\.0/);
  expect(screen.getByTestId('sound-name').props.value).toBe('Uzun ses');
  await press('clip-end-forward');
  await step('clip-start', 'increment');
  expect(screen.getByTestId('clip-length')).toHaveTextContent(/6\.9/);
  await press('clip-play');
  expect(played.at(-1)!.start).toHaveBeenCalledWith(0, 0.2, 6.9);
  expect(screen.getByLabelText(text('soundboard:stop'))).toBeTruthy();
  await act(async () => played.at(-1)!.onended!());
  expect(screen.getByLabelText(text('soundboard:preview'))).toBeTruthy();
  await pickDrum();
  await press('sound-save');
  expect(await screen.findByTestId('sound-problem')).toHaveTextContent('full');
  full = false;
  await press('sound-save');
  expect(await screen.findByTestId('sound-n')).toBeTruthy();
  expect(forms[1]).toMatchObject({
    name: 'Uzun ses',
    duration_ms: '6900',
    emoji: '🥁',
    file: expect.objectContaining({ name: 'Uzun ses.wav', type: 'audio/wav' }),
  });
  jest.mocked(globalThis.fetch).mockRestore();
});

test('a file the phone cannot read is said, and a muted soundboard cannot be tried', async () => {
  await open('sheet');
  await press('soundboard-add');
  await pickSound('broken.ogg', '');
  expect(await screen.findByTestId('clip-unreadable')).toHaveTextContent(
    text('soundboard:readError'),
  );
  await pickSound('fine.mp3');
  await screen.findByTestId('clip-length');
  expect(screen.queryByTestId('clip-unreadable')).toBeNull();
  await act(async () => useSoundboardStore.setState({ muted: true }));
  await press('clip-play');
  expect(played).toHaveLength(0);
  expect(screen.getByText(text('soundboard:previewUnavailable'))).toBeTruthy();
});

test('in the settings a sound is renamed and deleted without being in a call', async () => {
  server.answers[`PATCH ${path}/a`] = (call: Call) => [200, sound('a', '', body(call))];
  let down = true;
  server.answers[`DELETE ${path}/a`] = () => (down ? [500, 'down'] : [200, null]);
  await open('admin');
  await press('sound-edit-a');
  await fireEvent.changeText(screen.getByTestId('sound-name'), ' Büyük gong ');
  await press('sound-save');
  expect(await screen.findByText('🔊 Büyük gong')).toBeTruthy();
  await press('sound-edit-a');
  await pickDrum();
  await press('sound-save');
  expect(await screen.findByText('🥁 Büyük gong')).toBeTruthy();
  await press('sound-edit-a');
  await press('sound-emoji-remove');
  await press('sound-save');
  expect(await screen.findByText('🔊 Büyük gong')).toBeTruthy();
  await press('sound-edit-a');
  await press('sound-delete');
  await press('sound-delete-yes');
  expect(await screen.findByTestId('sound-problem')).toHaveTextContent(
    text('soundboard:deleteFailed'),
  );
  down = false;
  await press('sound-delete-yes');
  await waitFor(() => expect(screen.queryByTestId('sound-delete-yes')).toBeNull());
  expect(await screen.findByTestId('sound-edit-b')).toBeTruthy();
  expect(screen.queryByTestId('sound-edit-a')).toBeNull();
  expect(sent('PATCH', `${path}/a`).map(body)).toEqual([
    { name: 'Büyük gong' },
    { name: 'Büyük gong', emoji: '🥁' },
    { name: 'Büyük gong', emoji: '🔊' },
  ]);
});

test('the settings say when the list failed or is empty', async () => {
  server.answers[`GET ${path}`] = () => [500, 'down'];
  await open('admin');
  await screen.findByTestId('retry');
  server.answers[`GET ${path}`] = [];
  await press('retry');
  expect(await screen.findByText(new RegExp(text('soundboard:noSounds')))).toBeTruthy();
});

test('the settings refuse somebody who may not manage the sounds', async () => {
  await open('admin', Permissions.UseSoundboard);
  expect(await screen.findByText(text('settings:noPermission'))).toBeTruthy();
  expect(screen.queryByTestId('soundboard-add')).toBeNull();
});

test('one end pushes the other when the piece gets too short or too long', () => {
  const limits = { total: 10000, max: 7000 };
  expect(moveEnd({ start: 0, end: 7000 }, 'end', 9000, limits)).toEqual({ start: 2000, end: 9000 });
  expect(moveEnd({ start: 2000, end: 9000 }, 'start', 0, limits)).toEqual({ start: 0, end: 7000 });
  expect(moveEnd({ start: 0, end: 1000 }, 'start', 5000, limits)).toEqual({
    start: 5000,
    end: 5200,
  });
  expect(moveEnd({ start: 500, end: 900 }, 'end', -5, limits)).toEqual({ start: 0, end: 200 });
  expect(moveEnd({ start: 0, end: 90 }, 'end', 50, { total: 90, max: 7000 })).toEqual({
    start: 0,
    end: 90,
  });
});

describe('a file played by the shared code', () => {
  const options = { outputDevice: 'default', volume: 0.4, isCurrent: () => true };
  test('starts where it is told and tells when it has ended', async () => {
    const onStop = jest.fn();
    const player = playSoundboardAudio('/api/uploads/a.wav', {
      ...options,
      startAt: 1.5,
      onStop,
      onFailure: jest.fn(),
    });
    await player.ready;
    expect(played[0]!.start).toHaveBeenCalledWith(0, 1.5);
    played[0]!.onended!();
    expect(onStop).toHaveBeenCalledTimes(1);
  });
  test('never starts when it was stopped while loading', async () => {
    const player = playSoundboardAudio('/api/uploads/a.wav', {
      ...options,
      onStop: jest.fn(),
      onFailure: jest.fn(),
    });
    player.stop();
    await expect(player.ready).rejects.toThrow();
    await act(async () => {});
    expect(played).toHaveLength(0);
  });
  test('says when the file is not there', async () => {
    const onFailure = jest.fn();
    jest.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response('', { status: 404 }));
    const player = playSoundboardAudio('/api/uploads/a.wav', {
      ...options,
      onStop: jest.fn(),
      onFailure,
    });
    await expect(player.ready).rejects.toThrow('404');
    expect(onFailure).toHaveBeenCalledTimes(1);
  });
});
