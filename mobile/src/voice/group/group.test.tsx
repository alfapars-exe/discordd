/** Calls of group conversations, through the whole app with a pretend room. */
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import { AppState } from 'react-native';
import { NavigationContainer } from '@react-navigation/native';
import { DisconnectReason, RoomEvent } from 'livekit-client';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../../client/src/stores/e2eeStore';
import { useGroupCallStore } from '../../../../client/src/stores/groupCallStore';
import { useGroupDMStore } from '../../../../client/src/stores/groupDMStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import * as sounds from '../../../../client/src/utils/sounds';
import { push, sent, server, signIn } from '../../../test/app';
import { conversations, group, openTalk, page, press, text, toasts } from '../../dm/testing';
import { navigation } from '../../navigation';
import { chooseOutput } from '../audioOutput';
import { CallButtons } from '../CallButtons';
import { askedBefore, FakeRoom, media, phone, roomToken, service, settle, setUp } from '../testing';

jest.mock('livekit-client', () => require('../../../test/room').livekit());
setUp();
const CALL = 'POST /group-dms/g1/call-token';
beforeEach(() => {
  conversations([], [group()]);
  server.answers[CALL] = roomToken('g1');
});

/** Joins the call of the group, as its button does. */
async function join() {
  await signIn();
  await waitFor(() => {
    expect(useE2EEStore.getState().initStatus).toBe('ready');
    expect(useGroupDMStore.getState().groupsReady).toBe(true);
  });
  await act(async () => {
    expect(useGroupCallStore.getState().join('g1')).toBe(true);
    navigation.navigate('GroupCall', { channelId: 'g1', name: 'Tatil' });
  });
}
async function joined() {
  await join();
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
  return FakeRoom.last;
}
const mine = () => FakeRoom.last.localParticipant.getTrackPublication('microphone');

it('joins encrypted, hears the others, and leaves nothing running', async () => {
  const room = await joined();
  expect(room.connections).toEqual([
    expect.objectContaining({ url: 'wss://media.test', token: roomToken().token }),
  ]);
  // The sender was encrypted before anything went out.
  expect(phone.webrtc.log.findIndex((line: string) => /^send .* on$/.test(line))).toBeGreaterThan(
    -1,
  );
  expect(service).toEqual(['start']);
  let berk: ReturnType<FakeRoom['enter']>;
  await act(async () => void (berk = room.enter('u2', 'microphone', 'camera')));
  expect(berk!.getTrackPublications().every(({ subscribed }) => subscribed)).toBe(true);
  await act(async () => void room.emit(RoomEvent.ActiveSpeakersChanged, [berk]));
  const tile = await screen.findByTestId('person-berk');
  expect(tile.props.accessibilityState).toMatchObject({ selected: true });
  await screen.findByTestId('person-berk-full');

  await press('call-end');
  await waitFor(() => expect(room.state).toBe('disconnected'));
  await waitFor(() => expect(service).toEqual(['start', 'stop']));
  expect(media.live.size).toBe(0);
  expect(page()?.name).toBe('Servers');
});

it('ends the connection where the encryption does not start, and says so', async () => {
  phone.webrtc.broken = true;
  jest.spyOn(console, 'error').mockImplementation(() => {});
  await join();
  await waitFor(() => expect(toasts()).toContain(text('e2ee:voiceE2eeError')));
  // On the page, on the strip and as a toast.
  expect(screen.getAllByText(text('e2ee:voiceE2eeError')).length).toBeGreaterThan(1);
  expect(FakeRoom.last.state).toBe('disconnected');
  await waitFor(() => expect(media.live.size).toBe(0));
});

it('sends nothing before the encryption is confirmed', async () => {
  const connect = jest
    .spyOn(FakeRoom.prototype, 'connect')
    .mockImplementation(async function (this: FakeRoom) {
      this.setState('connecting');
    });
  await join();
  await waitFor(() => expect(connect).toHaveBeenCalled());
  await settle(50);
  expect(FakeRoom.last.published).toEqual([]);
  expect(media.live.size).toBe(0);
  const camera = screen.getByTestId('call-camera');
  expect(camera.props.accessibilityState.disabled).toBe(true);
});

