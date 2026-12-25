/** Calls between two people, through the whole app with a mocked connection. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { Vibration } from 'react-native';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { usePreferencesStore } from '../../../../client/src/stores/preferencesStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { push, user } from '../../../test/app';
import { berk, conversations, dm, openTalk, page, press, text, toasts } from '../../dm/testing';
import {
  askedBefore,
  FakeRoom,
  joinVoice,
  media,
  phone,
  service,
  settle,
  setUp,
  told,
  waitWithAnswer,
} from '../testing';

jest.mock('livekit-client', () => require('../../../test/room').livekit());
setUp();
beforeEach(() => conversations([dm('d1', berk)]));
afterEach(() => act(() => useP2PCallStore.getState().cleanup()));

const people = {
  caller_id: user.id,
  caller_username: user.username,
  caller_display_name: null,
  caller_avatar: null,
  receiver_id: 'u2',
  receiver_username: 'berk',
  receiver_display_name: 'Berk',
  receiver_avatar: null,
};
const call = (more: object = {}) => ({
  id: 'c1',
  ...people,
  call_type: 'voice',
  status: 'ringing',
  created_at: '2026-12-25T10:00:00Z',
  ...more,
});
const fromBerk = (more: object = {}) =>
  call({
    caller_id: 'u2',
    caller_username: 'berk',
    caller_display_name: 'Berk',
    receiver_id: user.id,
    receiver_username: user.username,
    receiver_display_name: null,
    ...more,
  });
const tell = push;
const sections = (...kinds: string[]) =>
  [
    'v=0',
    ...kinds.flatMap((kind, mid) => [`m=${kind} 9 X 96`, `a=mid:${mid}`, 'a=sendrecv']),
    '',
  ].join('\r\n');
const signal = (type: string, ...kinds: string[]) =>
  tell('p2p_signal', { call_id: 'c1', type, sdp: sections(...kinds) });
const peer = () => phone.webrtc.RTCPeerConnection.last;
const types = () => told('p2p_signal').map(({ type }) => type);

/** Calls berk, who answers. */
async function callBerk(kind: 'voice' | 'video' = 'voice') {
  await openTalk('d1');
  await press(`call-${kind}`);
  await tell('p2p_call_initiate', call({ call_type: kind }));
  await tell('p2p_call_accept', { call_id: 'c1' });
  await waitFor(() => expect(types()).toContain('offer'));
  await signal('answer', ...(kind === 'video' ? ['audio', 'video'] : ['audio']));
}

/** Berk calls, on whichever page this person is. */
async function berkCalls(more: object = {}) {
  await openTalk('d1');
  await tell('p2p_call_initiate', fromBerk(more));
  await screen.findByTestId('incoming-call');
}

it('calls someone, uses the microphone only once they answer, and stops everything', async () => {
  await openTalk('d1');
  await press('call-voice');
  expect(told('p2p_call_initiate')).toEqual([{ receiver_id: 'u2', call_type: 'voice' }]);
  await tell('p2p_call_initiate', call());
  await screen.findByText(text('common:callingUser', { username: 'Berk' }));
  expect(page()?.name).toBe('Call');
  expect(media.asked).toEqual([]);
  expect(screen.queryByTestId('incoming-call')).toBeNull();

  await tell('p2p_call_accept', { call_id: 'c1' });
  await waitFor(() => expect(types()).toContain('offer'));
  expect(media.asked).toEqual(['microphone']);
  await signal('answer', 'audio');
  await waitFor(() => expect(service).toEqual(['start']));
  expect(screen.getByTestId('call-state')).toHaveTextContent('00:00');

  await press('call-end');
  expect(told('p2p_call_end')).toEqual([{ call_id: 'c1' }]);
  await waitFor(() => expect(service).toEqual(['start', 'stop']));
  expect(media.live.size).toBe(0);
  expect(peer().connectionState).toBe('closed');
  // Back in the conversation it was started from.
  expect(page()).toMatchObject({ name: 'Dm', params: { channelId: 'd1' } });
});

it('gives up a call nobody has answered yet', async () => {
  await openTalk('d1');
  await press('call-voice');
  await tell('p2p_call_initiate', call());
  await press('call-end');
  expect(told('p2p_call_decline')).toEqual([{ call_id: 'c1' }]);
  expect(page()?.name).toBe('Dm');
});

it.each([
  ['p2p_call_decline', {}, 'common:callDeclined'],
  ['p2p_call_end', { reason: 'no_answer' }, 'common:callNoAnswer'],
])('says why a call did not come about: %s', async (op, more, words) => {
  await openTalk('d1');
  await press('call-voice');
  await tell('p2p_call_initiate', call());
  await tell(op, { call_id: 'c1', ...more });
  expect(toasts()).toContain(text(words));
  expect(page()?.name).toBe('Dm');
});

