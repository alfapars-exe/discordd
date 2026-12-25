/** The choices on the accessibility and privacy pages, as the rest of the app shows them. */
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useCosmeticsStore } from '../../../client/src/stores/cosmeticsStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { CosmeticSlots } from '../../../client/src/types/cosmetics';
import { DEFAULT_ACCESSIBILITY } from '../../../client/src/utils/accessibilityPreferenceDefaults';
import { message, openChannel, push, sent, server, signIn, user } from '../../test/app';
import { berk, conversations, dm, dmMessage, friendship, history } from '../dm/testing';
import { navigation } from '../navigation';
import { saturate } from '../ui/theme';
import { choose, open, storePreferences } from './testing';

const bora = { id: 'u2', username: 'bora', display_name: 'Bora', avatar_url: null };
const byBora = (id: string, content: string, more: object = {}) => ({
  ...message(id, content),
  user_id: 'u2',
  author: bora,
  ...more,
});
const ROLE = '#3366ff';
const member = (who: object, roles: object[]) => ({
  ...who,
  status: 'online',
  custom_status: null,
  nickname: null,
  created_at: '2024-03-05T12:00:00Z',
  roles,
  effective_permissions: 0,
});
const withRoles = () => {
  const usta = { id: 'r2', name: 'Usta', color: ROLE, position: 2, permissions: 0 };
  server.answers['GET /servers/s1/members'] = [member(user, []), member(bora, [usta])];
};

const look = (choices: object) => act(async () => useAccessibilityStore.setState(choices));
type Node = { props: Record<string, unknown>; parent: Node | null };
const styleOf = (node: unknown): Record<string, unknown> =>
  Object.assign({}, ...[(node as Node).props.style].flat(9).filter(Boolean));
const rowOf = (id: string) => styleOf(screen.getByTestId(`message-row-${id}`));
/** What the text gets from itself or from the text around it. */
function textStyle(text: string, name: string) {
  let node = screen.getAllByText(text)[0] as unknown as Node | null;
  while (node && styleOf(node)[name] === undefined) node = node.parent;
  return node && styleOf(node)[name];
}
const pictures = () =>
  screen.container
    .queryAll((one) => one.type === 'Image')
    .map((one) => [one.props.source].flat()[0]?.uri as string | undefined)
    .join(' ');

beforeEach(() => storePreferences());
afterEach(() => useAccessibilityStore.setState({ ...DEFAULT_ACCESSIBILITY }));

test('messages of channels and private conversations have the chosen text size', async () => {
  storePreferences({ accessibility: { chatFontSize: 20 } });
  conversations([dm('d1', berk)]);
  server.answers['GET /dms/d1/messages'] = history([dmMessage('x1', 'd1', 'selam ada')]);
  await signIn();
  await openChannel();
  expect(textStyle('merhaba', 'fontSize')).toBe(20);
  await act(async () => useUIStore.getState().openTab('d1', 'dm', 'Berk'));
  await screen.findByText('selam ada');
  expect(textStyle('selam ada', 'fontSize')).toBe(20);
  await look({ chatFontSize: 13 });
  expect(textStyle('selam ada', 'fontSize')).toBe(13);
});

test('compact messages have no picture beside them', async () => {
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'selam'));
  expect(await screen.findByTestId('author-m2')).toBeTruthy();
  await look({ messageStyle: 'compact' });
  expect(screen.queryByTestId('author-m2')).toBeNull();
  expect(screen.getByText('selam')).toBeTruthy();
});

test('groups of messages keep the chosen distance, also after signing in again', async () => {
  storePreferences({ accessibility: { messageGroupGapPx: 4 } });
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'bir'));
  await push('message_create', byBora('m3', 'iki'));
  await screen.findByText('iki');
  expect(rowOf('m2').marginTop).toBe(4);
  expect(rowOf('m3').marginTop).toBeUndefined();
  await look({ messageGroupGapPx: 24 });
  expect(rowOf('m2').marginTop).toBe(24);
});

test('styled names are plain where the reader does not want them', async () => {
  const name_style = {
    item_id: 'gold',
    format: 'css',
    animated: false,
    asset: { v: 1, font: 'mono', stops: ['#ffe9a8', '#ffc94d'], angle: 90 },
  };
  server.answers['GET /servers/s1/cosmetics'] = { users: { u2: { name_style } } };
  server.answers['GET /users/u2/profile'] = { ...bora, created_at: '2024-03-05T12:00:00Z' };
  withRoles();
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'selam'));
  await waitFor(() => expect(textStyle('a', 'color')).toBe('#ffc94d'));
  await look({ showDisplayNameStyles: false });
  expect(screen.queryByText('a')).toBeNull();
  expect(screen.getAllByText('Bora').length).toBeGreaterThan(0);

  await fireEvent.press(screen.getByTestId('author-m2'));
  const name = async () => within(await screen.findByTestId('profile-name'));
  expect((await name()).getByText('Bora')).toBeTruthy();
  await look({ showDisplayNameStyles: true });
  expect(styleOf((await name()).getByLabelText('Bora')).fontFamily).toBe('monospace');
  expect(styleOf((await name()).getByText('B')).color).toBe('#ffe9a8');
  expect(styleOf((await name()).getByText('a')).color).toBe('#ffc94d');
});

