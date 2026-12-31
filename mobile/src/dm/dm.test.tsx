import { act, fireEvent, screen, waitFor, within } from '@testing-library/react-native';
import { cacheDMMessage } from '../../../client/src/crypto/dmMessageCache';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import type { DMMessage } from '../../../client/src/types';
import { cacheDecryptedMessage, getCachedDecryptedMessage } from '../client/crypto/keyStorage';
import { push, sent, server, user, type Call } from '../../test/app';
import {
  berk,
  body,
  conversations,
  devices,
  dm,
  dmMessage,
  history,
  openTalk,
  page,
  press,
  text,
  toasts,
  type,
} from './testing';

const one = (more: object = {}) => {
  conversations([dm('d2', berk, more)]);
  server.answers['GET /dms/d2/messages'] = history([dmMessage('m1', 'd2', 'merhaba')]);
};
beforeEach(() => one({ unread_count: 1 }));
const channel = () => useDMStore.getState().channels.find((c) => c.id === 'd2');

describe('a direct conversation', () => {
  it('shows what was written, counts it as read and sends', async () => {
    await openTalk('d2');
    expect(await screen.findByText('merhaba')).toBeTruthy();
    await waitFor(() => expect(useDMStore.getState().dmUnreadCounts.d2).toBeUndefined());
    await type('composer', 'selam');
    await press('send');
    await waitFor(() => expect(sent('POST', '/dms/d2/messages')).toHaveLength(1));
    await waitFor(() => expect(screen.getByTestId('composer').props.value).toBe(''));
    await push(
      'dm_message_create',
      dmMessage('m2', 'd2', 'selam', { user_id: 'u1', author: user }),
    );
    expect(await screen.findByText('selam')).toBeTruthy();
    await push('dm_message_create', dmMessage('m3', 'd2', 'nasılsın'));
    expect(await screen.findByText('nasılsın')).toBeTruthy();
    expect(useDMStore.getState().dmUnreadCounts.d2).toBeUndefined();
  });

  it('says when it is not known, and opens once it is', async () => {
    conversations([]);
    await openTalk('d2');
    await screen.findByTestId('retry');
    expect(screen.queryByTestId('composer')).toBeNull();
    conversations([dm('d2', berk)]);
    await press('retry');
    expect(await screen.findByTestId('composer')).toBeTruthy();
  });

  it('gives a blocked person no composer until they are unblocked', async () => {
    await openTalk('d2');
    await press('open-details');
    await press('dm-block');
    await press('confirm-yes');
    await waitFor(() => expect(sent('POST', '/users/u2/block')).toHaveLength(1));
    expect(await screen.findByTestId('blocked', { includeHiddenElements: true })).toBeTruthy();
    expect(screen.queryByTestId('composer', { includeHiddenElements: true })).toBeNull();
    await fireEvent.press(screen.getByTestId('unblock', { includeHiddenElements: true }));
    expect(await screen.findByTestId('composer', { includeHiddenElements: true })).toBeTruthy();
  });
});

describe('a message request', () => {
  beforeEach(() => one({ status: 'pending', initiated_by: 'u2' }));

  it('is accepted, then can be answered', async () => {
    await openTalk('d2');
    expect(await screen.findByText('merhaba')).toBeTruthy();
    expect(screen.queryByTestId('composer')).toBeNull();
    await press('request-accept');
    expect(await screen.findByTestId('composer')).toBeTruthy();
  });

  it('stays when accepting fails', async () => {
    server.answers['POST /dms/channels/d2/accept'] = () => [500, 'down'];
    await openTalk('d2');
    await press('request-accept');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    expect(screen.getByTestId('request-received')).toBeTruthy();
    expect(screen.queryByTestId('composer')).toBeNull();
  });

  it('is refused, which closes the conversation', async () => {
    await openTalk('d2');
    server.answers['GET /dms'] = [];
    await press('request-decline');
    await waitFor(() => expect(page()?.name).toBe('Messages'));
    await waitFor(() => expect(channel()).toBeUndefined());
  });

  it('of this person only waits', async () => {
    one({ status: 'pending', initiated_by: 'u1' });
    await openTalk('d2');
    expect(await screen.findByTestId('request-waiting')).toBeTruthy();
    expect(screen.queryByTestId('request-accept')).toBeNull();
    expect(screen.queryByTestId('composer')).toBeNull();
  });
});