it('says that the other person is in another call', async () => {
  await openTalk('d1');
  await press('call-voice');
  await tell('p2p_call_busy', { receiver_id: 'u2' });
  expect(toasts()).toContain(text('common:userBusy'));
});

it('rings over every page, and answering starts the call', async () => {
  const vibrate = jest.spyOn(Vibration, 'vibrate');
  const quiet = jest.spyOn(Vibration, 'cancel');
  await berkCalls();
  expect(screen.getByText(text('common:incomingCall'))).toBeOnTheScreen();
  expect(vibrate).toHaveBeenCalledWith(expect.anything(), true);
  expect(media.asked).toEqual([]);

  await press('incoming-accept');
  expect(told('p2p_call_accept')).toEqual([{ call_id: 'c1' }]);
  await tell('p2p_call_accept', { call_id: 'c1' });
  expect(screen.queryByTestId('incoming-call')).toBeNull();
  expect(quiet).toHaveBeenCalled();
  // The one who was called waits for the offer of the caller.
  expect(media.asked).toEqual([]);
  await signal('offer', 'audio');
  await waitFor(() => expect(types()).toContain('answer'));
  expect(media.asked).toEqual(['microphone']);
  await screen.findByTestId('call-stage');
  // The caller hangs up.
  await tell('p2p_call_end', { call_id: 'c1' });
  expect(media.live.size).toBe(0);
  expect(page()?.name).toBe('Dm');
});

it('declines a call without touching the microphone', async () => {
  const quiet = jest.spyOn(Vibration, 'cancel');
  await berkCalls({ call_type: 'video' });
  expect(screen.getByText(text('common:incomingVideoCall'))).toBeOnTheScreen();
  await press('incoming-decline');
  expect(told('p2p_call_decline')).toEqual([{ call_id: 'c1' }]);
  await waitFor(() => expect(screen.queryByTestId('incoming-call')).toBeNull());
  expect(quiet).toHaveBeenCalled();
  expect(media.asked).toEqual([]);
  expect(page()?.name).toBe('Dm');
});

it('does not ring where this person wants quiet, but shows the call', async () => {
  const vibrate = jest.spyOn(Vibration, 'vibrate').mockClear();
  await openTalk('d1');
  usePreferencesStore.setState({ data: { notifications: { incomingCallSound: false } } });
  await tell('p2p_call_initiate', fromBerk());
  await screen.findByTestId('incoming-call');
  expect(vibrate).not.toHaveBeenCalled();
});

it('shows a second call without cutting off the first', async () => {
  await callBerk();
  await tell(
    'p2p_call_initiate',
    fromBerk({ id: 'c2', caller_id: 'u3', caller_username: 'cem', caller_display_name: 'Cem' }),
  );
  await screen.findByTestId('incoming-call');
  await press('incoming-decline');
  expect(told('p2p_call_decline')).toEqual([{ call_id: 'c2' }]);
  expect(useP2PCallStore.getState().activeCall?.id).toBe('c1');
  expect(media.live.size).toBe(1);
});

it('leaves the voice channel when a call begins', async () => {
  await joinVoice();
  const room = FakeRoom.last;
  await tell('p2p_call_initiate', fromBerk());
  await press('incoming-accept');
  await tell('p2p_call_accept', { call_id: 'c1' });
  await waitFor(() => expect(room.state).toBe('disconnected'));
  expect(useVoiceStore.getState().currentVoiceChannelId).toBeNull();
});

it('goes on while other pages are open, and comes back from the strip', async () => {
  await callBerk();
  await act(async () => useP2PCallStore.getState().toggleMute());
  const [mine] = peer().getSenders();
  expect(mine.track.enabled).toBe(false);
  const { navigation } = jest.requireActual('../../navigation');
  await act(async () => navigation.navigate('Tabs', { screen: 'Messages' }));
  await press('call-bar-mute');
  expect(mine.track.enabled).toBe(true);
  await press('call-bar');
  expect(page()?.name).toBe('Call');
});

it('sets how loud the other person is, and hears nobody while deafened', async () => {
  await callBerk();
  const [voice] = useP2PCallStore.getState().remoteMicrophoneStream!.getAudioTracks() as any[];
  await act(async () => useVoiceStore.getState().setUserVolume('u2', 50));
  expect(voice.volume).toBeCloseTo((useVoiceStore.getState().masterVolume * 50) / 10_000);
  await press('call-deafen');
  expect(voice.volume).toBe(0);
  expect(peer().getSenders()[0].track.enabled).toBe(false);
  await press('call-deafen');
  expect(voice.volume).toBeGreaterThan(0);
});

