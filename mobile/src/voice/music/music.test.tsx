import { act, fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useUIStore } from '../../../../client/src/stores/uiStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { MUSIC_BOT_USER_ID } from '../../../../client/src/types/music';
import { voicePeerVolume } from '../../../../client/src/stores/voicePreferenceMaps';
import { body, text, visit } from '../../servers/testing';
import { push, sent, server, type Call } from '../../../test/app';

// The room is not part of this area: its page shows only the music here.
jest.mock('../routes', () => {
  const { View } = jest.requireActual('react-native');
  const { MusicPanel, NowPlaying } = jest.requireActual('.');
  const at = { serverId: 's1', channelId: 'v1' };
  const Room = () => (
    <View style={{ flex: 1 }}>
      <NowPlaying {...at} />
      <MusicPanel {...at} />
    </View>
  );
  return { voicePages: [{ name: 'Voice', component: Room }] };
});

const base = '/servers/s1/channels/v1/music';
const track = (id: string, more: object = {}) => ({
  queue_item_id: id,
  video_id: `video-${id}`,
  title: `Song ${id}`,
  artist: 'Band',
  duration_seconds: 200,
  url: `https://www.youtube.com/watch?v=${id}`,
  requested_by_user_id: 'u1',
  requested_by_name: 'ada',
  ...more,
});
type State = Record<string, unknown> & { revision: number; queue: ReturnType<typeof track>[] };
let music: State;
const nothing: State = {
  channel_id: 'v1',
  server_id: 's1',
  session_id: 'one',
  minimum_protocol: 2,
  revision: 3,
  is_active: false,
  is_paused: false,
  current_track: null,
  queue: [],
};
const playing = (more: object = {}): State => ({
  ...nothing,
  is_active: true,
  current_track: track('a'),
  queue: [track('b'), track('c'), track('d')],
  started_at: '2026-12-25T09:00:00Z',
  elapsed_seconds: 65,
  repeat_mode: 'off',
  ...more,
});

/** Answers a command as the server does: a new revision with the change in it. */
const accept =
  (change: object | ((body: Record<string, never>) => object) = {}, data: unknown = {}) =>
  (call: Call): [number, unknown] => {
    const wanted = typeof change === 'function' ? change(body(call)) : change;
    music = { ...music, ...wanted, revision: music.revision + 1 };
    return [200, data];
  };

async function join() {
  await visit('Voice', { serverId: 's1', channelId: 'v1', name: 'Oda' });
  await act(async () => {
    useVoiceStore.setState({ currentVoiceServerId: 's1', currentVoiceChannelId: 'v1' });
  });
}
async function enter(state: State) {
  music = state;
  Object.assign(server.answers, {
    [`GET ${base}/state`]: () => [200, music],
    [`POST ${base}/control-session`]: () => [200, music],
  });
  await join();
  await screen.findByTestId('music-query');
  await waitFor(() => expect(sent('GET', `${base}/state`).length).toBeGreaterThan(0));
}
const press = async (id: string) => fireEvent.press(await screen.findByTestId(id));
const ask = async (query: string) => {
  await fireEvent.changeText(screen.getByTestId('music-query'), query);
  await press('music-submit');
};
const off = (id: string) => screen.getByTestId(id).props.accessibilityState.disabled;

afterEach(() =>
  act(async () =>
    useVoiceStore.setState({ currentVoiceServerId: null, currentVoiceChannelId: null }),
  ),
);

test('searches for a song and adds it to the queue', async () => {
  await enter(nothing);
  expect(screen.queryByTestId('now-playing')).toBeNull();
  server.answers[`GET ${base}/search`] = { results: [track('x'), track('y')] };
  server.answers[`POST ${base}/play`] = accept(
    { is_active: true, current_track: track('x') },
    { added_tracks: [track('x')] },
  );
  await ask('my song');
  await press('music-add-video-x');
  expect(await screen.findByText(text('music:addedToQueue', { count: 1 }))).toBeTruthy();
  expect(sent('GET', `${base}/search`)[0]!.path).toContain('q=my%20song');
  expect(body(sent('POST', `${base}/play`)[0])).toMatchObject({
    url: track('x').url,
    session_id: 'one',
    expected_revision: 3,
  });
  expect((await screen.findByTestId('music-title')).props.children).toBe('Song x');
  expect(screen.queryByTestId('music-add-video-x')).toBeNull();
  expect(screen.getByTestId('music-add-video-y')).toBeTruthy();
  // What was found belongs to what was asked.
  await fireEvent.changeText(screen.getByTestId('music-query'), 'other');
  expect(screen.queryByTestId('music-add-video-y')).toBeNull();
});

