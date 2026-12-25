import { act, fireEvent, screen } from '@testing-library/react-native';
import { navigation } from '../navigation';
import { sent, user } from '../../test/app';

export const type = (id: string, text: string) =>
  fireEvent.changeText(screen.getByTestId(id), text);
export const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
export const turn = (id: string, on: boolean) =>
  fireEvent(screen.getByTestId(id), 'valueChange', on);
export const bodies = (method: string, path: string) =>
  sent(method, path).map(({ body }) => JSON.parse(body));
export const openSettings = (section?: string) =>
  act(async () => navigation.navigate('Settings', section ? { section } : undefined));
/** What the server answers a sign-in with. */
export const session = () => ({
  access_token: `x.${btoa(JSON.stringify({ exp: 4102444800, sid: 's', user_id: 'u1' }))}.x`,
  refresh_token: '',
  user,
});