it('offers to try again when the server gives no place in the call', async () => {
  server.answers[CALL] = [503, 'later'];
  await join();
  await screen.findByTestId('group-retry');
  expect(FakeRoom.last).toBeUndefined();
  server.answers[CALL] = roomToken('g1');
  await press('group-retry');
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
});

it('mutes only this call, from its page and from the strip', async () => {
  await joined();
  await press('call-mute');
  // As on the web the microphone is let go, not only silenced.
  await waitFor(() => expect(mine()).toBeUndefined());
  expect(media.live.size).toBe(0);
  expect(useVoiceStore.getState().isMuted).toBe(false);
  await act(async () => navigation.navigate('Tabs', { screen: 'Servers' }));
  await press('group-bar-mute');
  await waitFor(() => expect(mine()?.isMuted).toBe(false));
  await press('group-bar');
  expect(page()?.name).toBe('GroupCall');
});

it('sends only while the button is held with push to talk', async () => {
  await act(async () => useVoiceStore.setState({ inputMode: 'push_to_talk' }));
  await join();
  await act(async () => useVoiceStore.getState().setInputMode('push_to_talk'));
  const talk = await screen.findByTestId('voice-talk');
  await fireEvent(talk, 'pressIn');
  await waitFor(() => expect(mine()?.isMuted).toBe(false));
  await fireEvent(talk, 'pressOut');
  await waitFor(() => expect(mine().isMuted).toBe(true));
  await act(async () => useVoiceStore.getState().setInputMode('voice_activity'));
});

it('sets how loud someone is, and is quiet while deafened', async () => {
  const room = await joined();
  let berk: ReturnType<FakeRoom['enter']>;
  await act(async () => void (berk = room.enter('u2', 'microphone')));
  await press('person-berk');
  await screen.findByTestId('call-volume');
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 50));
  expect(berk!.volumes.microphone).toBeCloseTo(
    (useVoiceStore.getState().masterVolume * 50) / 10_000,
  );
  await press('call-deafen');
  expect(berk!.volumes.microphone).toBe(0);
  await waitFor(() => expect(mine().isMuted).toBe(true));
  await press('call-deafen');
});

it('shows the own camera and shares the screen, and stops both', async () => {
  const room = await joined();
  await press('call-camera');
  await waitFor(() => expect(room.published).toContain('camera'));
  await press('call-screen');
  await waitFor(() => expect(room.published).toContain('screen_share'));
  await press('call-screen');
  await press('call-camera');
  await waitFor(() => expect(media.live.size).toBe(1));
});

it('says how to allow the camera', async () => {
  const room = await joined();
  media.allowed.camera = false;
  await press('call-camera');
  await screen.findByText(text('phone:voice.noCamera'));
  expect(room.published).toEqual(['microphone']);
});

it('stays to listen where the microphone is refused, and tries again', async () => {
  media.allowed.microphone = false;
  await join();
  await screen.findByTestId('voice-microphone-retry');
  expect(FakeRoom.last.state).toBe('connected');
  media.allowed.microphone = true;
  await press('voice-microphone-retry');
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
});

it('sends nothing with the old key once the members change', async () => {
  const room = await joined();
  const next = group({ key_epoch: 2 });
  const sending = () => mine()?.track?.mediaStreamTrack.enabled ?? false;
  expect(sending()).toBe(true);
  server.answers['GET /group-dms'] = { group_dms: [next] };
  server.answers[CALL] = [503, 'later'];
  await push('group_dm_update', next);
  await screen.findByTestId('group-retry');
  expect(sending()).toBe(false);

  server.answers[CALL] = { ...roomToken('g1'), e2ee_key_index: 2, e2ee_key_epoch: 2 };
  await press('group-retry');
  await waitFor(() => expect(sending()).toBe(true));
  expect(phone.webrtc.log.filter((line: string) => /^send .* index/.test(line)).at(-1)).toMatch(
    /index 2$/,
  );
  // The same connection goes on.
  expect(FakeRoom.last).toBe(room);
});

