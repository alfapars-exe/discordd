/** What the tests of the conversations share. */
import { fireEvent, screen } from '@testing-library/react-native';
import i18n from '../../../client/src/i18n';
import { sent, server, user } from '../../test/app';

export const person = (id: string, username: string, more: object = {}) => ({
  id,
  username,
  display_name: null,
  avatar_url: null,
  status: 'online',
  ...more,
});
export const berk = person('u2', 'berk', { display_name: 'Berk' });
export const cem = person('u3', 'cem', { display_name: 'Cem' });

export const dm = (id: string, other: object, more: object = {}) => ({
  id,
  other_user: other,
  e2ee_enabled: false,
  status: 'accepted',
  initiated_by: null,
  created_at: '2026-12-01T00:00:00Z',
  last_message_at: '2026-12-20T00:00:00Z',
  is_pinned: false,
  is_muted: false,
  unread_count: 0,
  last_message: null,
  ...more,
});

export const group = (more: object = {}) => ({
  id: 'g1',
  owner_id: 'u1',
  name: 'Tatil',
  icon_url: null,
  key_epoch: 1,
  call_room_key: 'room',
  created_at: '2026-12-01T00:00:00Z',
  updated_at: '2026-12-01T00:00:00Z',
  members: [user, berk],
  unread_count: 0,
  is_muted: false,
  ...more,
});

export const friendship = (id: string, who: typeof berk) => ({
  id,
  status: 'accepted',
  created_at: '2026-01-01T00:00:00Z',
  user_id: who.id,
  username: who.username,
  display_name: who.display_name,
  avatar_url: null,
  user_status: 'online',
  user_custom_status: null,
});

/** The conversations the server knows, before signing in. */
export function conversations(dms: object[], groups: object[] = []) {
  server.answers['GET /dms'] = dms;
  server.answers['GET /group-dms'] = { group_dms: groups };
}

export const text = (key: string, values: Record<string, unknown> = {}) =>
  i18n.t(key, values) as string;
export const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
export const hold = async (id: string) => fireEvent(await screen.findByTestId(id), 'longPress');
export const type = async (id: string, value: string) =>
  fireEvent.changeText(await screen.findByTestId(id), value);
export const body = (method: string, path: string) => JSON.parse(sent(method, path).at(-1)!.body);