describe('encryption', () => {
  it('is turned on only after asking, and says when that fails', async () => {
    server.answers['PATCH /dms/channels/d2/e2ee'] = () => [403, 'no'];
    await openTalk('d2');
    await press('open-details');
    fireEvent(await screen.findByTestId('encryption'), 'valueChange', true);
    await press('confirm-yes');
    await waitFor(() => expect(toasts()).toContain(text('e2ee:e2eeToggleFailed')));
    expect(channel()?.e2ee_enabled).toBe(false);
    server.answers['PATCH /dms/channels/d2/e2ee'] = dm('d2', berk, { e2ee_enabled: true });
    fireEvent(screen.getByTestId('encryption'), 'valueChange', true);
    await press('confirm-yes');
    await waitFor(() => expect(channel()?.e2ee_enabled).toBe(true));
  });

  it('warns when the other side has no keys', async () => {
    one({ e2ee_enabled: true });
    server.answers['GET /users/u2/devices'] = [];
    await openTalk('d2');
    expect(await screen.findByTestId('no-keys')).toBeTruthy();
  });

  it('sends only ciphertext, and warns of a changed key until the number is confirmed', async () => {
    one({ e2ee_enabled: true });
    devices('u2');
    await openTalk('d2');
    await type('composer', 'gizli söz');
    await press('send');
    await waitFor(() => expect(sent('POST', '/dms/d2/messages')).toHaveLength(1));
    const posted = body('POST', '/dms/d2/messages');
    expect(posted).toMatchObject({ encryption_version: 1 });
    expect(JSON.parse(posted.ciphertext)).toHaveLength(1);
    expect(server.calls.some((call) => call.body.includes('gizli'))).toBe(false);

    await act(async () =>
      useE2EEStore.getState().markPeerTrustAlert({
        userId: 'u2',
        deviceId: 'device-u2',
        kind: 'identity_changed',
        detectedAt: Date.now(),
      }),
    );
    expect(await screen.findByText(text('e2ee:trustAlertIdentityChanged'))).toBeTruthy();
    await press('verify');
    expect(await screen.findByTestId('safety-number')).toHaveTextContent(/^([0-9a-f]{4} ?){8}$/);
    await press('verify-device-u2');
    await waitFor(() => expect(screen.queryByTestId('verify-device-u2')).toBeNull());
    expect(screen.queryByTestId('trust-alert', { includeHiddenElements: true })).toBeNull();
  });

  it('sends notes to oneself only encrypted', async () => {
    conversations([dm('d1', user, { e2ee_enabled: true })]);
    devices();
    server.answers['GET /dms/d1/messages'] = history([]);
    await openTalk('d1');
    await type('composer', 'gizli söz');
    await press('send');
    await waitFor(() => expect(sent('POST', '/dms/d1/messages').length).toBeGreaterThan(0));
    expect(body('POST', '/dms/d1/messages')).toMatchObject({ encryption_version: 1 });
    expect(server.calls.some((call) => call.body.includes('gizli'))).toBe(false);
  });
});

