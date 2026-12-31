import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { channel, server, signIn, user } from '../../test/app';

test('finds a channel or a message by its name and opens it', async () => {
  const dm = {
    id: 'd1',
    other_user: { ...user, id: 'u2', username: 'isik', display_name: 'Işık' },
  };
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: 'k1', name: 'Oyun', position: 0 },
      channels: [channel, { ...channel, id: 'c2', name: 'duyuru' }],
    },
  ];
  server.answers['GET /dms'] = [dm];
  await signIn();
  await waitFor(() => expect(useDMStore.getState().channels).toHaveLength(1));

  await fireEvent.press(await screen.findByTestId('quick-switcher'));
  expect(screen.getByTestId('found-c1')).toBeTruthy();
  await fireEvent.changeText(screen.getByTestId('quick-search'), 'yok böyle');
  expect(screen.queryByTestId('found-c1')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('quick-search'), 'ISIK');
  expect(screen.queryByTestId('found-c2')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('quick-search'), 'ışık');
  await fireEvent.press(screen.getByTestId('found-d1'));
  expect(screen.queryByTestId('quick-search')).toBeNull();
  expect(useUIStore.getState().destination).toMatchObject({ type: 'dm', channelId: 'd1' });
});

test('keeps the server of the channel it opens', async () => {
  await signIn();
  await fireEvent.press(await screen.findByTestId('quick-switcher'));
  await fireEvent.press(await screen.findByTestId('found-c1'));
  expect(await screen.findByText('merhaba')).toBeTruthy();
  expect(useUIStore.getState().destination.serverInfo?.serverId).toBe('s1');
});