test('frames move only on a profile, and plates are only behind the members of a server', async () => {
  const still = '/api/uploads/cosmetics/0123456789abcdef.png';
  const moving = '/api/uploads/cosmetics/fedcba9876543210.gif';
  const animated = {
    v: 1,
    url: still,
    animated_url: moving,
  };
  const plate = { v: 1, stops: ['#112233', '#445566'], angle: 90, pattern: 'grain' };
  const effect = { v: 1, effect: 'glow', color: '#ffc94d' };
  const wears = (format: string, asset: object) => ({
    avatar_frame: { item_id: 'f', format, animated: true, asset },
    nameplate: { item_id: 'p', format: 'css', animated: false, asset: plate },
    profile_effect: { item_id: 'e', format: 'css', animated: false, asset: effect },
  });
  const raster = wears('raster', animated);
  server.answers['GET /servers/s1/cosmetics'] = { users: { u2: raster } };
  server.answers['GET /users/u2/profile'] = { ...bora, created_at: '2024-03-05T12:00:00Z' };
  withRoles();
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'selam'));
  await waitFor(() => expect(pictures()).toContain(still));
  expect(pictures()).not.toContain(moving);

  await act(async () => navigation.navigate('Members', { serverId: 's1' }));
  const row = within(await screen.findByTestId('member-u2'));
  expect(row.getByTestId('frame')).toBeTruthy();
  expect(row.getByTestId('nameplate')).toBeTruthy();
  expect(row.getAllByTestId('pattern-grain')).toHaveLength(2);
  expect(within(screen.getByTestId('member-u1')).queryByTestId('nameplate')).toBeNull();
  expect(pictures()).not.toContain(moving);

  await fireEvent.press(screen.getByTestId('member-u2'));
  await screen.findByTestId('profile-name');
  expect(screen.getByTestId('effect', { includeHiddenElements: true })).toBeTruthy();
  expect(pictures()).toContain(moving);
  await look({ reduceMotion: true });
  expect(pictures()).not.toContain(moving);

  const { setState } = useCosmeticsStore;
  await act(async () =>
    setState((s) => ({
      byServer: {
        ...s.byServer,
        s1: { u2: wears('svg', { v: 1, frame: 'aurora' }) as CosmeticSlots },
      },
    })),
  );
  expect(screen.getAllByTestId('frame').length).toBeGreaterThan(0);
  expect(screen.queryByTestId('frame-moving')).toBeNull();
  await look({ reduceMotion: false });
  expect(screen.getAllByTestId('frame-moving')).toHaveLength(1);
});

test('rows are lower or higher with the density, but never too low to touch', async () => {
  withRoles();
  await signIn();
  const height = async (id: string) => styleOf(await screen.findByTestId(id)).minHeight;
  expect(await height('channel-genel')).toBe(48);
  await look({ density: 'compact' });
  expect(await height('channel-genel')).toBe(44);
  await look({ density: 'cozy' });
  expect(await height('channel-genel')).toBe(55);
  await act(async () => navigation.navigate('Members', { serverId: 's1' }));
  expect(await height('member-u2')).toBe(60);
  await look({ density: 'compact' });
  expect(await height('member-u2')).toBe(44);
});

test('softer colours reach the colours of roles only when that is chosen', async () => {
  withRoles();
  server.answers['GET /users/u2/profile'] = { ...bora, created_at: '2024-03-05T12:00:00Z' };
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'selam'));
  await waitFor(() => expect(textStyle('Bora', 'color')).toBe(ROLE));
  await look({ saturation: 20 });
  expect(textStyle('Bora', 'color')).toBe(ROLE);
  await look({ saturateCustomColors: true });
  expect(textStyle('Bora', 'color')).toBe(saturate(ROLE, 20));
  await fireEvent.press(screen.getByTestId('author-m2'));
  const dot = await screen.findByTestId('dot-Usta');
  expect(styleOf(dot).backgroundColor).toBe(saturate(ROLE, 20));
});

test('the colour of a role is on the name, on a dot or nowhere', async () => {
  withRoles();
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'selam'));
  await waitFor(() => expect(textStyle('Bora', 'color')).toBe(ROLE));
  expect(screen.queryByTestId('role-dot')).toBeNull();
  await look({ roleColorMode: 'dots' });
  expect(styleOf(screen.getByTestId('role-dot')).backgroundColor).toBe(ROLE);
  expect(textStyle('Bora', 'color')).not.toBe(ROLE);
  await look({ roleColorMode: 'hidden' });
  expect(screen.queryByTestId('role-dot')).toBeNull();
  expect(textStyle('Bora', 'color')).not.toBe(ROLE);
});

