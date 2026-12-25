/** The voice settings, opened through the whole app. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { AppState } from 'react-native';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { signIn } from '../../../test/app';
import { openSettings, turn } from '../../account/testHelp';
import { press, text } from '../../dm/testing';
import { navigation } from '../../navigation';
import { FakeRoom, joinVoice, media, phone, setUp } from '../testing';

jest.mock('livekit-client', () => require('../../../test/room').livekit());
// Until SettingsScreen lists the section itself.
jest.mock('../../preferences/sections', () => {
  const { preferenceSections } = jest.requireActual('../../preferences/sections');
  return {
    preferenceSections: [...preferenceSections, ...require('../sections').voiceSections],
  };
});
setUp();
const voice = () => useVoiceStore.getState();
const pick = async (row: string, value: string | number) => {
  await press(row);
  await press(`${row}-${value}`);
};

it('changes how the microphone works in a running voice channel', async () => {
  const room = await joinVoice();
  await openSettings('voice');
  expect((await screen.findByTestId('voice-level')).props.accessibilityValue).toMatchObject({
    now: 40,
  });
  await turn('voice-noise', false);
  expect(voice().noiseReduction).toBe(false);
  const track = () =>
    room.localParticipant.getTrackPublication('microphone')?.track.mediaStreamTrack;
  await waitFor(() => expect(track()?.readyState).toBe('live'));
  await pick('voice-profile', 'muzik');
  expect(voice().micProfile).toBe('muzik');
  expect(screen.getByTestId('voice-noise')).toBeDisabled();
  await screen.findByText(text('settings:micProfileMusicWarning'));
  await pick('voice-profile', 'konusma');
  await turn('voice-noise', true);

  await pick('voice-input-mode', 'push_to_talk');
  await waitFor(() =>
    expect(room.localParticipant.getTrackPublication('microphone')?.isMuted ?? true).toBe(true),
  );
  await pick('voice-input-mode', 'voice_activity');
  await press('voice-settings-output');
  await press('output-earpiece');
  expect(phone.sound).toContain('output earpiece');
  expect(FakeRoom.all).toEqual([room]);
});

it('keeps the volume and the sounds, and says when the output can be chosen', async () => {
  await signIn();
  await openSettings('voice');
  await screen.findByText(text('phone:voice.outputLater'));
  expect(screen.queryByTestId('voice-level')).toBeNull();
  await fireEvent(screen.getByTestId('voice-master-volume'), 'accessibilityAction', {
    nativeEvent: { actionName: 'decrement' },
  });
  expect(voice().masterVolume).toBeLessThan(100);
  await turn('voice-sounds', false);
  expect(voice().soundsEnabled).toBe(false);
  await turn('voice-sounds', true);
  await pick('camera-quality', '360p');
  await pick('screen-quality', '1440p');
  expect(voice()).toMatchObject({ cameraQuality: '360p', screenShareQuality: '1440p' });
});

it('shows the camera only when asked, and never behind another page', async () => {
  const watch = jest.spyOn(AppState, 'addEventListener');
  await signIn();
  await openSettings('voice');
  expect(media.live.size).toBe(0);
  await press('camera-test');
  await screen.findByTestId('camera-preview');
  expect(media.live.size).toBe(1);
  // Another choice shows at once, with the old picture let go.
  await pick('camera-fps', 15);
  await waitFor(() => expect(media.live.size).toBe(1));
  await act(async () => watch.mock.calls.forEach(([, listener]) => listener('background')));
  expect(media.live.size).toBe(0);
  await press('camera-test');
  await screen.findByTestId('camera-preview');
  await act(async () => navigation.goBack());
  await waitFor(() => expect(media.live.size).toBe(0));
});

it('says how to allow the camera', async () => {
  media.allowed.camera = false;
  await signIn();
  await openSettings('voice');
  await press('camera-test');
  await screen.findByText(text('phone:voice.noCamera'));
  expect(screen.queryByTestId('camera-preview')).toBeNull();
});