test('plays a playlist link and says that some of it was left out', async () => {
  await enter(nothing);
  server.answers[`POST ${base}/play`] = accept(playing(), {
    added_tracks: [track('a'), track('b')],
    may_have_skipped_tracks: true,
  });
  const link = `https://www.youtube.com/playlist?list=${'x'.repeat(120)}`;
  await ask(link);
  expect(await screen.findByText(text('music:addedToQueue', { count: 2 }))).toBeTruthy();
  expect(screen.getByText(text('music:playlistItemsUnavailable'))).toBeTruthy();
  expect(body(sent('POST', `${base}/play`)[0]).url).toBe(link);
  expect(sent('GET', `${base}/search`)).toHaveLength(0);
  expect(screen.getByTestId('music-query').props.value).toBe('');
});

test('pauses, resumes, skips and stops', async () => {
  await enter(playing());
  server.answers[`POST ${base}/pause`] = accept({ is_paused: true });
  server.answers[`POST ${base}/resume`] = accept({ is_paused: false });
  server.answers[`POST ${base}/skip`] = accept({ current_track: track('b'), queue: [track('c')] });
  server.answers[`POST ${base}/stop`] = accept({ ...nothing });
  await press('music-toggle');
  await waitFor(() =>
    expect(screen.getByTestId('music-status').props.children).toBe(text('music:paused')),
  );
  expect(body(sent('POST', `${base}/pause`)[0]).expected_queue_item_id).toBe('a');
  await press('now-playing-toggle');
  await waitFor(() =>
    expect(screen.getByTestId('music-status').props.children).toBe(text('music:nowPlaying')),
  );
  await press('music-skip');
  await waitFor(() => expect(screen.getByTestId('music-title').props.children).toBe('Song b'));
  await press('music-stop');
  await waitFor(() => expect(screen.queryByTestId('now-playing')).toBeNull());
});

test('moves and removes tracks by their own ids', async () => {
  await enter(playing());
  server.answers[`PUT ${base}/queue`] = accept((sentBody) => ({
    queue: (sentBody.queue_item_ids as string[]).map((id) => track(id)),
  }));
  server.answers[`DELETE ${base}/queue/b`] = accept({ queue: [track('c'), track('d')] });
  await screen.findByTestId('queue-up-b');
  expect(off('queue-up-b')).toBe(true);
  expect(off('queue-down-d')).toBe(true);
  await press('queue-down-b');
  await waitFor(() => expect(screen.getByText('2. Song b')).toBeTruthy());
  expect(body(sent('PUT', `${base}/queue`)[0])).toMatchObject({
    queue_item_ids: ['c', 'b', 'd'],
    expected_revision: 3,
  });
  await waitFor(() => expect(off('queue-remove-b')).toBe(false));
  await press('queue-remove-b');
  await waitFor(() => expect(screen.queryByTestId('queue-remove-b')).toBeNull());
  expect(sent('DELETE', `${base}/queue/b`)[0]!.path).toContain('expected_revision=4');
});

test('seeks, shuffles and repeats', async () => {
  await enter(playing());
  server.answers[`POST ${base}/seek`] = accept({ elapsed_seconds: 66 });
  server.answers[`POST ${base}/shuffle`] = accept({
    queue: [track('d'), track('b'), track('c')],
  });
  server.answers[`PUT ${base}/repeat`] = accept((sentBody) => ({ repeat_mode: sentBody.mode }));
  const seek = await screen.findByTestId('music-seek');
  expect(seek.props.accessibilityValue).toMatchObject({ now: 65, max: 199, text: '1:05 / 3:20' });
  await fireEvent(seek, 'accessibilityAction', { nativeEvent: { actionName: 'increment' } });
  await waitFor(() => expect(sent('POST', `${base}/seek`)).toHaveLength(1));
  expect(body(sent('POST', `${base}/seek`)[0]).seconds).toBe(66);
  await waitFor(() => expect(off('music-shuffle')).toBe(false));
  await press('music-shuffle');
  expect(await screen.findByText('1. Song d')).toBeTruthy();
  for (const mode of ['one', 'all', 'off']) {
    await waitFor(() => expect(off('music-repeat')).toBe(false));
    await press('music-repeat');
    await waitFor(() =>
      expect(screen.getByTestId('music-repeat').props.accessibilityLabel).toBe(
        text(`music:repeat_${mode}`),
      ),
    );
  }
});

test('a live track has no position to choose, and one track no order', async () => {
  await enter(playing({ current_track: track('a', { duration_seconds: 0 }), queue: [] }));
  await screen.findByTestId('music-title');
  expect(screen.queryByTestId('music-seek')).toBeNull();
  expect(screen.getByText(new RegExp(text('music:seekUnavailable')))).toBeTruthy();
  expect(off('music-shuffle')).toBe(true);
});

test('keeps the volume of the bot for this person', async () => {
  await enter(playing());
  await fireEvent(await screen.findByTestId('music-volume'), 'accessibilityAction', {
    nativeEvent: { actionName: 'decrement' },
  });
  const id = `${MUSIC_BOT_USER_ID}:v1`;
  expect(voicePeerVolume(useVoiceStore.getState().userVolumes, id)).toBe(95);
  expect(screen.getByTestId('music-volume').props.accessibilityValue.text).toBe('95%');
});