it('turns the camera on in a call, shows both pictures, and turns it off again', async () => {
  await callBerk();
  await press('call-camera');
  await screen.findByTestId('call-own-camera');
  expect(media.asked).toEqual(['microphone', 'camera']);
  // Turning it on is an offer of its own.
  await signal('answer', 'audio', 'video');
  await fireEvent.press(await screen.findByTestId('call-remote-camera'));
  await press('voice-full-close');
  await press('call-camera');
  await waitFor(() => expect(screen.queryByTestId('call-own-camera')).toBeNull());
  expect(media.live.size).toBe(1);
});

it('changes between the front and the back camera, and says so when that fails', async () => {
  await callBerk();
  await press('call-camera');
  await screen.findByTestId('call-own-camera');
  const track = [...media.live].find(({ kind }: any) => kind === 'video') as any;
  const flip = async () => {
    await press('call-more');
    await press('call-flip');
  };
  await flip();
  await waitFor(() => expect(track.getSettings().facingMode).toBe('environment'));
  jest.spyOn(track, 'applyConstraints').mockRejectedValueOnce(new Error('no such camera'));
  await flip();
  await waitFor(() => expect(toasts()).toContain(text('phone:voice.flipFailed')));
  expect(track.readyState).toBe('live');
  await flip();
  await waitFor(() => expect(track.getSettings().facingMode).toBe('user'));
  // The same track all along, so the other person sees no break.
  expect(media.asked).toEqual(['microphone', 'camera']);
});

it('keeps the camera off when the call ended before it was allowed', async () => {
  await callBerk();
  const allow = waitWithAnswer();
  await press('call-camera');
  await tell('p2p_call_end', { call_id: 'c1' });
  await allow();
  await settle();
  expect(media.asked).toEqual(['microphone']);
  expect(media.live.size).toBe(0);
});

it('asks for the microphone before the phone keeps the call going', async () => {
  await callBerk();
  await waitFor(() => expect(askedBefore).toEqual([['microphone']]));
});

it('asks for the microphone before a call is answered', async () => {
  await berkCalls();
  const allow = waitWithAnswer();
  await press('incoming-accept');
  expect(media.questions).toEqual(['microphone']);
  expect(told('p2p_call_accept')).toEqual([]);
  await allow();
  await waitFor(() => expect(told('p2p_call_accept')).toEqual([{ call_id: 'c1' }]));
  await tell('p2p_call_accept', { call_id: 'c1' });
  await waitFor(() => expect(askedBefore[0]).toEqual(['microphone']));
});

it('says how to allow the camera, and stays in the call', async () => {
  await callBerk();
  media.allowed.camera = false;
  await press('call-camera');
  await screen.findByText(text('phone:voice.noCamera'));
  expect(useP2PCallStore.getState().isVideoOn).toBe(false);
  expect(useP2PCallStore.getState().activeCall?.status).toBe('active');
});

it('says that the microphone is refused, and tries again', async () => {
  media.allowed.microphone = false;
  await openTalk('d1');
  await press('call-voice');
  await tell('p2p_call_initiate', call());
  await tell('p2p_call_accept', { call_id: 'c1' });
  await screen.findByTestId('call-microphone-retry');
  expect(types()).toEqual([]);
  media.allowed.microphone = true;
  await press('call-microphone-retry');
  await waitFor(() => expect(types()).toContain('offer'));
  expect(screen.queryByTestId('call-microphone-retry')).toBeNull();
});

it('shares the screen and stops with it', async () => {
  await callBerk();
  await press('call-screen');
  // A picture where there was none is an offer of its own.
  await waitFor(() => expect(types()).toEqual(['offer', 'offer']));
  // The shared code looks every 25 ms whether the offer is out.
  await settle(60);
  await signal('answer', 'audio', 'video');
  await waitFor(() => expect(useP2PCallStore.getState().isScreenSharing).toBe(true));
  expect(media.asked).toEqual(['microphone', 'screen']);
  expect(media.live.size).toBe(2);
  await press('call-screen');
  await waitFor(() => expect(media.live.size).toBe(1));
  expect(useP2PCallStore.getState().isScreenSharing).toBe(false);
});

it('ends when the connection is lost for good', async () => {
  await callBerk();
  await act(async () => peer().change('failed'));
  expect(told('p2p_call_end')).toEqual([{ call_id: 'c1' }]);
  expect(media.live.size).toBe(0);
  await settle();
  expect(service).toEqual(['start', 'stop']);
});

it('goes on with sound alone where the camera of a video call is refused', async () => {
  media.allowed.camera = false;
  await callBerk('video');
  await waitFor(() => expect(useP2PCallStore.getState().isVideoOn).toBe(false));
  expect(useP2PCallStore.getState().activeCall?.status).toBe('active');
  expect(media.live.size).toBe(1);
});

it('ends with signing out', async () => {
  await callBerk();
  await act(() => useAuthStore.getState().logout({ localOnly: true }));
  await waitFor(() => expect(service.at(-1)).toBe('stop'));
  expect(media.live.size).toBe(0);
  expect(useP2PCallStore.getState().activeCall).toBeNull();
});