it('ends when the server puts this person out, and with signing out', async () => {
  const room = await joined();
  await act(async () => room.drop(DisconnectReason.PARTICIPANT_REMOVED));
  expect(useGroupCallStore.getState().session).toBeNull();
  await waitFor(() => expect(service.at(-1)).toBe('stop'));
  expect(media.live.size).toBe(0);

  await act(async () => void useGroupCallStore.getState().join('g1'));
  await waitFor(() => expect(FakeRoom.last).not.toBe(room));
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
  expect(useGroupCallStore.getState().session).toBeNull();
  await waitFor(() => expect(service.at(-1)).toBe('stop'));
  expect(media.live.size).toBe(0);
});

it('comes back after an interruption in the same call, below whatever page is open', async () => {
  const record = jest.spyOn(navigator.mediaDevices, 'getUserMedia');
  const room = await joined();
  let berk!: ReturnType<FakeRoom['enter']>;
  await act(async () => void (berk = room.enter('u2', 'microphone')));
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 50));
  await act(async () => useVoiceStore.getState().setNoiseReduction(false));
  await act(() => chooseOutput('earpiece'));
  await act(async () => navigation.navigate('Tabs', { screen: 'Servers' }));
  const before = page();
  const { nonce } = useGroupCallStore.getState().session!;
  const sound = [...phone.sound];
  const volume = (useVoiceStore.getState().masterVolume * 50) / 10_000;
  const sending = () => [...media.live].filter((track: any) => track.enabled).length;
  await waitFor(() => expect(sending()).toBe(1));

  record.mockClear();
  await act(async () => void room.emit(RoomEvent.Reconnecting));
  expect(sending()).toBe(0);
  await act(async () => void room.emit(RoomEvent.Reconnected));
  await waitFor(() => expect(sending()).toBe(1));
  expect(mine()?.isMuted).toBe(false);
  expect(record.mock.calls.at(-1)![0]!.audio).toMatchObject({ noiseSuppression: false });
  expect(useGroupCallStore.getState().session).toMatchObject({ nonce, groupId: 'g1' });
  expect(page()).toEqual(before);
  expect(berk.getTrackPublication('microphone').subscribed).toBe(true);
  expect(berk.volumes.microphone).toBeCloseTo(volume);
  // The phone's sound was never let go, so it still goes where it was sent.
  expect(phone.sound).toEqual(sound);
  expect(service).toEqual(['start']);

  // Muted before, the microphone stays off.
  await press('group-bar-mute');
  await waitFor(() => expect(media.live.size).toBe(0));
  await act(async () => void room.emit(RoomEvent.Reconnecting));
  await act(async () => void room.emit(RoomEvent.Reconnected));
  await settle(50);
  expect(media.live.size).toBe(0);
  await press('group-bar');
  expect(page()).toMatchObject({ name: 'GroupCall', params: { channelId: 'g1' } });
  await act(async () => useVoiceStore.getState().setNoiseReduction(true));
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 100));
});

it('joins and leaves with the button of a group', async () => {
  await openTalk('g1', 'group-dm');
  await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
  await press('call-group');
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
  expect(page()).toMatchObject({ name: 'GroupCall', params: { channelId: 'g1', name: 'Tatil' } });
  // Android gives the service the microphone only if it was allowed by then.
  await waitFor(() => expect(askedBefore).toEqual([['microphone']]));
  await act(async () => navigation.goBack());
  await press('call-group');
  await waitFor(() => expect(FakeRoom.last.state).toBe('disconnected'));
  expect(page()?.name).toBe('GroupDm');
});

it('shows someone as muted once they stop sending', async () => {
  const room = await joined();
  let berk: ReturnType<FakeRoom['enter']>;
  await act(async () => void (berk = room.enter('u2', 'microphone')));
  const tile = await screen.findByTestId('person-berk');
  const muted = text('phone:servers.muted');
  expect(tile.props.accessibilityLabel).not.toContain(muted);
  await act(async () => {
    const publication = berk.getTrackPublication('microphone');
    publication.setSubscribed(false);
    berk.trackPublications.delete(publication.trackSid);
    room.emit(RoomEvent.TrackUnpublished, publication, berk);
  });
  expect(screen.getByTestId('person-berk').props.accessibilityLabel).toContain(muted);
});

