/** What the tests of the conversations share. */
import { act, fireEvent, screen } from '@testing-library/react-native';
import i18n from '../../../client/src/i18n';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { sent, server, signIn, user } from '../../test/app';
import NativeVault from '../client/crypto/NativeVault';
import type { generateAllKeys } from '../client/crypto/signalProtocol';
import { navigation } from '../navigation';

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

export const dmMessage = (id: string, channelId: string, content: string | null, more = {}) => ({
  id,
  dm_channel_id: channelId,
  user_id: 'u2',
  content,
  created_at: '2026-12-20T09:00:00Z',
  edited_at: null,
  is_pinned: false,
  reply_to_id: null,
  referenced_message: null,
  author: berk,
  attachments: [],
  reactions: [],
  encryption_version: 0,
  ciphertext: null,
  sender_device_id: null,
  e2ee_metadata: null,
  ...more,
});
export const history = (messages: object[], more = false) => ({ messages, has_more: more });

/** Opens a conversation the way the rest of the app does. */
export async function openTalk(id: string, kind: 'dm' | 'group-dm' = 'dm') {
  await signIn();
  await screen.findByTestId('server-menu');
  await act(async () => useUIStore.getState().openTab(id, kind, 'Sohbet'));
}
export const page = () => navigation.getCurrentRoute();
export const toasts = () => useToastStore.getState().toasts.map((toast) => toast.message);

/** A device of someone else with its real keys, made by the same Rust code as this phone's. */
const made: Record<string, object> = {};
export const deviceOf = (userId: string) => (made[userId] ??= makeDevice(userId));
function makeDevice(userId: string) {
  const keys = JSON.parse(NativeVault.call(`peer-${userId}`, JSON.stringify({ op: 'generate' })))
    .value as Awaited<ReturnType<typeof generateAllKeys>>;
  const [first] = keys.oneTimePreKeys;
  return {
    device_id: `device-${userId}`,
    registration_id: keys.registrationId,
    identity_key: keys.identityPublicKey,
    signing_key: keys.signingPublicKey,
    signed_prekey_id: keys.signedPreKey.id,
    signed_prekey: keys.signedPreKey.publicKey,
    signed_prekey_signature: keys.signedPreKey.signature,
    one_time_prekey_id: first.id,
    one_time_prekey: first.publicKey,
  };
}
/** The devices the server tells of, before an encrypted message is sent. */
export function devices(...userIds: string[]) {
  server.answers['GET /dms/send-capabilities'] = {};
  server.answers['GET /users/u1/prekey-bundles'] = [];
  for (const id of userIds) {
    const device = deviceOf(id);
    server.answers[`GET /users/${id}/prekey-bundles`] = [device];
    server.answers[`GET /users/${id}/devices`] = [device];
  }
}

export const groupMessage = (id: string, more: object = {}) => ({
  id,
  group_id: 'g1',
  user_id: 'u2',
  content: null,
  encryption_version: 1,
  ciphertext: '[]',
  sender_device_id: 'device-u2',
  e2ee_metadata: '{"key_epoch":1}',
  key_epoch: 1,
  reply_to_id: null,
  created_at: '2026-12-20T09:00:00Z',
  edited_at: null,
  user: berk,
  reactions: [],
  attachments: [],
  ...more,
});
