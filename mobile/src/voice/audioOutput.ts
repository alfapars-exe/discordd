import { PermissionsAndroid, Platform } from 'react-native';
import { AudioSession } from '@livekit/react-native';
import i18n from '../../../client/src/i18n';

const names: Record<string, string> = {
  speaker: 'outputSpeaker',
  force_speaker: 'outputSpeaker',
  earpiece: 'outputEarpiece',
  headset: 'outputHeadset',
  bluetooth: 'outputBluetooth',
  default: 'outputDefault',
};

/** Where the sound of a call can go now. Asks for Bluetooth where Android wants that. */
export async function audioOutputs(): Promise<{ id: string; title: string }[]> {
  if (Platform.OS === 'android' && Number(Platform.Version) >= 31) {
    // Without it headphones are only missing from the list.
    await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.BLUETOOTH_CONNECT);
  }
  const outputs = await AudioSession.getAudioOutputs();
  return outputs.map((id) => ({
    id,
    title: names[id] ? i18n.t(`phone:voice.${names[id]}`) : id,
  }));
}

export async function chooseOutput(id: string) {
  await AudioSession.selectAudioOutput(id);
  // Without the speaker forced, iOS lets the person choose among the rest itself.
  if (Platform.OS === 'ios' && id === 'default') await AudioSession.showAudioRoutePicker();
}
