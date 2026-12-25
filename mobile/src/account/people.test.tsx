import { act, screen, waitFor } from '@testing-library/react-native';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { sent, server, signIn } from '../../test/app';
import { bodies, openSettings, press, type } from './testHelp';

test('unblocks someone, and keeps them listed while that fails', async () => {
  server.answers['GET /users/blocked'] = [
    {
      id: 'f1',
      status: 'blocked',
      created_at: '2026-12-25T09:00:00Z',
      user_id: 'u2',
      username: 'bob',
      display_name: 'Bob',
      avatar_url: null,
      user_status: 'offline',
      user_custom_status: null,
    },
  ];
  server.answers['DELETE /users/u2/block'] = () => [500, 'internal'];
  await signIn();
  await openSettings('blocked-users');
  await press('unblock-u2');
  await waitFor(() => expect(sent('DELETE', '/users/u2/block')).toHaveLength(1));
  expect(await screen.findByText('Engel kaldırılamadı.')).toBeTruthy();
  expect(screen.getByTestId('blocked-u2')).toBeTruthy();
  server.answers['DELETE /users/u2/block'] = () => {
    server.answers['GET /users/blocked'] = [];
    return [200, null];
  };
  await press('unblock-u2');
  await waitFor(() => expect(screen.queryByTestId('blocked-u2')).toBeNull());
});

test('finds an ignored person and stops ignoring only them', async () => {
  server.answers['GET /users/me/preferences'] = {
    user_id: 'u1',
    updated_at: '',
    data: { privacy: { ignoredUsers: { aa: true, bb: true }, spamFilter: 'all' } },
  };
  await signIn();
  await openSettings('blocked-users');
  expect(await screen.findByTestId('ignored-aa')).toBeTruthy();
  await type('search-ignored', 'B');
  expect(screen.queryByTestId('ignored-aa')).toBeNull();
  await press('unignore-bb');
  expect(screen.queryByTestId('ignored-bb')).toBeNull();
  await waitFor(() => expect(sent('PATCH', '/users/me/preferences')).toHaveLength(1), {
    timeout: 3000,
  });
  expect(bodies('PATCH', '/users/me/preferences')[0].data.privacy.ignoredUsers).toEqual({
    aa: true,
    bb: false,
  });
});

const device = (id: string) => ({
  id: `row-${id}`,
  user_id: 'u1',
  device_id: id,
  display_name: id,
  last_seen_at: '2026-12-25T09:00:00Z',
});

test('warns of an unknown device of one’s own and removes it', async () => {
  await signIn();
  await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
  const here = useE2EEStore.getState().localDeviceId!;
  server.answers['GET /devices'] = [device(here), device('laptop'), device('stranger')];
  await act(async () =>
    useE2EEStore.getState().markPeerTrustAlert({
      userId: 'u1',
      deviceId: 'stranger',
      kind: 'own_new_device',
    } as Parameters<ReturnType<typeof useE2EEStore.getState>['markPeerTrustAlert']>[0]),
  );
  await openSettings('encryption');
  await screen.findByTestId('trust-stranger');
  expect(screen.queryByTestId('trust-laptop')).toBeNull();
  expect(screen.queryByTestId(`remove-${here}`)).toBeNull();
  expect(await screen.findByTestId('fingerprint')).toHaveTextContent(
    /^([0-9a-f]{4} ){7}[0-9a-f]{4}$/,
  );

  server.answers['DELETE /devices/stranger'] = () => [500, 'internal'];
  await press('remove-stranger');
  await press('confirm-yes');
  expect(await screen.findByText('Cihaz kaldırılamadı')).toBeTruthy();
  expect(screen.getByTestId('device-stranger')).toBeTruthy();
  server.answers['DELETE /devices/stranger'] = null;
  server.answers['GET /devices'] = [device(here), device('laptop')];
  await press('remove-stranger');
  await press('confirm-yes');
  await waitFor(() => expect(screen.queryByTestId('device-stranger')).toBeNull());
  expect(useE2EEStore.getState().peerTrustAlerts['u1:stranger']).toBeUndefined();
});

test('says when blocked people or the devices cannot be loaded, and tries again', async () => {
  let broken = true;
  const failing = () => (broken ? [500, 'down'] : [200, []]) as [number, unknown];
  server.answers['GET /users/blocked'] = failing;
  await signIn();
  await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
  server.answers['GET /devices'] = failing;
  for (const [section, retry, empty] of [
    ['blocked-users', 'blocked-retry', 'Kimseyi engellemediğiniz'],
    ['encryption', 'devices-retry', 'Kayıtlı başka cihaz yok'],
  ] as const) {
    broken = true;
    await openSettings(section);
    await screen.findByTestId(retry);
    expect(screen.queryByText(empty)).toBeNull();
    broken = false;
    await press(retry);
    await waitFor(() => expect(screen.queryByTestId(retry)).toBeNull());
    expect(await screen.findByText(empty)).toBeTruthy();
  }
});
