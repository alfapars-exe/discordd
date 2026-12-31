import { Platform, processColor } from 'react-native';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useTimeFormatStore } from '../../../client/src/stores/timeFormatStore';
import { DEFAULT_ACCESSIBILITY } from '../../../client/src/utils/accessibilityPreferenceDefaults';
import { message, openChannel, push, server, signIn, user } from '../../test/app';
import { Found } from '../dm/Found';
import NativeSpeech from '../preferences/NativeSpeech';
import { storePreferences } from '../preferences/testing';

jest.mock('../preferences/NativeSpeech', () => ({
  __esModule: true,
  default: { speak: jest.fn(), stop: jest.fn() },
}));

const ROLE = '#3366ff';
const CODE = '0123456789abcdef';
const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const byBora = (id: string, content: string, more: object = {}) => ({
  ...message(id, content),
  user_id: 'u2',
  author: bora,
  ...more,
});
const look = (choices: object) => act(async () => useAccessibilityStore.setState(choices));
type Node = { props: Record<string, unknown>; parent: Node | null };
const styleOf = (node: unknown): Record<string, unknown> =>
  Object.assign({}, ...[(node as Node).props.style].flat(9).filter(Boolean));
const pictures = () =>
  screen.container
    .queryAll((one) => one.type === 'Image')
    .map((one) => [one.props.source].flat()[0]?.uri as string | undefined)
    .join(' ');
const open = async (...list: object[]) => {
  await signIn();
  await openChannel();
  for (const one of list) await push('message_create', one);
};

beforeEach(() => {
  const shown = { channels: 'show' };
  storePreferences({ privacy: { sensitiveMedia: shown, disturbingMedia: shown } });
});
afterEach(() => {
  useAccessibilityStore.setState({ ...DEFAULT_ACCESSIBILITY });
  useTimeFormatStore.setState({ timeFormat: 'auto' });
  jest.restoreAllMocks();
});

test('links in the text and on cards are underlined when that is chosen', async () => {
  const url = 'https://example.org/yazi';
  server.answers['GET /link-preview'] = { url, title: 'Yazı' };
  server.answers[`GET /invites/${CODE}/preview`] = { server_name: 'Bahçe', member_count: 3 };
  await open(byBora('m2', url), byBora('m3', `https://example.org/invite/${CODE}`));
  const lines = () =>
    [url, 'Yazı', 'Bahçe'].map((text) => styleOf(screen.getByText(text)).textDecorationLine);
  await screen.findByText('Yazı');
  await screen.findByText('Bahçe');
  expect(lines()).toEqual([undefined, undefined, undefined]);
  await look({ alwaysUnderlineLinks: true });
  expect(lines()).toEqual(['underline', 'underline', 'underline']);
});

test('names, mentions and shields have the colour of a role only when names may', async () => {
  const admin = { id: 'r2', name: 'Admin', color: ROLE, position: 2, permissions: 0 };
  const member = (who: object, roles: object[]) => ({ ...who, roles, effective_permissions: 0 });
  server.answers['GET /servers/s1/members'] = [member(user, []), member(bora, [admin])];
  await open(byBora('m2', 'selam <@u2>'));
  const colored = () =>
    screen.container.queryAll(
      (one) =>
        styleOf(one).color === ROLE ||
        (one.props.stroke as { payload?: number } | undefined)?.payload === processColor(ROLE),
    ).length;
  await waitFor(() => expect(styleOf(screen.getByText('@Bora')).color).toBe(ROLE));
  expect(colored()).toBe(3);
  await look({ roleColorMode: 'dots' });
  expect(styleOf(screen.getByTestId('role-dot')).backgroundColor).toBe(ROLE);
  expect(colored()).toBe(0);
  await look({ roleColorMode: 'hidden' });
  expect(screen.queryByTestId('role-dot')).toBeNull();
  expect(colored()).toBe(0);
});

