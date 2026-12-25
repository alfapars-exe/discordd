import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { AppState, Linking } from 'react-native';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { push, sent, server, Socket } from '../../test/app';
import { be, flip, text } from '../servers/testing';
import {
  FakeRoom,
  joinVoice,
  media,
  openVoice,
  roomToken,
  settle,
  setUp,
  state,
  told,
  voiceChannel,
  waitWithAnswer,
} from './testing';

jest.mock('livekit-client', () => require('../../test/room').livekit());
setUp();

const speak = Permissions.ConnectVoice + Permissions.Speak + Permissions.ReadMessages;
const mod = Permissions.MuteMembers + Permissions.DeafenMembers + Permissions.MoveMembers;

/** In the room with someone else in it. */
async function withBora(...sources: string[]) {
  const room = await joinVoice();
  await push('voice_state_update', { ...state('u1', 'ada'), action: 'join' });
  await push('voice_state_update', { ...state('u2', 'bora'), action: 'join' });
  let bora!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (bora = room.enter('u2', ...sources)));
  return { room, bora };
}

test('shows who is there, who speaks and what is wrong with them', async () => {
  const { room, bora } = await withBora('microphone');
  expect(bora.getTrackPublication('microphone').subscribed).toBe(true);
  await act(async () => void room.emit('activeSpeakersChanged', [bora]));
  expect(screen.getByTestId('person-bora').props.accessibilityState.selected).toBe(true);
  await push('voice_state_update', {
    ...state('u2', 'bora', { is_server_muted: true, is_deafened: true }),
    action: 'update',
  });
  await act(async () => void room.emit('connectionQualityChanged', 'poor', bora));
  const label = screen.getByTestId('person-bora').props.accessibilityLabel;
  expect(label).toContain(text('voice:serverMuted'));
  expect(label).toContain(text('phone:servers.deafened'));
  expect(label).toContain(text('voice:connectionQualityPoor'));
  await push('voice_state_update', { ...state('u2', 'bora'), action: 'leave' });
  expect(screen.queryByTestId('person-bora')).toBeNull();
});

test('sets the volume of one person and silences them for oneself', async () => {
  const { bora } = await withBora('microphone');
  await fireEvent.press(screen.getByTestId('person-bora'));
  await fireEvent(screen.getByTestId('person-volume'), 'accessibilityAction', {
    nativeEvent: { actionName: 'decrement' },
  });
  expect(bora.volumes.microphone).toBe(0.95);
  await flip('person-quiet');
  expect(bora.volumes.microphone).toBe(0);
  await flip('person-quiet');
  // Without the right there is nothing to moderate.
  expect(screen.queryByTestId('person-server-mute')).toBeNull();
  expect(screen.queryByTestId('person-move')).toBeNull();
  expect(screen.queryByTestId('person-disconnect')).toBeNull();
  await fireEvent.press(screen.getByTestId('person-profile'));
  expect(screen.queryByTestId('person-volume')).toBeNull();
});

test('a moderator mutes, deafens, moves and sends out', async () => {
  be(speak + mod);
  server.answers['GET /servers/s1/entrance-mutes'] = { user_ids: [] };
  await withBora('microphone');
  await fireEvent.press(screen.getByTestId('person-bora'));
  await flip('person-server-mute');
  await flip('person-server-deafen');
  expect(told('voice_admin_state_update')).toEqual([
    { target_user_id: 'u2', is_server_muted: true },
    { target_user_id: 'u2', is_server_deafened: true },
  ]);
  expect(await screen.findByTestId('member-entrance-mute')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('person-move'));
  expect(screen.queryByTestId('person-move-Salon')).toBeNull();
  await fireEvent.press(screen.getByTestId('person-move-Mutfak'));
  expect(told('voice_move_user')).toEqual([{ target_user_id: 'u2', target_channel_id: 'v2' }]);
  await fireEvent.press(screen.getByTestId('person-bora'));
  await fireEvent.press(screen.getByTestId('person-disconnect'));
  expect(told('voice_disconnect_user')).toEqual([{ target_user_id: 'u2' }]);
});

test('server mute closes the microphone, and only a moderator opens it again', async () => {
  const { room } = await withBora();
  const { track } = room.localParticipant.getTrackPublication('microphone');
  const mine = (more: object) =>
    push('voice_state_update', { ...state('u1', 'ada', more), action: 'update' });
  await mine({ is_server_muted: true });
  await waitFor(() => expect(track.isMuted).toBe(true));
  expect(screen.getByTestId('voice-mute').props.accessibilityState.disabled).toBe(true);
  await mine({});
  await waitFor(() => expect(track.isMuted).toBe(false));
});

test('moved by a moderator, the page and the call go along', async () => {
  const room = await joinVoice();
  await push('voice_force_move', { ...roomToken('v2'), channel_id: 'v2', channel_name: 'Mutfak' });
  await waitFor(() => expect(useVoiceStore.getState().currentVoiceChannelId).toBe('v2'));
  await waitFor(() => expect(FakeRoom.last).not.toBe(room));
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  expect(room.state).toBe('disconnected');
  expect(media.live.size).toBe(1);
  expect(await screen.findByTestId('voice-leave')).toBeTruthy();
});

