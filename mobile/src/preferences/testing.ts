/** What the tests of this area share: the account's stored choices on the pretend server. */
import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { navigation } from '../navigation';
import { sent, server, type Call } from '../../test/app';

type Data = Record<string, unknown>;
const path = '/users/me/preferences';
const answer = (data: Data) => ({
  schema_version: 1,
  user_id: 'u1',
  data,
  updated_at: '2026-12-25T09:00:00Z',
});

export function storePreferences(data: Data = {}) {
  server.answers[`GET ${path}`] = answer(data);
  server.answers[`PATCH ${path}`] = ({ body }: Call) => [200, answer(JSON.parse(body).data)];
}

/** Waits until the app has sent its latest choices, and returns all that were sent. */
export async function changes(count = 1): Promise<Data[]> {
  await waitFor(() => expect(sent('PATCH', path)).toHaveLength(count), { timeout: 4000 });
  return sent('PATCH', path).map(({ body }) => JSON.parse(body).data);
}

export const open = (section: string) =>
  act(async () => navigation.navigate('Settings', { section }));

export const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));

export const toggle = async (id: string, value: boolean) =>
  fireEvent(await screen.findByTestId(id), 'valueChange', value);

export async function choose(id: string, value: string) {
  await press(id);
  await press(`${id}-${value}`);
}

export const step = async (id: string, actionName: 'increment' | 'decrement') =>
  fireEvent(await screen.findByTestId(id), 'accessibilityAction', { nativeEvent: { actionName } });
