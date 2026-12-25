/** What the tests of the server pages share. */
import { act, fireEvent, screen } from '@testing-library/react-native';
import i18n from '../../../client/src/i18n';
import { Permissions } from '../../../client/src/utils/permissions';
import { navigation } from '../navigation';
import type { Routes } from '../routes';
import { server, signIn, user } from '../../test/app';

export const text = (key: string, values: Record<string, unknown> = {}) =>
  i18n.t(key, values) as string;

export const role = (id: string, name: string, position: number, more: object = {}) => ({
  id,
  name,
  color: '#3498DB',
  position,
  permissions: Permissions.ReadMessages,
  is_default: false,
  is_owner: false,
  mentionable: false,
  ...more,
});
export const everyone = role('r1', 'everyone', 1, { is_default: true });
export const guest = role('r2', 'Guest', 2);
export const helper = role('r3', 'Helper', 3);
export const boss = role('r4', 'Boss', 4);
export const owner = role('r5', 'Owner', 5, { is_owner: true });

/** This person's place in the server, before signing in. */
export function be(permissions: number, roles: object[] = [everyone, boss]) {
  server.answers['GET /servers/s1/members'] = [
    { ...user, nickname: null, custom_status: null, roles, effective_permissions: permissions },
  ];
}
/** The same with the whole server at hand. */
export const beOwner = () => be(Permissions.Admin, [everyone, owner]);

export async function visit<Name extends keyof Routes>(name: Name, params?: Routes[Name]) {
  await signIn();
  await screen.findByTestId('server-menu');
  await act(async () => (navigation.navigate as (n: string, p?: object) => void)(name, params));
}
export const visitSection = (section: string) =>
  visit('ServerSettings', { serverId: 's1', section } as Routes['ServerSettings']);

/** Turns a switch over. */
export const flip = (testID: string) => {
  const control = screen.getByTestId(testID);
  return fireEvent(control, 'valueChange', !control.props.value);
};

export const body = (call: { body: string } | undefined) => JSON.parse(call?.body || 'null');