test('a channel without the right to connect cannot be joined', async () => {
  be(Permissions.ReadMessages);
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: '', name: '', position: 0 },
      channels: [voiceChannel('v1', 'Salon')],
    },
  ];
  await openVoice();
  expect((await screen.findByTestId('voice-join')).props.accessibilityState.disabled).toBe(true);
  expect(sent('POST', '/servers/s1/voice/token')).toHaveLength(0);
});

describe('the camera', () => {
  const video = 'video-u1-camera';

  test('goes on, pauses in the background, comes back and goes off', async () => {
    const { room } = await withBora();
    const listen = jest.spyOn(AppState, 'addEventListener');
    await fireEvent.press(screen.getByTestId('voice-camera'));
    expect(await screen.findByTestId(video)).toBeTruthy();
    expect(room.published).toEqual(['microphone', 'camera']);
    expect(media.live.size).toBe(2);

    const app = (now: string) =>
      act(async () =>
        listen.mock.calls
          .filter(([type]) => type === 'change')
          .slice(-1)
          .forEach(([, tell]) => tell(now as never)),
      );
    await app('background');
    await waitFor(() => expect(media.live.size).toBe(1));
    expect(screen.queryByTestId(video)).toBeNull();
    await app('active');
    expect(await screen.findByTestId(video)).toBeTruthy();

    await fireEvent.press(screen.getByTestId('voice-more'));
    await fireEvent.press(screen.getByTestId('voice-flip'));
    const { track } = room.localParticipant.getTrackPublication('camera');
    await waitFor(() =>
      expect(track.mediaStreamTrack.getSettings().facingMode).toBe('environment'),
    );
    await fireEvent.press(screen.getByTestId('voice-camera'));
    await waitFor(() => expect(media.live.size).toBe(1));
    expect(room.localParticipant.getTrackPublication('camera')).toBeUndefined();
  });

  test('says so when the other camera cannot be used, and keeps this one', async () => {
    const { room } = await withBora();
    await fireEvent.press(screen.getByTestId('voice-camera'));
    await screen.findByTestId(video);
    const track = room.localParticipant.getTrackPublication('camera').track.mediaStreamTrack;
    jest.spyOn(track, 'applyConstraints').mockRejectedValue(new Error('no such camera'));
    await fireEvent.press(screen.getByTestId('voice-more'));
    await fireEvent.press(screen.getByTestId('voice-flip'));
    await waitFor(() =>
      expect(useToastStore.getState().toasts.map(({ message }) => message)).toContain(
        text('phone:voice.flipFailed'),
      ),
    );
    expect(track.readyState).toBe('live');
    expect(screen.getByTestId(video)).toBeTruthy();
  });

  test('stays off when the person left before allowing it', async () => {
    await withBora();
    const allow = waitWithAnswer();
    await fireEvent.press(screen.getByTestId('voice-camera'));
    await fireEvent.press(screen.getByTestId('voice-leave'));
    await allow();
    await settle();
    expect(media.asked).not.toContain('camera');
    expect(media.live.size).toBe(0);
    expect(useVoiceStore.getState().isCameraEnabled).toBe(false);
  });

  test('says so when the phone does not allow it', async () => {
    const settings = jest.spyOn(Linking, 'openSettings').mockResolvedValue();
    await withBora();
    media.allowed.camera = false;
    await fireEvent.press(screen.getByTestId('voice-camera'));
    expect(await screen.findByText(text('phone:voice.noCamera'))).toBeTruthy();
    await fireEvent.press(screen.getByTestId('voice-settings-open'));
    expect(settings).toHaveBeenCalled();
    expect(useVoiceStore.getState().isCameraEnabled).toBe(false);
    expect(FakeRoom.last.published).toEqual(['microphone']);
  });

  test("another person's camera fills the screen on request", async () => {
    await withBora('camera');
    expect(await screen.findByTestId('video-u2-camera')).toBeTruthy();
    await fireEvent.press(screen.getByTestId('person-bora-full'));
    expect(screen.getAllByTestId('video-u2-camera')).toHaveLength(2);
    await fireEvent.press(screen.getByTestId('voice-full-close'));
    expect(screen.getAllByTestId('video-u2-camera')).toHaveLength(1);
  });
});

