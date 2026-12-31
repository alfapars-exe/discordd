import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { sent, server, signIn, type Call } from '../../test/app';
import { changes, choose, open, press, storePreferences, toggle } from './testing';

const on = (id: string) => screen.getByTestId(id).props.value;
const grant = {
  application_id: 'g1',
  application_name: 'Satranç',
  application_username: 'chess',
  messaging_enabled: true,
  revision: 3,
  authorized_at: '2026-12-01T09:00:00Z',
  updated_at: '2026-12-01T09:00:00Z',
};
const list = '/application-game-grants';

beforeEach(() => storePreferences());

test('activity: sharing in general, with new servers, with one and with all servers', async () => {
  storePreferences({ privacy: { gameActivityServerOverrides: { old: false } } });
  await signIn();
  await open('activity-privacy');
  await waitFor(() => expect(screen.queryByTestId('activity-waiting')).toBeNull());
  await toggle('activity-share', true);
  await choose('activity-new-server', 'small');
  await toggle('activity-allowFriendsToJoinGame', true);
  await toggle('activity-allowVoiceParticipantsToJoinGame', true);
  await fireEvent.changeText(screen.getByTestId('activity-search'), 'yok');
  expect(screen.queryByTestId('activity-server-s1')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('activity-search'), '');
  await choose('activity-sort', 'sidebar');
  await press('activity-enable-all');
  expect(on('activity-server-s1')).toBe(true);
  await toggle('activity-server-s1', false);
  expect(await changes()).toEqual([
    {
      privacy: {
        shareGameActivity: true,
        gameActivityNewServerAudience: 'small',
        allowFriendsToJoinGame: true,
        allowVoiceParticipantsToJoinGame: true,
        gameActivityServerOverrides: { s1: false },
      },
    },
  ]);
});

test('activity: nothing can be changed before the choices of this account are there', async () => {
  await signIn();
  await waitFor(() => expect(usePreferencesStore.getState().isLoaded).toBe(true));
  await act(async () => usePreferencesStore.setState({ isLoaded: false }));
  await open('activity-privacy');
  expect(await screen.findByTestId('activity-waiting')).toBeTruthy();
  expect(screen.getByTestId('activity-share')).toBeDisabled();
  expect(screen.queryByTestId('activity-server-s1')).toBeNull();
});

test('linked games: one is allowed, silenced and removed', async () => {
  server.answers[`GET ${list}`] = { grants: [] };
  server.answers[`PUT ${list}/g1`] = ({ body }: Call) => {
    const { messaging_enabled, expected_revision } = JSON.parse(body);
    return [200, { ...grant, messaging_enabled, revision: expected_revision + 1 }];
  };
  server.answers[`DELETE ${list}/g1`] = {
    ...grant,
    messaging_enabled: false,
    revision: 9,
    revoked_at: '2026-12-02T09:00:00Z',
  };
  await signIn();
  await open('registered-games');
  await waitFor(() => expect(screen.getByTestId('games-refresh')).toBeEnabled());
  await fireEvent.changeText(screen.getByTestId('game-id'), ' g1 ');
  await press('game-authorize');
  await press('confirm-no');
  expect(sent('PUT', `${list}/g1`)).toHaveLength(0);
  await press('game-authorize');
  await press('confirm-yes');
  await waitFor(() => expect(screen.getByTestId('game-messages-g1')).toBeEnabled());
  await toggle('game-messages-g1', false);
  await waitFor(() => expect(on('game-messages-g1')).toBe(false));
  expect(sent('PUT', `${list}/g1`).map(({ body }) => JSON.parse(body))).toEqual([
    { expected_revision: 0, messaging_enabled: true },
    { expected_revision: 1, messaging_enabled: false },
  ]);
  await press('game-revoke-g1');
  await press('confirm-yes');
  expect(await screen.findByTestId('game-authorize-g1')).toBeTruthy();
});

test('linked games: a change made elsewhere is loaded, and a failed list can be tried again', async () => {
  server.answers[`GET ${list}`] = () => [500, 'down'];
  await signIn();
  await open('registered-games');
  expect(await screen.findByTestId('games-problem')).toBeTruthy();
  server.answers[`GET ${list}`] = { grants: [grant] };
  await press('games-refresh');
  await waitFor(() => expect(on('game-messages-g1')).toBe(true));
  expect(screen.queryByTestId('games-problem')).toBeNull();
  server.answers[`GET ${list}`] = { grants: [{ ...grant, messaging_enabled: false, revision: 5 }] };
  server.answers[`PUT ${list}/g1`] = () => [409, 'conflict'];
  await toggle('game-messages-g1', false);
  expect(await screen.findByTestId('games-problem')).toBeTruthy();
  expect(sent('GET', list)).toHaveLength(3);
});
