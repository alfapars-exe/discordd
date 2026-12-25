import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { Platform } from 'react-native';
import { DisconnectReason, RoomEvent } from 'livekit-client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { push, sent, server } from '../../test/app';
import { page } from '../dm/testing';
import { navigation } from '../navigation';
import { chooseOutput } from './audioOutput';
import { text } from '../servers/testing';
import {
  askedBefore,
  FakeRoom,
  joinVoice,
  media,
  openVoice,
  phone,
  service,
  settle,
  setUp,
  state,
  told,
} from './testing';

jest.mock('livekit-client', () => require('../../test/room').livekit());
setUp();

/** Neither device, sound nor service may outlive a call. */
async function allStopped() {
  await waitFor(() => expect(service.at(-1)).toBe('stop'));
  expect(phone.sound.at(-1)).toBe('stop');
  expect(media.live.size).toBe(0);
  expect(FakeRoom.last.state).toBe('disconnected');
}

test('joins encrypted with the microphone, and leaving stops everything', async () => {
  const room = await joinVoice();
  expect(room.connections).toEqual([
    expect.objectContaining({
      url: 'wss://media.test',
      options: expect.objectContaining({ autoSubscribe: false }),
    }),
  ]);
  expect(told('voice_join')).toEqual([expect.objectContaining({ channel_id: 'v1' })]);
  // The cryptor ran before the track was published.
  expect(phone.webrtc.log.filter((line: string) => line.startsWith('send'))).toEqual([
    expect.stringMatching(/index 1$/),
    expect.stringMatching(/on$/),
  ]);
  await waitFor(() => expect(service).toEqual(['start']));
  expect(phone.sound).toEqual(['start']);

  await fireEvent.press(screen.getByTestId('voice-leave'));
  await allStopped();
  expect(told('voice_leave')).toHaveLength(1);
  expect(useVoiceStore.getState().currentVoiceChannelId).toBeNull();
});

test('sends nothing before the encryption is confirmed', async () => {
  // The room connects but its encryption is never confirmed.
  const connect = jest
    .spyOn(FakeRoom.prototype, 'connect')
    .mockImplementation(async function (this: FakeRoom) {
      this.setState('connecting');
    });
  await openVoice();
  await waitFor(() => expect(connect).toHaveBeenCalled());
  await settle(50);
  // Only the question for permission opened the microphone, and closed it again.
  expect(media.live.size).toBe(0);
  expect(FakeRoom.last.published).toEqual([]);
  await expect(FakeRoom.last.localParticipant.publishTrack(new Track() as never)).rejects.toThrow(
    'not admitted',
  );
  expect(screen.getByTestId('voice-camera').props.accessibilityState.disabled).toBe(true);
});

class Track {
  mediaStreamTrack = { enabled: true, addEventListener() {} };
  stop() {}
}

test('a cryptor that does not start ends the connection', async () => {
  phone.webrtc.broken = true;
  await openVoice();
  await waitFor(() => expect(FakeRoom.last?.state).toBe('disconnected'));
  expect(await screen.findByText(/Güvenli ses bağlantısı kurulamadı/)).toBeTruthy();
  await waitFor(() => expect(media.live.size).toBe(0));
  await fireEvent.press(screen.getByTestId('voice-recovery-leave'));
  await allStopped();
});

test('says so when the microphone is not allowed, and asks for no place', async () => {
  media.allowed.microphone = false;
  await openVoice();
  expect(await screen.findByText(text('phone:voice.noMicrophone'))).toBeTruthy();
  expect(sent('POST', '/servers/s1/voice/token')).toHaveLength(0);
  media.allowed.microphone = true;
  await fireEvent.press(screen.getByTestId('voice-join'));
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
  expect(screen.queryByText(text('phone:voice.noMicrophone'))).toBeNull();
});

test('a full channel stays a page with a way to try again', async () => {
  server.answers['POST /servers/s1/voice/token'] = () => [403, 'voice channel is full'];
  await openVoice();
  expect(await screen.findByTestId('voice-join')).toBeTruthy();
  await waitFor(() => expect(sent('POST', '/servers/s1/voice/token')).toHaveLength(1));
  expect(FakeRoom.last).toBeUndefined();
  expect(service).toEqual([]);
  expect(told('voice_join')).toEqual([]);
});

test('sent out by a moderator, everything stops and the page offers to join again', async () => {
  const room = await joinVoice();
  await push('voice_force_disconnect', {});
  await allStopped();
  expect(FakeRoom.all).toEqual([room]);
  expect(await screen.findByTestId('voice-join')).toBeTruthy();
});

test('sent out for being away, it says why above every page', async () => {
  await joinVoice();
  await push('voice_afk_kick', { channel_name: 'Salon', server_name: 'Ev' });
  await allStopped();
  await fireEvent.press(await screen.findByTestId('afk-dismiss'));
  expect(screen.queryByTestId('afk-dismiss')).toBeNull();
});

