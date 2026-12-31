/** Sharing the screen of an iPhone, where another part of the app records it. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { AppState, NativeModules, Platform, type AppStateStatus } from 'react-native';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { joinVoice, media, settle, setUp, told } from './testing';

jest.mock('livekit-client', () => require('../../test/room').livekit());
setUp();

/** What ios/HiChat/ScreenBroadcast.m does: it answers once the recording runs. */
let asked: { started: () => void; failed: (code: string) => void } | undefined;
beforeEach(() => {
  asked = undefined;
  NativeModules.ScreenBroadcast = {
    start: () =>
      new Promise<void>((resolve, reject) => {
        asked = {
          started: resolve,
          failed: (code) => reject(Object.assign(new Error(code), { code })),
        };
      }),
    cancel: () => asked?.failed('cancelled'),
  };
});
afterEach(() => {
  jest.useRealTimers();
  delete NativeModules.ScreenBroadcast;
});

async function share() {
  const room = await joinVoice();
  jest.replaceProperty(Platform, 'OS', 'ios');
  const watch = jest.spyOn(AppState, 'addEventListener');
  await fireEvent.press(screen.getByTestId('voice-screen'));
  await waitFor(() => expect(asked).toBeTruthy());
  // The newest one is that of the question.
  const listener = watch.mock.calls.at(-1)![1] as (state: AppStateStatus) => void;
  return { room, app: (state: AppStateStatus) => act(async () => listener(state)) };
}

function nothingShared(room: { published: string[] }) {
  expect(room.published).toEqual(['microphone']);
  expect(media.asked).not.toContain('screen');
  expect(told('voice_state_update_request')).not.toContainEqual({ is_streaming: true });
}

it('shares only once the recording runs, and ends when it is stopped from iOS', async () => {
  const { room } = await share();
  nothingShared(room);
  await act(async () => asked!.started());
  await waitFor(() => expect(room.published).toEqual(['microphone', 'screen_share']));
  await waitFor(() =>
    expect(told('voice_state_update_request').at(-1)).toEqual({ is_streaming: true }),
  );
  const { track } = room.localParticipant.getTrackPublication('screen_share');
  await act(async () => track.mediaStreamTrack.end());
  await waitFor(() => expect(useVoiceStore.getState().isStreaming).toBe(false));
});

it('takes a closed question as a no, without an error', async () => {
  const { room, app } = await share();
  jest.useFakeTimers();
  await app('inactive');
  await app('active');
  // The recording may still be counting down.
  await act(async () => void (await jest.advanceTimersByTimeAsync(4_000)));
  expect(useVoiceStore.getState().isStreaming).toBe(true);
  await act(async () => void (await jest.advanceTimersByTimeAsync(1_500)));
  expect(useVoiceStore.getState().isStreaming).toBe(false);
  nothingShared(room);
  expect(useToastStore.getState().toasts).toEqual([]);
});

it('captures nothing when the person leaves while iOS still asks', async () => {
  const { room } = await share();
  const late = asked!;
  await fireEvent.press(screen.getByTestId('voice-leave'));
  await act(async () => late.started());
  await settle();
  nothingShared(room);
  expect(media.live.size).toBe(0);
});

it('says so when the screen cannot be recorded', async () => {
  const { room } = await share();
  await act(async () => asked!.failed('unavailable'));
  await waitFor(() => expect(useVoiceStore.getState().isStreaming).toBe(false));
  nothingShared(room);
  expect(useToastStore.getState().toasts).toHaveLength(1);
});