describe('pins and search', () => {
  const around = {
    messages: [dmMessage('m0', 'd2', 'eski söz')],
    has_more: false,
    has_more_after: true,
  };

  it('shows a pinned message, goes to it and unpins', async () => {
    server.answers['GET /dms/d2/pinned'] = [dmMessage('m0', 'd2', 'eski söz', { is_pinned: true })];
    server.answers['GET /dms/d2/messages'] = (call: Call) => [
      200,
      call.path.includes('around=m0') ? around : history([dmMessage('m1', 'd2', 'merhaba')]),
    ];
    await openTalk('d2');
    await press('open-details');
    await press('open-pins');
    await screen.findByTestId('found-m0');
    server.answers['DELETE /dms/messages/m0/pin'] = () => [403, 'no'];
    await press('unpin-m0');
    await waitFor(() => expect(toasts()).toContain(text('common:somethingWentWrong')));
    await press('found-m0');
    await waitFor(() => expect(page()?.name).toBe('Dm'));
    expect(await screen.findByText('eski söz')).toBeTruthy();
    await press('open-details');
    await press('open-pins');
    delete server.answers['DELETE /dms/messages/m0/pin'];
    await press('unpin-m0');
    expect(await screen.findByText(text('chat:noPinnedMessages'))).toBeTruthy();
  });

  it('searches on the server, and says when that fails', async () => {
    let broken = true;
    server.answers['GET /dms/d2/search'] = () =>
      broken
        ? [500, 'down']
        : [200, { messages: [dmMessage('m0', 'd2', 'eski söz')], total_count: 1 }];
    await openTalk('d2');
    await press('open-search');
    await type('search', 'söz');
    await screen.findByTestId('retry');
    broken = false;
    await press('retry');
    expect(await screen.findByTestId('found-m0')).toBeTruthy();
    expect(sent('GET', '/dms/d2/search').at(-1)!.path).toContain('q=s%C3%B6z');
  });

  it('finds all it has read of an encrypted conversation, without telling the server', async () => {
    one({ e2ee_enabled: true });
    await openTalk('d2');
    await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
    const keep = (messageId: string, dmChannelId: string, senderUserId: string) =>
      cacheDecryptedMessage({
        messageId,
        channelId: '',
        dmChannelId,
        senderUserId,
        content: 'Deniz kenarı',
        timestamp: 1000,
      });
    await keep('old', 'd2', 'u2');
    await keep('mine', 'd2', 'u1');
    await keep('elsewhere', 'd9', 'u2');
    await press('open-search');
    await type('search', 'deniz');
    expect(await screen.findByTestId('found-old')).toBeTruthy();
    expect(within(screen.getByTestId('found-mine')).getByText('Ada')).toBeTruthy();
    expect(screen.queryByTestId('found-elsewhere')).toBeNull();
    await push('dm_message_delete', { id: 'old', dm_channel_id: 'd2' });
    await waitFor(() => expect(screen.queryByTestId('found-old')).toBeNull());
    await type('search', 'deni');
    expect(await screen.findByText(text('chat:searchResultCount', { count: 1 }))).toBeTruthy();
    expect(screen.queryByTestId('found-old')).toBeNull();
    expect(server.calls.some((call) => /deni/i.test(call.path + call.body))).toBe(false);
  });

  it('forgets the old words of an encrypted message after an edit it cannot read', async () => {
    one({ e2ee_enabled: true });
    await openTalk('d2');
    await waitFor(() => expect(useE2EEStore.getState().initStatus).toBe('ready'));
    const version = (ciphertext: string, more: object = {}) =>
      dmMessage('x1', 'd2', null, {
        encryption_version: 1,
        ciphertext,
        sender_device_id: 'device-u2',
        ...more,
      }) as unknown as DMMessage;
    await cacheDMMessage(version('[1]'), { content: 'Deniz kenarı' }, () => true);
    await press('open-search');
    await type('search', 'deniz');
    await screen.findByTestId('found-x1');
    await push('dm_message_update', version('[]', { edited_at: '2026-12-20T10:00:00Z' }));
    await waitFor(() => expect(screen.queryByTestId('found-x1')).toBeNull());
    expect(await getCachedDecryptedMessage('x1')).toBeNull();
  });
});