test('a lost connection comes back by itself, encrypted anew', async () => {
  const room = await joinVoice();
  await act(async () => room.drop(DisconnectReason.STATE_MISMATCH));
  expect(await screen.findByText(/Yeniden bağlanıyoruz/)).toBeTruthy();
  await waitFor(() => expect(FakeRoom.last).not.toBe(room), { timeout: 2000 });
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  expect(media.live.size).toBe(1);
  expect(screen.queryByText(/Yeniden bağlanıyoruz/)).toBeNull();
  // One call all along, for the phone.
  expect(service).toEqual(['start']);
});

test('nothing is sent while the connection is interrupted', async () => {
  const room = await joinVoice();
  await act(async () => void room.emit(RoomEvent.Reconnecting));
  expect([...media.live].filter((track: any) => track.enabled)).toEqual([]);
  await act(async () => void room.emit(RoomEvent.Reconnected));
  await waitFor(() => expect(room.published).toEqual(['microphone', 'microphone']));
  expect(media.live.size).toBe(1);
});

test('signing out in a call ends it', async () => {
  await joinVoice();
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
  await allStopped();
});

test('left while the phone still starts, nothing stays on', async () => {
  await openVoice();
  await fireEvent.press(await screen.findByTestId('voice-leave'));
  await settle(50);
  expect(media.live.size).toBe(0);
  expect(service.at(-1)).not.toBe('start');
  expect(useVoiceStore.getState().currentVoiceChannelId).toBeNull();
});

test('the strip above the tabs mutes, opens the page and leaves', async () => {
  const room = await joinVoice();
  await push('voice_state_update', { ...state('u1', 'ada'), action: 'join' });
  await fireEvent.press(screen.getByTestId('voice-mute'));
  expect(told('voice_state_update_request').at(-1)).toMatchObject({ is_muted: true });
  const track = room.localParticipant.getTrackPublication('microphone').track;
  await waitFor(() => expect(track.isMuted).toBe(true));
  await fireEvent.press(screen.getByTestId('voice-bar-mute', { includeHiddenElements: true }));
  await waitFor(() => expect(track.isMuted).toBe(false));
  await fireEvent.press(screen.getByTestId('voice-bar-leave', { includeHiddenElements: true }));
  await allStopped();
  expect(screen.queryByTestId('voice-bar', { includeHiddenElements: true })).toBeNull();
});

test('push to talk opens the microphone only while the button is held', async () => {
  const room = await joinVoice();
  const track = room.localParticipant.getTrackPublication('microphone').track;
  await act(async () => useVoiceStore.getState().setInputMode('push_to_talk'));
  await waitFor(() => expect(track.isMuted).toBe(true));
  await fireEvent(await screen.findByTestId('voice-talk'), 'pressIn');
  await waitFor(() => expect(track.isMuted).toBe(false));
  await fireEvent(screen.getByTestId('voice-talk'), 'pressOut');
  await waitFor(() => expect(track.isMuted).toBe(true));
  // Muted, the button does nothing.
  await fireEvent.press(screen.getByTestId('voice-mute'));
  expect(screen.getByTestId('voice-talk').props.accessibilityState.disabled).toBe(true);
  await act(async () => useVoiceStore.getState().setInputMode('voice_activity'));
});

test('asks for the microphone before the phone keeps the call going', async () => {
  await joinVoice();
  await waitFor(() => expect(askedBefore).toEqual([['microphone']]));
});

test('goes on below other pages, and the strip leads back to its channel', async () => {
  const room = await joinVoice();
  expect(screen.queryByTestId('voice-bar')).toBeNull();
  await act(async () => navigation.navigate('Tabs', { screen: 'Messages' }));
  expect(page()?.name).not.toBe('Voice');
  expect(room.state).toBe('connected');
  expect(media.live.size).toBe(1);
  await fireEvent.press(await screen.findByTestId('voice-bar-mute'));
  expect(useVoiceStore.getState().isMuted).toBe(true);
  expect(screen.getByTestId('voice-bar')).toHaveTextContent(/Salon/);
  await fireEvent.press(screen.getByTestId('voice-bar'));
  expect(page()).toMatchObject({ name: 'Voice', params: { serverId: 's1', channelId: 'v1' } });
  expect(screen.queryByTestId('voice-bar')).toBeNull();
  expect(FakeRoom.all).toEqual([room]);
  await act(async () => navigation.navigate('Tabs', { screen: 'Messages' }));
  await fireEvent.press(await screen.findByTestId('voice-bar-leave'));
  await allStopped();
});

test('push to talk lets go when the app leaves the screen', async () => {
  const room = await joinVoice();
  const track = room.localParticipant.getTrackPublication('microphone').track;
  await act(async () => useVoiceStore.getState().setInputMode('push_to_talk'));
  await fireEvent(await screen.findByTestId('voice-talk'), 'pressIn');
  await waitFor(() => expect(track.isMuted).toBe(false));
  // What src/client/globals.ts makes of an app in the background.
  await act(async () => void window.dispatchEvent(new Event('blur')));
  await waitFor(() => expect(track.isMuted).toBe(true));
  await act(async () => useVoiceStore.getState().setInputMode('voice_activity'));
});