describe('sharing the screen', () => {
  test('starts after the phone said yes, tells the server, and stops', async () => {
    const { room } = await withBora();
    await fireEvent.press(screen.getByTestId('voice-screen'));
    await waitFor(() => expect(room.published).toEqual(['microphone', 'screen_share']));
    await waitFor(() =>
      expect(told('voice_state_update_request').at(-1)).toEqual({ is_streaming: true }),
    );
    // A short interruption does not ask the person again.
    await act(async () => void room.emit('reconnecting'));
    await act(async () => void room.emit('reconnected'));
    expect(media.asked.filter((one: string) => one === 'screen')).toHaveLength(1);

    // Stopped from the phone's own notification.
    const { track } = room.localParticipant.getTrackPublication('screen_share');
    await act(async () => track.mediaStreamTrack.end());
    await waitFor(() =>
      expect(told('voice_state_update_request').at(-1)).toEqual({ is_streaming: false }),
    );
    expect(useVoiceStore.getState().isStreaming).toBe(false);
  });

  test('refused by the person, nothing is shared or announced', async () => {
    const { room } = await withBora();
    media.allowed.screen = false;
    await fireEvent.press(screen.getByTestId('voice-screen'));
    await waitFor(() => expect(useVoiceStore.getState().isStreaming).toBe(false));
    expect(room.published).toEqual(['microphone']);
    expect(told('voice_state_update_request')).not.toContainEqual({ is_streaming: true });
  });

  test('another quality reaches a running share and stays after a loss of the connection', async () => {
    const { room } = await withBora();
    await act(async () => {
      useVoiceStore.getState().setScreenShareQuality('720p');
      useVoiceStore.getState().setScreenShareFps(30);
    });
    await fireEvent.press(screen.getByTestId('voice-screen'));
    const encoding = () =>
      room.localParticipant.getTrackPublication('screen_share')?.options.screenShareEncoding;
    await waitFor(() => expect(encoding()).toEqual({ maxBitrate: 1_500_000, maxFramerate: 30 }));
    const { mediaStreamTrack } = room.localParticipant.getTrackPublication('screen_share').track;

    await fireEvent.press(screen.getByTestId('voice-more'));
    await fireEvent.press(screen.getByTestId('voice-settings'));
    await fireEvent.press(await screen.findByTestId('screen-quality'));
    await fireEvent.press(await screen.findByTestId('screen-quality-1080p'));
    await fireEvent.press(await screen.findByTestId('screen-fps'));
    await fireEvent.press(await screen.findByTestId('screen-fps-60'));
    const better = { maxBitrate: 8_000_000, maxFramerate: 60 };
    await waitFor(() => expect(encoding()).toEqual(better));

    await act(async () => void room.emit('reconnecting'));
    await act(async () => void room.emit('reconnected'));
    await settle(300);
    expect(encoding()).toEqual(better);
    await act(async () => useVoiceStore.getState().setScreenShareFps(30));
    await waitFor(() => expect(encoding()).toEqual({ maxBitrate: 5_000_000, maxFramerate: 30 }));
    // The same picture all along: the person was asked once, and others saw it go on.
    const now = room.localParticipant.getTrackPublication('screen_share').track.mediaStreamTrack;
    expect(now).toBe(mediaStreamTrack);
    expect(now.enabled).toBe(true);
    expect(media.asked.filter((one: string) => one === 'screen')).toHaveLength(1);
    expect(told('voice_state_update_request')).not.toContainEqual({ is_streaming: false });
  });

  test('leaving ends it', async () => {
    const { room } = await withBora();
    await fireEvent.press(screen.getByTestId('voice-screen'));
    await waitFor(() => expect(room.published).toContain('screen_share'));
    await fireEvent.press(screen.getByTestId('voice-leave'));
    await waitFor(() => expect(media.live.size).toBe(0));
    expect(useVoiceStore.getState().isStreaming).toBe(false);
  });

  test("someone else's is fetched only when asked for", async () => {
    const { bora } = await withBora('screen_share', 'screen_share_audio');
    await push('voice_state_update', {
      ...state('u2', 'bora', { is_streaming: true }),
      action: 'update',
    });
    expect(bora.getTrackPublication('screen_share').subscribed).not.toBe(true);
    await fireEvent.press(screen.getByTestId('person-bora'));
    await fireEvent.press(screen.getByTestId('person-watch'));
    expect(await screen.findByTestId('screen-u2')).toBeTruthy();
    expect(bora.getTrackPublication('screen_share_audio').subscribed).toBe(true);
    await fireEvent.press(screen.getByTestId('screen-u2'));
    await fireEvent.press(screen.getByTestId('person-watch'));
    expect(screen.queryByTestId('screen-u2')).toBeNull();
    expect(bora.getTrackPublication('screen_share').subscribed).toBe(false);
  });
});

test('the volume of the music bot is only for this listener, and its page opens from the room', async () => {
  const room = await joinVoice();
  let bot!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (bot = room.enter('__music_bot__:v1', 'microphone')));
  let bora!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (bora = room.enter('u2', 'microphone')));
  const before = bora.volumes.microphone;
  const messages = Socket.last.sent.length;
  await act(async () => useVoiceStore.getState().setUserVolume('__music_bot__:v1', 40));
  expect(bot.volumes.microphone).toBe(0.4);
  expect(bora.volumes.microphone).toBe(before);
  expect(Socket.last.sent).toHaveLength(messages);
  await fireEvent.press(screen.getByTestId('voice-more'));
  await fireEvent.press(screen.getByTestId('voice-music'));
  expect(await screen.findByTestId('music-panel')).toBeTruthy();
  expect(room.state).toBe('connected');
});