test('GIFs wait for a tap in messages and in the viewer unless they may play', async () => {
  const file = { file_url: '/api/uploads/k.gif', file_size: 9, mime_type: 'image/gif' };
  const link = 'https://static.klipy.com/ii/a.gif';
  await open(
    byBora('m2', 'bak', { attachments: [{ id: 'a1', filename: 'kedi.gif', ...file }] }),
    byBora('m3', link),
  );
  await screen.findByTestId('picture-kedi.gif');
  await look({ autoplayGifs: false });
  const waiting = screen.getByTestId('still-kedi.gif');
  expect(pictures()).not.toMatch(/\.gif/);
  await fireEvent.press(screen.getByTestId('gif'));
  expect(pictures()).toContain(link);
  expect(pictures()).not.toContain('k.gif');
  await fireEvent.press(waiting);
  expect(pictures()).toContain('k.gif');
  await fireEvent.press(screen.getByTestId('picture-kedi.gif'));
  await fireEvent.press(await screen.findByTestId('still-kedi.gif'));
  expect(await screen.findByTestId('viewer-picture')).toBeTruthy();
  await fireEvent.press(screen.getByTestId('viewer-close'));
  await look({ autoplayGifs: true });
  await fireEvent.press(screen.getByTestId('picture-kedi.gif'));
  expect(await screen.findByTestId('viewer-picture')).toBeTruthy();
});

test('a sticker moves always, when touched or never', async () => {
  await open(byBora('m2', `<sticker:a:kedi:${CODE}>`));
  const sticker = await screen.findByTestId('sticker-kedi');
  const moves = () => pictures().includes(`${CODE}.gif`);
  expect(moves()).toBe(false);
  await fireEvent.press(sticker);
  expect(moves()).toBe(true);
  await look({ stickerAnimation: 'never' });
  expect(moves()).toBe(false);
  await fireEvent.press(sticker);
  await look({ stickerAnimation: 'always' });
  expect(moves()).toBe(true);
  // Less motion leaves it to a touch, as on the web.
  await look({ reduceMotion: true });
  expect(moves()).toBe(false);
  await fireEvent.press(sticker);
  expect(moves()).toBe(true);
});

test('times of messages and of found ones follow the chosen clock', async () => {
  const at = new Date();
  at.setHours(15, 4, 0, 0);
  const late = byBora('m2', 'geç', { created_at: at.toISOString() });
  await open(late);
  const clock = (timeFormat: '12' | '24') =>
    act(async () => useTimeFormatStore.setState({ timeFormat }));
  await clock('24');
  expect(await screen.findByText('15:04')).toBeTruthy();
  await clock('12');
  expect(screen.queryByText('15:04')).toBeNull();
  await screen.unmount();

  await render(<Found kind="dm" channelId="d1" message={late} writer={bora} onPress={() => {}} />);
  expect(screen.queryByText(/15:04/)).toBeNull();
  expect(screen.getByText(/0?3:04/)).toBeTruthy();
  await clock('24');
  expect(screen.getByText(/15:04/)).toBeTruthy();
});

test('a message is read aloud from its menu, where the phone can speak', async () => {
  await open(byBora('m2', 'günaydın'));
  const hold = () => fireEvent(screen.getByTestId('message-row-m2'), 'longPress');
  await hold();
  await fireEvent.press(await screen.findByTestId('message-speak'));
  await waitFor(() =>
    expect(NativeSpeech!.speak).toHaveBeenCalledWith('Bora: günaydın', 'tr-TR', 1),
  );
  const { speechSynthesis } = window;
  Object.assign(window, { speechSynthesis: undefined });
  try {
    await hold();
    expect(await screen.findByTestId('message-reply')).toBeTruthy();
    expect(screen.queryByTestId('message-speak')).toBeNull();
  } finally {
    Object.assign(window, { speechSynthesis });
  }
});

test('forwarding from the viewer waits until iOS says that it is gone', async () => {
  jest.replaceProperty(Platform, 'OS', 'ios');
  const file = { file_url: '/api/uploads/k.png', file_size: 9, mime_type: 'image/png' };
  await open(byBora('m2', '', { attachments: [{ id: 'a1', filename: 'kedi.png', ...file }] }));
  await fireEvent.press(await screen.findByTestId('picture-kedi.png'));
  const { onDismiss } = screen.container
    .queryAll((one) => one.type === 'Modal')
    .find((one) => one.queryAll((inner) => inner.props.testID === 'viewer').length)!.props;
  await fireEvent.press(screen.getByTestId('viewer-menu'));
  await fireEvent.press(await screen.findByTestId('viewer-forward'));
  expect(screen.queryByTestId('viewer')).toBeNull();
  expect(screen.queryByTestId('forward')).toBeNull();
  await act(async () => onDismiss());
  expect(await screen.findByTestId('forward')).toBeTruthy();
});