test('comes back after a loss as it was, below whatever page is open', async () => {
  await joinVoice();
  await act(async () => useVoiceStore.getState().setMicProfile('muzik'));
  await fireEvent.press(screen.getByTestId('voice-mute'));
  await act(async () => navigation.navigate('Tabs', { screen: 'Messages' }));
  const before = page();
  const room = FakeRoom.last;
  await act(async () => room.drop(DisconnectReason.STATE_MISMATCH));
  expect(await screen.findByText(/Yeniden bağlanıyoruz/)).toBeTruthy();
  await waitFor(() => expect(FakeRoom.last).not.toBe(room), { timeout: 2000 });
  await waitFor(() => expect(FakeRoom.last.state).toBe('connected'));
  await waitFor(() => expect(screen.queryByText(/Yeniden bağlanıyoruz/)).toBeNull());
  await settle(50);
  expect(page()).toEqual(before);
  expect(useVoiceStore.getState()).toMatchObject({
    currentVoiceChannelId: 'v1',
    micProfile: 'muzik',
    isMuted: true,
  });
  // Muted before, nothing is sent after it either.
  const microphone = FakeRoom.last.localParticipant.getTrackPublication('microphone');
  expect(microphone?.isMuted ?? true).toBe(true);
  await fireEvent.press(await screen.findByTestId('voice-bar'));
  expect(page()).toMatchObject({ name: 'Voice', params: { channelId: 'v1' } });
  await act(async () => useVoiceStore.getState().setMicProfile('konusma'));
});

test('a new connection keeps the devices, the filters and how loud the others are', async () => {
  const record = jest.spyOn(navigator.mediaDevices, 'getUserMedia');
  const room = await joinVoice();
  await act(async () => useVoiceStore.getState().setNoiseReduction(false));
  await act(async () => void room.enter('u2', 'microphone'));
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 50));
  await act(() => chooseOutput('earpiece'));
  await waitFor(() => expect(media.live.size).toBe(1));
  const sound = [...phone.sound];
  expect(sound).toEqual(['start', 'output earpiece']);
  record.mockClear();
  await act(async () => room.drop(DisconnectReason.STATE_MISMATCH));
  await waitFor(() => expect(FakeRoom.last).not.toBe(room), { timeout: 2000 });
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  expect(record.mock.calls.at(-1)![0]!.audio).toMatchObject({ noiseSuppression: false });
  let bora!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (bora = FakeRoom.last.enter('u2', 'microphone')));
  expect(bora.getTrackPublication('microphone').subscribed).toBe(true);
  await waitFor(() =>
    expect(bora.volumes.microphone).toBeCloseTo(
      (useVoiceStore.getState().masterVolume * 50) / 10_000,
    ),
  );
  // The phone's sound was never let go, so it still goes where it was sent.
  expect(phone.sound).toEqual(sound);
  expect(service).toEqual(['start']);
  await act(async () => useVoiceStore.getState().setNoiseReduction(true));
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 100));
});

test('an iPhone is in the room as it was asked to be, and says so', async () => {
  jest.replaceProperty(Platform, 'OS', 'ios');
  useVoiceStore.setState({ isMuted: true, isDeafened: true });
  await openVoice();
  await waitFor(() => expect(FakeRoom.last?.state).toBe('connected'));
  const room = FakeRoom.last;
  let bora!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (bora = room.enter('u2', 'microphone')));
  const sending = () => {
    const mine = room.localParticipant.getTrackPublication('microphone');
    return !!mine && !mine.isMuted;
  };
  await settle(50);
  expect(sending()).toBe(false);
  await waitFor(() => expect(bora.volumes.microphone).toBe(0));
  await fireEvent.press(screen.getByTestId('voice-deafen'));
  await waitFor(() => expect(bora.volumes.microphone).toBeGreaterThan(0));
  if (useVoiceStore.getState().isMuted) await fireEvent.press(screen.getByTestId('voice-mute'));
  await waitFor(() => expect(sending()).toBe(true));
  await push('voice_state_update', {
    ...state('u1', 'ada', { is_server_muted: true }),
    action: 'update',
  });
  await waitFor(() => expect(sending()).toBe(false));
  await act(async () => navigation.navigate('Tabs', { screen: 'Messages' }));
  expect(await screen.findByText(text('voice:voiceConnected'))).toBeTruthy();
  await fireEvent.press(screen.getByTestId('voice-bar-leave'));
  await waitFor(() => expect(room.state).toBe('disconnected'));
  expect(media.live.size).toBe(0);
  // Android's service has no part in it.
  expect(service).toEqual([]);
});
