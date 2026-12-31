import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { sent, server, signIn, type Call } from '../../test/app';
import { changes, choose, open, press, step, storePreferences, toggle } from './testing';

const clip = {
  id: 'c1',
  name: 'Gong',
  url: '/api/uploads/entrance/0123456789abcdef.wav',
  duration_ms: 1200,
  size: 57644,
  created_at: '2026-12-01T09:00:00Z',
};
const path = '/users/me/entrance-sounds';
const selection = '/users/me/entrance-selection';
const bodies = () => sent('PUT', selection).map(({ body }) => JSON.parse(body));

beforeEach(() => {
  storePreferences();
  server.answers[`GET ${path}`] = { sounds: [clip], selections: [] };
  let stored: { scope: string }[] = [];
  server.answers[`PUT ${selection}`] = ({ body }: Call) => {
    const { scope, kind, sound_id = null, preset = null } = JSON.parse(body);
    stored = stored.filter((other) => other.scope !== scope);
    const updated_at = '2026-12-02T09:00:00Z';
    if (kind !== 'none') {
      stored.push({ scope, kind, sound_id, preset, updated_at } as { scope: string });
    }
    return [200, stored];
  };
});

test('a ready-made sound everywhere, a clip on one server, and none there again', async () => {
  await signIn();
  await open('entrance');
  await screen.findByTestId('entrance-global');
  expect(screen.getByTestId('entrance-global-save')).toBeDisabled();
  await choose('entrance-global', 'preset');
  await choose('entrance-global-theme', 'bell');
  await choose('entrance-global-waveform', 'sine');
  await step('entrance-global-pitch', 'increment');
  await step('entrance-global-duration', 'decrement');
  await press('entrance-global-save');
  await choose('entrance-add', 's1');
  await waitFor(() => expect(screen.getByTestId('entrance-s1')).toBeEnabled());
  await choose('entrance-s1', 'clip');
  expect(screen.getByTestId('entrance-s1-save')).toBeDisabled();
  await choose('entrance-s1-which', 'c1');
  await press('entrance-s1-save');
  await waitFor(() => expect(bodies()).toHaveLength(2));
  await waitFor(() => expect(screen.getByTestId('entrance-s1-drop')).toBeEnabled());
  await press('entrance-s1-drop');
  await waitFor(() => expect(screen.queryByTestId('entrance-s1')).toBeNull());
  expect(bodies()).toEqual([
    {
      scope: 'global',
      kind: 'preset',
      preset: { v: 1, theme: 'bell', waveform: 'sine', pitch: 1, duration_ms: 750 },
    },
    { scope: 's1', kind: 'clip', sound_id: 'c1' },
    { scope: 's1', kind: 'none' },
  ]);
});

test('clips are renamed and deleted; a refusal is said and changes nothing', async () => {
  server.answers[`PATCH ${path}/c1`] = () => [500, 'down'];
  server.answers[`DELETE ${path}/c1`] = {};
  await signIn();
  await open('entrance');
  await press('clip-rename-c1');
  await fireEvent.changeText(screen.getByTestId('clip-name'), ' ');
  expect(screen.getByTestId('clip-save')).toBeDisabled();
  await fireEvent.changeText(screen.getByTestId('clip-name'), 'Büyük gong');
  await press('clip-save');
  expect(await screen.findByTestId('entrance-problem')).toBeTruthy();
  server.answers[`PATCH ${path}/c1`] = { ...clip, name: 'Büyük gong' };
  await waitFor(() => expect(screen.getByTestId('clip-save')).toBeEnabled());
  await press('clip-save');
  expect(await screen.findByText('Büyük gong')).toBeTruthy();
  await waitFor(() => expect(screen.getByTestId('clip-delete-c1')).toBeEnabled());
  await press('clip-delete-c1');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByText('Büyük gong')).toBeNull());
});

test('hearing others is kept on the account, even while the own sounds cannot be loaded', async () => {
  server.answers[`GET ${path}`] = () => [500, 'down'];
  await signIn();
  await open('entrance');
  expect(await screen.findByTestId('entrance-load-problem')).toBeTruthy();
  await step('entrance-volume', 'increment');
  await toggle('entrance-hear', false);
  expect(await changes()).toEqual([{ entrance_sounds: { volume: 71, enabled: false } }]);
  server.answers[`GET ${path}`] = { sounds: [clip], selections: [] };
  await press('entrance-retry');
  expect(await screen.findByTestId('entrance-global')).toBeTruthy();
});
