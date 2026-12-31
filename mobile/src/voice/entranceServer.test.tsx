/** What a server allows of entrance sounds, set by someone who may. */
import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { Permissions } from '../../../client/src/utils/permissions';
import { channel, sent, server, type Call } from '../../test/app';
import { be, body, flip, visitSection } from './../servers/testing';

const path = '/servers/s1/entrance-settings';

it('turns entrance sounds on, limits their length and leaves out a channel', async () => {
  be(Permissions.ManageSoundboard);
  const voice = (id: string, name: string) => ({ ...channel, id, name, type: 'voice' });
  server.answers['GET /servers/s1/channels'] = [
    {
      category: { id: '', name: '', position: 0 },
      channels: [voice('v1', 'Oda'), voice('v2', 'Mutfak')],
    },
  ];
  let settings = {
    server_id: 's1',
    enabled: false,
    max_duration_ms: 3000,
    disabled_channel_ids: ['v2'],
  };
  server.answers[`GET ${path}`] = () => [200, settings];
  server.answers[`PATCH ${path}`] = (call: Call) => {
    settings = { ...settings, ...body(call) };
    return [200, settings];
  };
  server.answers['PUT /servers/s1/channels/v1/entrance'] = { message: 'ok' };
  await visitSection('entrance-sounds');
  await screen.findByTestId('entrance-enabled');
  const value = (id: string) => screen.getByTestId(id).props.value;
  expect([value('entrance-Oda'), value('entrance-Mutfak')]).toEqual([true, false]);

  await flip('entrance-enabled');
  await waitFor(() => expect(value('entrance-enabled')).toBe(true));
  await fireEvent(screen.getByTestId('entrance-length'), 'accessibilityAction', {
    nativeEvent: { actionName: 'decrement' },
  });
  await waitFor(() => expect(settings).toMatchObject({ enabled: true, max_duration_ms: 2900 }));
  await waitFor(() => expect(screen.getByTestId('entrance-Oda')).toBeEnabled());
  await flip('entrance-Oda');
  await waitFor(() => expect(value('entrance-Oda')).toBe(false));
  expect(body(sent('PUT', '/servers/s1/channels/v1/entrance')[0]!)).toEqual({ enabled: false });
});
