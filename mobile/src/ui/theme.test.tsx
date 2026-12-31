import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { StyleSheet, Text } from 'react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useSettingsStore } from '../../../client/src/stores/settingsStore';
import { THEMES } from '../../../client/src/styles/themes';
import { Slider } from './inputs';
import { saturate, themed } from './theme';

const useStyles = themed((theme) => ({ text: { color: theme.title } }));
function Sample() {
  return <Text style={useStyles().text}>örnek</Text>;
}
const color = () => StyleSheet.flatten(screen.getByText('örnek').props.style).color;

test('what is on screen follows the theme, contrast and saturation', async () => {
  await render(<Sample />);
  await act(async () => useSettingsStore.getState().setTheme('crispLight'));
  expect(color()).toBe(THEMES.crispLight.colors['--t0']);
  await act(async () => useAccessibilityStore.getState().setHighContrast(true));
  expect(color()).toBe('#000000');
  await act(async () => useSettingsStore.getState().setTheme('ocean'));
  expect(color()).toBe('#ffffff');
  expect(saturate('#ff0000', 0)).toBe('#363636');
  expect(saturate('rgba(1,2,3,0.5)', 0)).toBe('rgba(1,2,3,0.5)');
});

test('a slider keeps to its steps and can be changed without touch', async () => {
  const done = jest.fn();
  await render(
    <Slider title="Ses" value={50} min={0} max={100} step={5} onDone={done} testID="slider" />,
  );
  const slider = screen.getByTestId('slider');
  await fireEvent(slider, 'layout', { nativeEvent: { layout: { width: 200 } } });
  await fireEvent(slider, 'responderGrant', { nativeEvent: { locationX: 100 } });
  await fireEvent(slider, 'responderMove', { nativeEvent: { locationX: 163 } });
  await fireEvent(slider, 'responderRelease', { nativeEvent: {} });
  expect(done).toHaveBeenLastCalledWith(80);
  await fireEvent(slider, 'accessibilityAction', { nativeEvent: { actionName: 'decrement' } });
  expect(done).toHaveBeenLastCalledWith(45);
});
