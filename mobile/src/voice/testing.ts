/** What the tests of the voice pages share. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { NativeModules, PermissionsAndroid, Platform } from 'react-native';
import { useVoiceRecoveryStore } from '../../../client/src/stores/voiceRecoveryStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { channel, server, signIn, Socket, user } from '../../test/app';
import { FakeRoom } from '../../test/room';
import { be } from '../servers/testing';

export const { media } = jest.requireActual('@livekit/react-native-webrtc');
export const phone = {
  webrtc: jest.requireActual('@livekit/react-native-webrtc'),
  sound: jest.requireActual('@livekit/react-native').log as string[],
};

export const mediaToken = (sub = 'u1') => `x.${btoa(JSON.stringify({ sub }))}.x`;
export const roomToken = (channelId = 'v1') => ({
  token: mediaToken(),
  url: 'wss://media.test',
  channel_id: channelId,
  e2ee_passphrase: 'secret',
  e2ee_key_index: 1,
  e2ee_key_epoch: 1,
  e2ee_key_context: 'context',
});

export const voiceChannel = (id: string, name: string, more: object = {}) => ({
  ...channel,
  id,
  name,
  type: 'voice',
  user_limit: 0,
  bitrate: 64_000,
  ...more,
});

export const state = (id: string, name: string, more: object = {}) => ({
  user_id: id,
  channel_id: 'v1',
  server_id: 's1',
  username: name,
  display_name: '',
  avatar_url: '',
  is_muted: false,
  is_deafened: false,
  is_streaming: false,
  is_server_muted: false,
  is_server_deafened: false,
  ...more,
});

// The app itself reads it from the phone (src/client/network.ts).
Object.defineProperty(navigator, 'onLine', { value: true, configurable: true });

/** What the live connection was told, by the name of the message. */
export const told = (op: string) =>
  Socket.last.sent
    .map((text) => JSON.parse(text) as { op: string; d?: any })
    .filter((one) => one.op === op)
    .map((one) => one.d);

/** Starts and stops of the service that keeps a call going in the background. */
export const service: string[] = [];

/** Each start of the service, with what the person had been asked until then. */
export const askedBefore: string[][] = [];

/** Holds the answer to the phone's question back until the returned call. */
export function waitWithAnswer(): () => Promise<void> {
  let give = () => {};
  media.answer = new Promise<void>((resolve) => (give = resolve));
  return () => act(async () => give());
}

/** An Android phone that allows everything, and a server with two voice channels. */
export function setUp() {
  beforeEach(() => {
    FakeRoom.reset();
    media.reset();
    service.length = 0;
    askedBefore.length = 0;
    phone.sound.length = 0;
    phone.webrtc.broken = false;
    phone.webrtc.log.length = 0;
    jest.replaceProperty(Platform, 'OS', 'android');
    jest.spyOn(Platform as { Version: number }, 'Version', 'get').mockReturnValue(34);
    jest.spyOn(PermissionsAndroid, 'request').mockResolvedValue('granted');
    NativeModules.VoiceCallService = {
      start: async () => {
        askedBefore.push([...media.questions]);
        service.push('start');
      },
      stop: async () => void service.push('stop'),
    };
    useVoiceStore.setState({ isMuted: false, isDeafened: false });
    server.answers['GET /servers/s1/channels'] = [
      {
        category: { id: '', name: '', position: 0 },
        channels: [channel, voiceChannel('v1', 'Salon'), voiceChannel('v2', 'Mutfak')],
      },
    ];
    server.answers['POST /servers/s1/voice/token'] = roomToken();
    be(Permissions.ConnectVoice + Permissions.Speak + Permissions.ReadMessages);
  });
  afterEach(() => {
    jest.restoreAllMocks();
    useVoiceStore.getState().leaveVoiceChannel();
    expect(useVoiceRecoveryStore.getState().phase).toBe('idle');
  });
}

/** Signs in and taps the voice channel. */
export async function openVoice() {
  await signIn();
  await fireEvent.press(await screen.findByTestId('channel-Salon'));
  await screen.findByTestId('voice-people');
}

/** The same, up to the microphone being on. */
export async function joinVoice() {
  await openVoice();
  await waitFor(() => expect(FakeRoom.last?.published).toEqual(['microphone']));
  return FakeRoom.last;
}

/** Lets everything that is waiting for something quick go on. */
export const settle = (ms = 0) =>
  act(async () => void (await new Promise((resolve) => setTimeout(resolve, ms))));

export { FakeRoom, user };