test('goes on with the queue that a restart of the server paused', async () => {
  await enter({ ...nothing, is_paused: true, queue: [track('b'), track('c')] });
  server.answers[`POST ${base}/restore`] = accept(playing({ queue: [track('c')] }));
  expect(await screen.findByTestId('music-restored')).toBeTruthy();
  expect(screen.getByText(text('music:restoredDescription', { count: 2 }))).toBeTruthy();
  // Nothing plays until someone here wants it to.
  expect(sent('POST', `${base}/restore`)).toEqual([]);
  await press('music-restore');
  expect(await screen.findByTestId('now-playing')).toBeTruthy();
  expect(screen.queryByTestId('music-restored')).toBeNull();
});

test('follows the live events, and an old button does not touch the next track', async () => {
  await enter(playing());
  const button = await screen.findByTestId('music-skip');
  const pressed = button.props.onClick;
  const next = playing({ revision: 9, current_track: track('z') });
  await act(async () => {
    // The event is here, but the screen still shows the track before it.
    useVoiceStore.getState().setMusicBotState('v1', next as never);
    pressed({ nativeEvent: {}, persist() {}, stopPropagation() {} });
  });
  expect(sent('POST', `${base}/skip`)).toHaveLength(0);
  expect(screen.getByTestId('music-title').props.children).toBe('Song z');
  await push('music_bot_state', {
    channel_id: 'v1',
    state: playing({ revision: 10, current_track: track('y') }),
  });
  expect(screen.getByTestId('music-title').props.children).toBe('Song y');
  await push('music_bot_error', { channel_id: 'v1', track_title: 'Song z', reason: 'stalled' });
  const reason = text('music:reason_stalled');
  const said = text('music:playbackFailedWithReason', { title: 'Song z', reason });
  expect(screen.getByText(said)).toBeTruthy();
});

test('says so when the server refuses, and refreshes after a conflict', async () => {
  await enter(playing());
  server.answers[`POST ${base}/stop`] = () => [403, 'missing permission'];
  await press('music-stop');
  expect(await screen.findByText(text('errors:forbidden'))).toBeTruthy();
  expect(screen.getByTestId('music-title')).toBeTruthy();
  server.answers[`POST ${base}/shuffle`] = () => {
    music = { ...music, revision: 8, queue: [track('q')] };
    return [409, 'stale'];
  };
  await waitFor(() => expect(off('music-shuffle')).toBe(false));
  await press('music-shuffle');
  expect(await screen.findByText(text('music:conflictRefresh'))).toBeTruthy();
  expect(await screen.findByText('1. Song q')).toBeTruthy();
});

test('a command without an answer is sent again as it was', async () => {
  await enter(playing());
  server.answers[`POST ${base}/pause`] = () => {
    throw new TypeError('Network request failed');
  };
  await press('music-toggle');
  const again = await screen.findByTestId('music-retry-original');
  server.answers[`POST ${base}/pause`] = accept({ is_paused: true });
  await waitFor(() => expect(off('music-retry-original')).toBe(false));
  await fireEvent.press(again);
  await waitFor(() => expect(screen.queryByTestId('music-retry-original')).toBeNull());
  const [first, ...rest] = sent('POST', `${base}/pause`).map(({ body: one }) => one);
  expect(rest.at(-1)).toBe(first);
  expect(screen.getByTestId('music-status').props.children).toBe(text('music:paused'));
});

test('offers another try when the state does not load, and comes back by itself', async () => {
  server.answers[`GET ${base}/state`] = () => [500, 'down'];
  await join();
  await screen.findByTestId('music-retry');
  music = playing();
  server.answers[`GET ${base}/state`] = () => [200, music];
  await press('music-retry');
  expect(await screen.findByTestId('music-title')).toBeTruthy();
  expect(screen.queryByTestId('music-retry')).toBeNull();
  music = playing({ revision: 4, current_track: track('n') });
  await act(async () => void window.dispatchEvent(new Event('online')));
  await waitFor(() => expect(screen.getByTestId('music-title').props.children).toBe('Song n'));
});

test('without a voice channel there is nothing to control', async () => {
  await enter(playing());
  await act(async () => useVoiceStore.setState({ currentVoiceChannelId: 'other' }));
  expect(screen.getByText(text('music:notInVoice'))).toBeTruthy();
  expect(screen.queryByTestId('now-playing')).toBeNull();
});

test('the strip opens the voice room', async () => {
  await enter(playing());
  const openTab = jest.spyOn(useUIStore.getState(), 'openTab');
  await fireEvent.press(await screen.findByTestId('now-playing-open'));
  expect(openTab).toHaveBeenCalledWith(
    'v1',
    'voice',
    'Song a',
    expect.objectContaining({ serverId: 's1' }),
  );
  openTab.mockRestore();
});
