import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useAuditStore } from '../../../client/src/stores/auditStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { push, sent, server } from '../../test/app';
import { be, body, boss, everyone, text, visit } from './testing';
import { fromFields, toFields } from './eventTime';

const event = (more: object = {}) => ({
  id: 'e1',
  server_id: 's1',
  creator_id: 'u1',
  name: 'Oyun gecesi',
  description: '',
  starts_at: '2099-05-01T18:00:00Z',
  ends_at: null,
  channel_id: null,
  status: 'scheduled',
  version: 1,
  interested: false,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  ...more,
});

test('takes only dates and times that exist', () => {
  expect(fromFields('2026-02-31', '10:00')).toBeNull();
  expect(fromFields('2026-02-28', '24:00')).toBeNull();
  expect(fromFields('28.02.2026', '10:00')).toBeNull();
  const at = fromFields('2026-02-28', '9:05');
  expect(toFields(at)).toEqual({ date: '2026-02-28', time: '09:05' });
});

test('marks interest, and says so when that fails', async () => {
  be(0);
  server.answers['GET /servers/s1/events'] = { events: [event()] };
  server.answers['PUT /servers/s1/events/e1/rsvp'] = () => [500, 'busy'];
  await visit('ServerEvents', { serverId: 's1' });
  const button = await screen.findByTestId('interest-e1');
  expect(screen.queryByTestId('new-event')).toBeNull();
  expect(screen.queryByTestId('edit-event-e1')).toBeNull();
  await fireEvent.press(button);
  expect(
    await screen.findByText(text('servers:eventRequestFailed', { reason: 'busy' })),
  ).toBeTruthy();
  server.answers['PUT /servers/s1/events/e1/rsvp'] = { interested: true };
  await fireEvent.press(screen.getByTestId('interest-e1'));
  await waitFor(() =>
    expect(screen.getByTestId('interest-e1')).toHaveTextContent(text('servers:eventInterested')),
  );
  expect(body(sent('PUT', '/servers/s1/events/e1/rsvp')[1])).toMatchObject({ interested: true });
});

test('creates an event', async () => {
  be(Permissions.ManageEvents);
  server.answers['GET /servers/s1/events'] = { events: [] };
  server.answers['POST /servers/s1/events'] = event();
  await visit('ServerEvents', { serverId: 's1' });
  await fireEvent.press(await screen.findByTestId('new-event'));
  await fireEvent.changeText(await screen.findByTestId('event-name'), 'Oyun gecesi');
  await fireEvent.changeText(screen.getByTestId('start-date'), '2099-02-30');
  await fireEvent.changeText(screen.getByTestId('start-time'), '18:00');
  await fireEvent.press(screen.getByTestId('save-event'));
  expect(await screen.findByText(text('phone:servers.noSuchTime'))).toBeTruthy();
  expect(sent('POST', '/servers/s1/events')).toHaveLength(0);
  await fireEvent.changeText(screen.getByTestId('start-date'), '2099-05-01');
  server.answers['GET /servers/s1/events'] = { events: [event()] };
  await fireEvent.press(screen.getByTestId('save-event'));
  expect(await screen.findByTestId('event-e1')).toBeTruthy();
  expect(body(sent('POST', '/servers/s1/events')[0])).toMatchObject({
    name: 'Oyun gecesi',
    starts_at: fromFields('2099-05-01', '18:00'),
  });
});