test('messages of bots stand out as chosen, and nobody else can look like one', async () => {
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', 'bakım', { author: { ...bora, is_bot: true } }));
  const fake = { ...bora, id: 'u3', username: 'bot', display_name: 'HiChat BOT' };
  await push('message_create', byBora('m3', 'BOT', { user_id: 'u3', author: fake }));
  await screen.findByTestId('message-row-m3');
  expect(rowOf('m2').borderLeftWidth).toBeUndefined();
  await look({ officialMessageStyle: 'subtle' });
  expect(rowOf('m2').borderLeftWidth).toBe(3);
  expect(rowOf('m2').backgroundColor).toBeUndefined();
  await look({ officialMessageStyle: 'prominent' });
  expect(rowOf('m2').backgroundColor).toBeTruthy();
  expect(rowOf('m3').borderLeftWidth).toBeUndefined();
  expect(rowOf('m3').backgroundColor).toBeUndefined();
});

test('moving emoji stand still in messages and reactions when that is chosen', async () => {
  const shown = { channels: 'show' };
  storePreferences({ privacy: { sensitiveMedia: shown, disturbingMedia: shown } });
  const kedi = '<a:kedi:0123456789abcdef>';
  await signIn();
  await openChannel();
  const reactions = [{ emoji: '<a:fedcba9876543210>', count: 1, users: ['u1'] }];
  await push('message_create', byBora('m2', `bak ${kedi}`, { reactions }));
  await screen.findByTestId('message-row-m2');
  await waitFor(() => expect(pictures()).toMatch(/0123456789abcdef\.gif/));
  expect(pictures()).toMatch(/fedcba9876543210\.gif/);
  await look({ disableAnimatedEmoji: true });
  expect(pictures()).toMatch(/0123456789abcdef\.png/);
  expect(pictures()).toMatch(/fedcba9876543210\.png/);
  expect(pictures()).not.toMatch(/\.gif/);
});

test('a picture always has a description, and shows it when that is chosen', async () => {
  await signIn();
  await openChannel();
  const file = { file_url: '/api/uploads/k.png', file_size: 9, mime_type: 'image/png' };
  const attachments = [{ id: 'a1', filename: 'kedi uyuyor.png', ...file }];
  await push('message_create', { ...message('m2', 'bak'), attachments });
  const picture = await screen.findByTestId('picture-kedi uyuyor.png');
  expect(picture.props.accessibilityLabel).toBe('kedi uyuyor.png');
  expect(screen.queryByText('kedi uyuyor.png')).toBeNull();
  await look({ showImageDescriptions: true });
  expect(screen.getByText('kedi uyuyor.png')).toBeTruthy();
});

const SPAM = 'https://ada@example.com/hediye';
const post = () => sent('POST', '/users/me/spam').map(({ body }) => JSON.parse(body));

test('spam is hidden from strangers, from everyone or from nobody', async () => {
  server.answers['GET /friends'] = [friendship('f1', { ...berk, id: 'u2' })];
  server.answers['GET /users/me/spam/decisions'] = { entries: [] };
  server.answers['POST /users/me/spam'] = {};
  await signIn();
  await openChannel();
  await push('message_create', byBora('m2', SPAM));
  const cem = { ...bora, id: 'u3', username: 'cem', display_name: 'Cem' };
  await push('message_create', byBora('m3', `${SPAM}2`, { user_id: 'u3', author: cem }));

  // The friend's stays, the stranger's is put into the spam box.
  expect(await screen.findByText(SPAM)).toBeTruthy();
  await waitFor(() => expect(screen.getAllByTestId('show-message')).toHaveLength(1));
  expect(screen.queryByText(`${SPAM}2`)).toBeNull();
  // The arriving message and its row each put it there; the server keeps one.
  await waitFor(() => expect(post()).not.toEqual([]));
  expect(new Set(post().map((entry) => entry.message_id))).toEqual(new Set(['m3']));
  expect(post()[0]).toMatchObject({
    source_kind: 'channel',
    channel_id: 'c1',
    message_id: 'm3',
    reasons: ['credential-link'],
  });

  await open('privacy');
  await choose('privacy-spamFilter', 'all');
  await act(async () => navigation.goBack());
  await waitFor(() => expect(screen.getAllByTestId('show-message')).toHaveLength(2));

  // Shown again by hand, it is only taken out of the box, not deleted.
  server.answers['POST /users/me/spam/restore'] = {};
  await fireEvent.press(screen.getAllByTestId('show-message')[0]!);
  await waitFor(() => expect(screen.getAllByTestId('show-message')).toHaveLength(1));
  expect(sent('POST', '/users/me/spam/restore')).toHaveLength(1);

  await open('privacy');
  await choose('privacy-spamFilter', 'off');
  await act(async () => navigation.goBack());
  await waitFor(() => expect(screen.queryByTestId('show-message')).toBeNull());
  expect(screen.getByText(SPAM)).toBeTruthy();
  expect(screen.getByText(`${SPAM}2`)).toBeTruthy();
});
