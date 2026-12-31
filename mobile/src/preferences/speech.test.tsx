import { act, screen } from '@testing-library/react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { DEFAULT_ACCESSIBILITY } from '../../../client/src/utils/accessibilityPreferenceDefaults';
import { message, openChannel, push, signIn } from '../../test/app';
import { navigation } from '../navigation';
import NativeSpeech from './NativeSpeech';
import { changes, open, press, step, storePreferences, toggle } from './testing';

jest.mock('./NativeSpeech', () => ({
  __esModule: true,
  default: { speak: jest.fn(), stop: jest.fn() },
}));
const { speak, stop } = jest.mocked(NativeSpeech!);

afterEach(() => {
  useAccessibilityStore.setState({ ...DEFAULT_ACCESSIBILITY });
  jest.clearAllMocks();
});

const byBora = (id: string, content: string) => ({
  ...message(id, content),
  user_id: 'u2',
  author: { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null },
});

test('reads new messages aloud at the chosen speed, once that is on', async () => {
  storePreferences();
  await signIn();
  await push('message_create', byBora('m2', 'sessiz'));
  expect(speak).not.toHaveBeenCalled();
  await open('accessibility');
  await toggle('acc-ttsEnabled', true);
  await step('acc-ttsRate', 'increment');
  await push('message_create', byBora('m3', 'bak https://example.org/x'));
  expect(speak).toHaveBeenCalledTimes(1);
  expect(speak).toHaveBeenCalledWith('Bora: bak link', 'tr-TR', 1.1);
  await changes();
});

test('reads aloud from the start when the account says so', async () => {
  storePreferences({ accessibility: { ttsEnabled: true, ttsRate: 1.5 } });
  await signIn();
  await push('message_create', byBora('m2', 'selam'));
  expect(speak).toHaveBeenCalledWith('Bora: selam', 'tr-TR', 1.5);
});

test('a sample replaces what is being said, and ends with the page', async () => {
  storePreferences();
  await signIn();
  await openChannel();
  await open('accessibility');
  expect(await screen.findByTestId('acc-ttsPreview')).toBeEnabled();
  await press('acc-ttsPreview');
  expect(stop).toHaveBeenCalledTimes(1);
  expect(speak).toHaveBeenCalledTimes(1);
  await act(async () => navigation.goBack());
  expect(stop).toHaveBeenCalledTimes(2);
});