it('gives the microphone to another call, and keeps it off after that one', async () => {
  await joined();
  await act(async () => useVoiceStore.setState({ currentVoiceChannelId: 'v9' }));
  await screen.findByText(text('voice:groupCaptureConflict'));
  await waitFor(() => expect(media.live.size).toBe(0));
  await act(async () => useVoiceStore.setState({ currentVoiceChannelId: null }));
  await settle(50);
  expect(screen.queryByText(text('voice:groupCaptureConflict'))).toBeNull();
  expect(media.live.size).toBe(0);
  await press('call-mute');
  await waitFor(() => expect(mine()?.isMuted).toBe(false));
});

it('sounds when this person mutes, and only then', async () => {
  const cue = jest.spyOn(sounds, 'playVoiceEventSound').mockImplementation(() => {});
  await joined();
  expect(cue).not.toHaveBeenCalled();
  await press('call-mute');
  await waitFor(() => expect(cue.mock.calls).toEqual([['mute']]));
  await press('call-mute');
  await waitFor(() => expect(cue.mock.calls).toEqual([['mute'], ['unmute']]));
});

it('lets the service have the microphone once it is allowed later', async () => {
  const watch = jest.spyOn(AppState, 'addEventListener');
  watch.mockClear();
  media.allowed.microphone = false;
  await join();
  await screen.findByTestId('voice-microphone-retry');
  await waitFor(() => expect(service).toEqual(['start']));
  media.allowed.microphone = true;
  await act(async () => watch.mock.calls.forEach(([, listener]) => listener('active')));
  await waitFor(() => expect(service).toEqual(['start', 'start']));
  await press('call-end');
  await waitFor(() => expect(service).toEqual(['start', 'start', 'stop']));
});

it('says so when a call cannot be joined from the button of a group', async () => {
  useGroupDMStore.setState({ groups: [group()] as never });
  await render(
    <NavigationContainer>
      <CallButtons channelId="g1" />
    </NavigationContainer>,
  );
  expect(screen.queryByTestId('call-voice')).toBeNull();
  await press('call-group');
  expect(toasts()).toContain(text('common:somethingWentWrong'));
  expect(sent('GET', '/group-dms')).toEqual([]);
});

it('runs a whole call: joined by its button, with people, sound, camera, screen and an end', async () => {
  await openTalk('g1', 'group-dm');
  await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
  await press('call-group');
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
  const room = FakeRoom.last;
  expect(room.connections).toHaveLength(1);
  await act(async () => void room.enter('u2', 'microphone', 'camera'));
  await screen.findByTestId('person-berk');
  await screen.findByTestId('video-u2-camera');
  // Muted, the phone's microphone is off altogether.
  await press('call-mute');
  await waitFor(() => expect(mine()?.isMuted ?? true).toBe(true));
  await press('call-mute');
  await waitFor(() => expect(mine()?.isMuted).toBe(false));
  await press('call-camera');
  await waitFor(() => expect(room.published).toContain('camera'));
  await press('call-screen');
  await waitFor(() => expect(room.published).toContain('screen_share'));
  expect(media.live.size).toBe(3);
  await act(async () => {
    room.remoteParticipants.delete('u2');
    room.emit(RoomEvent.ParticipantDisconnected);
  });
  await waitFor(() => expect(screen.queryByTestId('person-berk')).toBeNull());
  await press('call-end');
  await waitFor(() => expect(room.state).toBe('disconnected'));
  expect(media.live.size).toBe(0);

  // Taken out of the group while in its call: out at once, and no way back in.
  await press('call-group');
  await waitFor(() => expect(FakeRoom.last).not.toBe(room));
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  server.answers[CALL] = () => [403, 'not a member'];
  await act(async () => FakeRoom.last.drop(DisconnectReason.PARTICIPANT_REMOVED));
  expect(media.live.size).toBe(0);
  const rooms = FakeRoom.all.length;
  await act(async () => void useGroupCallStore.getState().join('g1'));
  await waitFor(() => expect(useGroupCallStore.getState().session?.phase).toBe('error'));
  expect(useGroupCallStore.getState().session?.credentials).toBeFalsy();
  expect(FakeRoom.all).toHaveLength(rooms);
  await act(async () => {
    useGroupCallStore.getState().leave(useGroupCallStore.getState().session!.nonce);
  });
});
