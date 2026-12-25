import { act, screen, waitFor, within } from '@testing-library/react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useCosmeticsStore } from '../../../client/src/stores/cosmeticsStore';
import { sent, server, signIn } from '../../test/app';
import { answerWithCodes, fails } from './codedErrors';
import { bodies, openSettings, press, turn } from './testHelp';

beforeAll(answerWithCodes);

const EQUIP = '/users/me/cosmetics/equipped';
const item = (id: string, type: string, asset: object, part = {}) => ({
  id,
  server_id: null,
  type,
  format: 'css',
  name: id,
  description: null,
  asset: { v: 1, ...asset },
  animated: false,
  availability: 'free',
  created_at: '2026-12-25T09:00:00Z',
  ...part,
});
const items = [
  ...['aurora', 'ember', 'frost', 'sakura', 'circuit', 'laurel'].map((frame) =>
    item(`b_frame_${frame}`, 'avatar_frame', { frame }, { format: 'svg' }),
  ),
  item('b_name_gold', 'name_style', { font: 'bold', stops: ['#ffe9a8', '#ffc94d'], angle: 90 }),
  item('dark', 'name_style', { font: 'mono', stops: ['#000000'], angle: 0 }),
  item('plate', 'nameplate', { stops: ['#112233', '#445566'], angle: 90, pattern: 'dots' }),
  item(
    'theirs',
    'nameplate',
    { stops: ['#112233', '#445566'], angle: 90, pattern: 'none' },
    {
      server_id: 's1',
    },
  ),
  item('dusk', 'profile_theme', { accent: '#112233', gradient: ['#112233', '#445566'], angle: 0 }),
  item('b_effect_snow', 'profile_effect', { effect: 'snow', color: '#ffffff' }, { animated: true }),
];
const worn = (id: string) => {
  const { format, animated, asset } = items.find((one) => one.id === id)!;
  return { item_id: id, format, animated, asset };
};
const mine = (equipped = {}, part = {}) => ({
  items,
  grants: [],
  equipped: { global: {}, servers: {}, ...equipped },
  plain_server_ids: [],
  ...part,
});

test('tries things on, and saves only what changed', async () => {
  server.answers['GET /users/me/cosmetics'] = mine({
    global: { nameplate: worn('plate'), avatar_frame: worn('b_frame_frost') },
  });
  server.answers[`PUT ${EQUIP}`] = () => fails(403, 'COSMETIC_NOT_OWNED');
  await signIn();
  await openSettings('cosmetics');
  expect(await screen.findByText('Ayaz')).toBeTruthy();
  await press('cosmetic-avatar_frame');
  await press('cosmetic-item-b_frame_sakura');
  await press('cosmetic-nameplate');
  // What belongs to a server is worn only there.
  expect(screen.queryByTestId('cosmetic-item-theirs')).toBeNull();
  await press('cosmetic-item-none');
  expect(screen.queryByTestId('nameplate')).toBeNull();
  await press('cosmetic-profile_effect');
  await press('cosmetic-item-b_effect_snow');
  expect(screen.getByTestId('effect', { includeHiddenElements: true })).toBeTruthy();
  await press('cosmetics-save');
  expect(await screen.findByText('Bu süse sahip değilsin.')).toBeTruthy();
  expect(screen.getByText('Sakura')).toBeTruthy();

  server.answers[`PUT ${EQUIP}`] = mine({
    global: { avatar_frame: worn('b_frame_sakura'), profile_effect: worn('b_effect_snow') },
  });
  await press('cosmetics-save');
  expect(await screen.findByText('Süsler kaydedildi')).toBeTruthy();
  expect(bodies('PUT', EQUIP)[1]).toEqual({
    scope: 'global',
    slots: { avatar_frame: 'b_frame_sakura', nameplate: null, profile_effect: 'b_effect_snow' },
  });
  expect(screen.getByTestId('cosmetics-save')).toBeDisabled();
});

test('warns of a name that cannot be read and draws every kind', async () => {
  server.answers['GET /users/me/cosmetics'] = mine();
  await signIn();
  await openSettings('cosmetics');
  await press('cosmetic-name_style');
  expect(await screen.findByText(/okunaklı değil/)).toBeTruthy();
  await press('cosmetic-item-b_name_gold');
  const inCard = () => within(screen.getByTestId('profile-card')).queryByLabelText('Ada');
  expect(inCard()).toBeTruthy();
  await act(async () => useAccessibilityStore.setState({ showDisplayNameStyles: false }));
  expect(inCard()).toBeNull();
  await act(async () => useAccessibilityStore.setState({ showDisplayNameStyles: true }));
  await press('cosmetic-profile_theme');
  await press('cosmetic-item-dusk');
  await press('cosmetic-avatar_frame');
  expect(screen.getAllByTestId('frame')).toHaveLength(6);
});

test('in a server wears its own things, inherits the rest or looks plain', async () => {
  server.answers['GET /users/me/cosmetics'] = mine(
    { global: { avatar_frame: worn('b_frame_ember') } },
    {
      grants: [
        {
          item_id: 'theirs',
          server_id: 's1',
          granted_by: null,
          reason: 'yarışma',
          granted_at: '2026-12-25T09:00:00Z',
        },
      ],
    },
  );
  await signIn();
  await openSettings('cosmetics');
  expect(await screen.findByTestId('grant-theirs')).toHaveTextContent(/theirs · Ev · .*yarışma/);
  await press('cosmetics-scope');
  await press('cosmetics-scope-s1');
  expect(screen.getAllByTestId('frame')).toHaveLength(3);
  await press('cosmetic-nameplate');
  await press('cosmetic-item-theirs');
  expect(screen.getByTestId('cosmetics-scope')).toBeDisabled();
  await press('cosmetics-reset');

  server.answers['PUT /users/me/cosmetics/plain-servers/s1'] = () => fails(429, 'RATE_LIMITED');
  await turn('plain-here', true);
  expect(await screen.findByText('Çok fazla değişiklik. Lütfen biraz bekle.')).toBeTruthy();
  expect(screen.getByTestId('plain-here').props.value).toBe(false);
  server.answers['PUT /users/me/cosmetics/plain-servers/s1'] = null;
  await waitFor(() => expect(screen.getByTestId('plain-here')).toBeEnabled());
  await turn('plain-here', true);
  await waitFor(() => expect(useCosmeticsStore.getState().mine?.plain_server_ids).toEqual(['s1']));
});

test('says so when the cosmetics cannot be read, and hides those of others', async () => {
  server.answers['GET /users/me/cosmetics'] = () => [500, 'internal'];
  await signIn();
  await openSettings('cosmetics');
  await screen.findByTestId('cosmetics-error');
  server.answers['GET /users/me/cosmetics'] = mine();
  await press('cosmetics-retry');
  await screen.findByTestId('cosmetic-nameplate');
  server.answers['GET /users/me/preferences'] = { user_id: 'u1', updated_at: '', data: {} };
  await turn('plain-view', true);
  expect(screen.getByTestId('plain-view').props.value).toBe(true);
  expect(sent('PUT', EQUIP)).toHaveLength(0);
});
