/** Recording the voice channel: only those who agreed are in the clip. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { DeviceEventEmitter, NativeModules } from 'react-native';
import { DisconnectReason } from 'livekit-client';
import Files from 'react-native-blob-util';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { push, sent, server } from '../../test/app';
import { toBase64 } from '../client/bytes';
import { useClip } from './clip';
import { FakeRoom, joinVoice, settle, setUp, state } from './testing';

const BlobUtil = Files as unknown as { saved: { mime: string; content: Buffer }[] };
jest.mock('livekit-client', () => require('../../test/room').livekit());
setUp();

const PATH = 'GET /servers/s1/voice/clips/consent';
const START = 'POST /servers/s1/voice/clips/start';
const STOP = 'POST /servers/s1/voice/clips/r1/stop';
const consent = (included: string[], excluded: string[]) => ({
  recording_id: 'r1',
  included_user_ids: included,
  excluded_user_ids: excluded,
});

/** The tracks the phone hands over, by the name of the listener. */
let heard: Record<string, string>;
beforeEach(() => {
  heard = {};
  BlobUtil.saved.length = 0;
  NativeModules.LivekitReactNativeModule = {
    createAudioSinkListener: (connection: number, track: string) => {
      const tag = `${connection} ${track}`;
      heard[tag] = track;
      return tag;
    },
    deleteAudioSinkListener: (tag: string) => delete heard[tag],
  };
  server.answers[STOP] = null;
});
afterEach(() => {
  delete NativeModules.LivekitReactNativeModule;
});

/** 10 ms from a track, whoever still listens or not. */
const speak = (track: string, loud: number, times = 1) =>
  act(async () => {
    const chunk = toBase64(new Uint8Array(new Int16Array(480).fill(loud).buffer));
    for (let index = 0; index < times; index++) {
      for (const id of [`-1 ${track}`, `7 ${track}`]) {
        DeviceEventEmitter.emit('LK_AUDIO_DATA', { id, data: chunk });
      }
    }
  });

async function recording(included: string[], excluded: string[]) {
  const room = await joinVoice();
  for (const [id, name] of [
    ['u1', 'ada'],
    ['u2', 'bora'],
    ['u3', 'cem'],
  ] as const) {
    await push('voice_state_update', { ...state(id, name), action: 'join' });
  }
  await act(async () => {
    for (const id of ['u2', 'u3']) {
      const publication = room.enter(id, 'microphone').getTrackPublication('microphone');
      publication.setSubscribed(true);
      publication.track.mediaStreamTrack = { id: `mic-${id}`, _peerConnectionId: 7 };
    }
  });
  server.answers[START] = server.answers[PATH] = consent(included, excluded);
  await fireEvent.press(screen.getByTestId('voice-more'));
  await fireEvent.press(screen.getByTestId('voice-record'));
  await screen.findByTestId('clip-stop');
  const own = room.localParticipant.getTrackPublication('microphone').track.mediaStreamTrack.id;
  return { room, own: own as string };
}

async function samples() {
  await fireEvent.press(screen.getByTestId('clip-stop'));
  await fireEvent.press(await screen.findByTestId('clip-save'));
  await waitFor(() => expect(BlobUtil.saved).toHaveLength(1));
  const { content, mime } = BlobUtil.saved[0]!;
  expect(mime).toBe('audio/wav');
  expect(content.toString('latin1', 0, 4)).toBe('RIFF');
  expect(content.readUInt32LE(40)).toBe(content.length - 44);
  return new Int16Array(new Uint8Array(content.subarray(44)).buffer);
}

it('mixes only those who agreed, and saves the clip', async () => {
  const { own } = await recording(['u1', 'u2'], ['u3']);
  expect(Object.values(heard).sort()).toEqual(['mic-u2', own].sort());
  await speak(own, 1000, 5);
  await speak('mic-u2', 200, 5);
  await speak('mic-u3', 7000, 5);
  await settle(150);
  const clip = await samples();
  expect(clip).toContain(1000);
  expect(clip).toContain(200);
  expect(Math.max(...clip)).toBeLessThanOrEqual(1200);
  expect(heard).toEqual({});
  expect(sent('POST', '/servers/s1/voice/clips/r1/stop')).toHaveLength(1);
});

it('leaves someone out as soon as they take their consent back', async () => {
  await recording(['u1', 'u2'], ['u3']);
  server.answers[PATH] = consent(['u1'], ['u2', 'u3']);
  await waitFor(() => expect(Object.values(heard)).not.toContain('mic-u2'), { timeout: 3_000 });
  expect(useClip.getState().leftOut).toBe(2);
  await speak('mic-u2', 5000, 5);
  await settle(100);
  expect(await samples()).not.toContain(5000);
});

it('records nobody once the server no longer says who agrees', async () => {
  const { own } = await recording(['u1', 'u2'], ['u3']);
  const now = Date.now();
  jest.spyOn(Date, 'now').mockImplementation(() => now + 7_000);
  await speak(own, 3000, 5);
  await speak('mic-u2', 3000, 5);
  expect(await samples()).not.toContain(3000);
});

it('does not listen to the own microphone while it is muted', async () => {
  const { own } = await recording(['u1'], ['u2', 'u3']);
  expect(Object.values(heard)).toEqual([own]);
  await fireEvent.press(screen.getByTestId('voice-mute'));
  await waitFor(() => expect(heard).toEqual({}));
});

it('is over and gone when the person leaves the channel', async () => {
  await recording(['u1', 'u2'], ['u3']);
  await fireEvent.press(screen.getByTestId('voice-leave'));
  await waitFor(() => expect(heard).toEqual({}));
  expect(useClip.getState()).toMatchObject({ leftOut: undefined, clip: undefined });
  expect(sent('POST', '/servers/s1/voice/clips/r1/stop')).toHaveLength(1);
});

it('ends with a lost connection, but keeps what was recorded', async () => {
  const { room } = await recording(['u1', 'u2'], ['u3']);
  await act(async () => room.drop(DisconnectReason.STATE_MISMATCH));
  await waitFor(() => expect(useClip.getState().clip).toBeDefined());
  expect(heard).toEqual({});
  await waitFor(() => expect(FakeRoom.last).not.toBe(room), { timeout: 2_000 });
  await waitFor(() => expect(FakeRoom.last.published).toEqual(['microphone']));
  await screen.findByTestId('clip-save');
  await fireEvent.press(screen.getByTestId('voice-leave'));
  await waitFor(() => expect(useClip.getState().clip).toBeUndefined());
});

it('says so when the server does not allow a recording', async () => {
  await joinVoice();
  await fireEvent.press(screen.getByTestId('voice-more'));
  await fireEvent.press(screen.getByTestId('voice-record'));
  await waitFor(() => expect(useToastStore.getState().toasts).toHaveLength(1));
  expect(heard).toEqual({});
  expect(screen.queryByTestId('clip-stop')).toBeNull();
  expect(useVoiceStore.getState().currentVoiceChannelId).toBe('v1');
});
