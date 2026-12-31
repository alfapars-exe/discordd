import { AccessibilityInfo, Text } from 'react-native';
import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { signIn } from '../../test/app';
import { press } from '../account/testHelp';
import { useSettingsStore } from '../../../client/src/stores/settingsStore';
import { Avatar } from './Avatar';
import { SwitchRow } from './controls';
import { Menu } from './Menu';
import { Sheet } from './Sheet';
import { Toasts } from './Toasts';

const choose = (choice: Partial<ReturnType<typeof useAccessibilityStore.getState>>) =>
  act(async () => useAccessibilityStore.setState(choice));

test('a switch shows a sign for on and off when that is chosen', async () => {
  const row = (on: boolean) => <SwitchRow title="Ses" value={on} onChange={() => {}} />;
  await render(row(true));
  expect(screen.queryByText('✓', { includeHiddenElements: true })).toBeNull();
  await choose({ showSwitchIndicators: true });
  expect(screen.getByText('✓', { includeHiddenElements: true })).toBeTruthy();
  await screen.rerender(row(false));
  expect(screen.getByText('✕', { includeHiddenElements: true })).toBeTruthy();
});

test('sheets stand still for whoever wants less motion, here or on the phone', async () => {
  const listeners = jest.mocked(AccessibilityInfo.addEventListener).mock?.calls ?? [];
  const system = listeners.find(([name]) => (name as string) === 'reduceMotionChanged');
  await render(
    <Sheet open onClose={() => {}}>
      <Text>içerik</Text>
    </Sheet>,
  );
  const motion = () => JSON.stringify(screen.toJSON()).match(/"animationType":"(\w+)"/)?.[1];
  await choose({ reduceMotion: false, syncReducedMotion: false });
  expect(motion()).toBe('slide');
  await act(async () => (system![1] as unknown as (on: boolean) => void)(true));
  expect(motion()).toBe('slide');
  await choose({ syncReducedMotion: true });
  expect(motion()).toBe('none');
  await act(async () => (system![1] as unknown as (on: boolean) => void)(false));
  expect(motion()).toBe('slide');
  await choose({ reduceMotion: true });
  expect(motion()).toBe('none');
});

describe('a menu', () => {
  const chosen = jest.fn();
  const menu = (open: boolean) => (
    <Menu
      open={open}
      onClose={() => {}}
      items={[{ title: 'Sil', testID: 'delete', onPress: chosen }]}
    />
  );
  beforeEach(() => {
    jest.useFakeTimers();
    chosen.mockClear();
  });
  afterEach(() => jest.useRealTimers());

  test('acts once, as soon as the phone says that the menu is gone', async () => {
    await render(menu(true));
    const { onDismiss } = screen.container.queryAll((one) => one.type === 'Modal')[0]!.props;
    await fireEvent.press(screen.getByTestId('delete'));
    await screen.rerender(menu(false));
    expect(chosen).not.toHaveBeenCalled();
    await act(async () => onDismiss());
    expect(chosen).toHaveBeenCalledTimes(1);
    await act(async () => jest.runAllTimers());
    expect(chosen).toHaveBeenCalledTimes(1);
  });

  test('acts also when its owner took it away, and not when nothing was chosen', async () => {
    await render(menu(true));
    await fireEvent.press(screen.getByTestId('delete'));
    await screen.unmount();
    await act(async () => jest.runAllTimers());
    expect(chosen).toHaveBeenCalledTimes(1);
    await render(menu(true));
    await screen.rerender(menu(false));
    await act(async () => jest.runAllTimers());
    expect(chosen).toHaveBeenCalledTimes(1);
  });
});

test('a picture moves only for whoever chose that and does not want less motion', async () => {
  await choose({ reduceMotion: false, syncReducedMotion: false });
  await render(<Avatar name="Ada" url="/a.webp" animatedUrl="/a.gif" size={40} />);
  const shown = () => JSON.stringify(screen.toJSON());
  expect(shown()).toContain('/a.webp');
  await act(async () => useSettingsStore.setState({ avatarAnimation: 'always' }));
  expect(shown()).toContain('/a.gif');
  await choose({ reduceMotion: true });
  expect(shown()).toContain('/a.webp');
});

test('notices stay at least as long as chosen, and longer ones are not cut short', async () => {
  jest.useFakeTimers();
  try {
    await render(<Toasts />);
    await choose({ notificationDuration: 10 });
    await act(async () => {
      useToastStore.getState().addToast('info', 'kısa', 1000);
      useToastStore.getState().addToast('info', 'uzun', 15000);
    });
    await act(async () => jest.advanceTimersByTime(9000));
    expect(screen.getByText('kısa')).toBeTruthy();
    await act(async () => jest.advanceTimersByTime(2000));
    expect(screen.queryByText('kısa')).toBeNull();
    expect(screen.getByText('uzun')).toBeTruthy();
    await act(async () => jest.advanceTimersByTime(5000));
    expect(screen.queryByText('uzun')).toBeNull();
  } finally {
    jest.useRealTimers();
  }
});

test('the own page opens the profile to change it', async () => {
  await signIn();
  await press('tab-you');
  await press('edit-profile');
  expect(await screen.findByTestId('profile-save')).toBeTruthy();
});