test('keeps the draft when someone else changed the event', async () => {
  be(Permissions.ManageEvents);
  server.answers['GET /servers/s1/events/e1'] = event();
  let version = 2;
  server.answers['PATCH /servers/s1/events/e1'] = (call: { body: string }) =>
    JSON.parse(call.body).expected_version === version
      ? [200, event({ version: 3 })]
      : [409, 'version conflict'];
  await visit('EventForm', { serverId: 's1', eventId: 'e1' });
  await fireEvent.changeText(await screen.findByTestId('event-name'), 'Film gecesi');
  server.answers['GET /servers/s1/events/e1'] = event({ name: 'Başka ad', version });
  await fireEvent.press(screen.getByTestId('save-event'));
  expect(await screen.findByText(text('servers:eventVersionConflict'))).toBeTruthy();
  await fireEvent.press(screen.getByTestId('reload-event'));
  expect(await screen.findByText(/Başka ad/)).toBeTruthy();
  await fireEvent.press(screen.getByTestId('keep-draft'));
  expect(screen.getByTestId('event-name').props.value).toBe('Film gecesi');
  await fireEvent.press(screen.getByTestId('save-event'));
  await waitFor(() => expect(screen.queryByTestId('event-name')).toBeNull());
  expect(body(sent('PATCH', '/servers/s1/events/e1')[1])).toMatchObject({
    name: 'Film gecesi',
    expected_version: 2,
  });
});

test('cancels an event after a question', async () => {
  be(Permissions.ManageEvents);
  server.answers['GET /servers/s1/events'] = { events: [event()] };
  server.answers['POST /servers/s1/events/e1/cancel'] = event({ status: 'cancelled', version: 2 });
  await visit('ServerEvents', { serverId: 's1' });
  await fireEvent.press(await screen.findByTestId('cancel-event-e1'));
  server.answers['GET /servers/s1/events'] = {
    events: [event({ status: 'cancelled', version: 2 })],
  };
  await fireEvent.press(await screen.findByTestId('confirm-yes'));
  expect(await screen.findByText(text('servers:eventCancelled'))).toBeTruthy();
  expect(body(sent('POST', '/servers/s1/events/e1/cancel')[0])).toMatchObject({
    expected_version: 1,
  });
  expect(screen.queryByTestId('interest-e1')).toBeNull();
});

const entry = (id: string, at: string, name: string) => ({
  id,
  server_id: 's1',
  actor_user_id: 'u1',
  target_user_id: null,
  event_type: 'channel_create',
  metadata: JSON.stringify({ channel_name: name }),
  actor: { id: 'u1', username: 'ada', display_name: 'Ada', avatar_url: null },
  target: null,
  created_at: at,
});

test('the audit log loads older entries, shows new ones and closes when the right is taken', async () => {
  be(Permissions.KickMembers);
  const first = Array.from({ length: 200 }, (_, index) =>
    entry(`a${index}`, new Date(Date.UTC(2026, 5, 1) - index * 60000).toISOString(), `k${index}`),
  );
  server.answers['GET /servers/s1/audit'] = ({ path }: { path: string }) => [
    200,
    { entries: path.includes('before') ? [entry('old', '2020-01-01T00:00:00Z', 'ilk')] : first },
  ];
  await visit('AuditLog', { serverId: 's1', channelId: 'a1', name: 'audit' });
  const list = await screen.findByTestId('audit');
  await fireEvent(list, 'endReached', { distanceFromEnd: 0 });
  await waitFor(() => expect(sent('GET', '/servers/s1/audit')).toHaveLength(2));
  await waitFor(() => expect(screen.getByTestId('audit').props.data.at(-1).id).toBe('old'));
  await push('audit_event', entry('new', '2026-12-01T00:00:00Z', 'taze'));
  expect(await screen.findByText(/taze/)).toBeTruthy();

  await push('member_update', {
    id: 'u1',
    username: 'ada',
    roles: [everyone, boss],
    effective_permissions: 0,
  });
  expect(await screen.findByText(text('settings:noPermission'))).toBeTruthy();
  expect(screen.queryByText(/taze/)).toBeNull();
});

test('the audit log can be tried again after a failure', async () => {
  be(Permissions.BanMembers);
  // The shared store keeps the entries of an earlier session.
  useAuditStore.setState(useAuditStore.getInitialState());
  server.answers['GET /servers/s1/audit'] = () => [500, 'no'];
  await visit('AuditLog', { serverId: 's1', channelId: 'a1', name: 'audit' });
  const retry = await screen.findByTestId('retry');
  server.answers['GET /servers/s1/audit'] = { entries: [] };
  await fireEvent.press(retry);
  expect(await screen.findByText(text('audit:empty'))).toBeTruthy();
});
