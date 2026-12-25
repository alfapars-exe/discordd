import { FlatList, Image, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import * as music from '../../../../client/src/api/music';
import {
  VOICE_PEER_VOLUME_RANGE,
  voicePeerVolume,
} from '../../../../client/src/stores/voicePreferenceMaps';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import {
  MUSIC_BOT_USER_ID,
  type MusicBotChannelState,
  type MusicTrack,
} from '../../../../client/src/types/music';
import { Button, Heading, IconButton, Row } from '../../ui/controls';
import { Slider } from '../../ui/inputs';
import { radius, space, themed } from '../../ui/theme';
import { AddMusic, tellSkipped } from './AddMusic';
import { GlyphButton } from './glyphs';
import { clock, latestMusic, playingKey, useElapsed, useMusic } from './useMusic';

type Props = { serverId: string; channelId: string };
type Music = ReturnType<typeof useMusic>;

/** Everything about the music bot of the voice channel this person is in. */
export function MusicPanel({ serverId, channelId }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const bot = useMusic(serverId, channelId);
  const { state, busy, change } = bot;
  if (!bot.here) return <Text style={styles.note}>{t('notInVoice')}</Text>;

  const queue = state?.queue ?? [];
  const revision = state?.revision;
  const ids = queue.flatMap((track) => track.queue_item_id ?? []);
  const move = (from: number, to: number) => {
    const next = [...ids];
    next.splice(to, 0, ...next.splice(from, 1));
    void change((s, c) => music.reorderMusicQueue(s, c, next, revision!));
  };
  const item = ({ item: track, index }: { item: MusicTrack; index: number }) => {
    const id = track.queue_item_id;
    const place = { title: track.title, position: index + 1, count: queue.length };
    const movable = !busy && ids.length === queue.length;
    return (
      <Row
        title={`${index + 1}. ${track.title}`}
        detail={[track.duration_seconds > 0 && clock(track.duration_seconds), track.artist]
          .filter(Boolean)
          .join(' · ')}
        end={
          !!id &&
          revision !== undefined && (
            <>
              <IconButton
                icon="up"
                label={t('moveTrackUp', place)}
                disabled={!movable || index === 0}
                onPress={() => move(index, index - 1)}
                testID={`queue-up-${id}`}
              />
              <IconButton
                icon="down"
                label={t('moveTrackDown', place)}
                disabled={!movable || index === queue.length - 1}
                onPress={() => move(index, index + 1)}
                testID={`queue-down-${id}`}
              />
              <IconButton
                icon="close"
                label={t('removeTrack', place)}
                disabled={busy}
                onPress={() =>
                  void change((s, c) => music.removeMusicQueueItem(s, c, id, revision))
                }
                testID={`queue-remove-${id}`}
              />
            </>
          )
        }
        testID={`queue-${index}`}
      />
    );
  };

  return (
    <FlatList
      data={queue}
      keyExtractor={(track, index) => track.queue_item_id ?? `${track.video_id}-${index}`}
      keyboardShouldPersistTaps="handled"
      renderItem={item}
      ListHeaderComponent={
        <>
          <AddMusic serverId={serverId} channelId={channelId} bot={bot} />
          <Problems bot={bot} />
          {state?.is_active && state.current_track ? (
            <Playing state={state} track={state.current_track} bot={bot} />
          ) : (
            state?.is_paused && queue.length > 0 && <Restored state={state} bot={bot} />
          )}
          {queue.length > 0 && <Heading>{t('upNext', { count: queue.length })}</Heading>}
        </>
      }
      testID="music-panel"
    />
  );
}

function Problems({ bot }: { bot: Music }) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const again = async () => {
    const done = await bot.change(music.retryMusicMutation);
    if (done) tellSkipped(done.data);
  };
  return (
    <>
      {bot.unanswered && (
        <View accessibilityRole="alert" style={styles.box}>
          <Text style={styles.text}>{t('retryOriginalHint')}</Text>
          <Button
            title={t('retryOriginal')}
            busy={bot.busy}
            onPress={() => void again()}
            testID="music-retry-original"
          />
        </View>
      )}
      {bot.failed && (
        <View accessibilityRole="alert" style={styles.box}>
          <Text style={styles.text}>{t('stateError')}</Text>
          <Button
            title={t('retry')}
            kind="plain"
            onPress={() => void bot.refresh()}
            testID="music-retry"
          />
        </View>
      )}
    </>
  );
}

/** The server restarted: the bot waits for someone to go on with the queue. */
function Restored({ state, bot }: { state: MusicBotChannelState; bot: Music }) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const control = (action: typeof music.stopMusic) => {
    const now = latestMusic(state.channel_id);
    const same = now?.session_id === state.session_id && now?.revision === state.revision;
    if (same && !now?.is_active) void bot.change(action);
  };
  return (
    <View style={styles.box} testID="music-restored">
      <Text style={styles.title}>{t('restoredTitle')}</Text>
      <Text style={styles.text}>{t('restoredDescription', { count: state.queue.length })}</Text>
      <Button
        title={t('restorePlayback')}
        disabled={bot.busy}
        onPress={() => control(music.restoreMusicSession)}
        testID="music-restore"
      />
      <Button
        title={t('stop')}
        kind="danger"
        disabled={bot.busy}
        onPress={() => control(music.stopMusic)}
        testID="music-stop"
      />
    </View>
  );
}

const nextRepeat = { off: 'one', one: 'all', all: 'off' } as const;

function Playing({
  state,
  track,
  bot: { busy, change },
}: {
  state: MusicBotChannelState;
  track: MusicTrack;
  bot: Music;
}) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const paused = state.is_paused;
  const repeat = state.repeat_mode || 'off';
  const key = playingKey(state);
  /** Only if what plays is still what was on the screen. */
  const control = (action: Parameters<typeof change>[0]) => {
    const now = latestMusic(state.channel_id);
    if (playingKey(now) === key && now?.is_paused === paused) void change(action);
  };
  return (
    <>
      <View style={styles.now}>
        {!!track.thumbnail && <Image source={{ uri: track.thumbnail }} style={styles.picture} />}
        <View style={styles.grow}>
          <Text style={styles.text} testID="music-status">
            {t(paused ? 'paused' : state.started_at ? 'nowPlaying' : 'buffering')}
          </Text>
          <Text numberOfLines={2} style={styles.title} testID="music-title">
            {track.title}
          </Text>
          {!!track.artist && (
            <Text numberOfLines={1} style={styles.text}>
              {track.artist}
            </Text>
          )}
        </View>
      </View>
      {/* Another track must not inherit a finger that is still on the line. */}
      <Position
        key={key}
        state={state}
        busy={busy}
        onSeek={(to) => {
          if (playingKey(latestMusic(state.channel_id)) !== key) return;
          void change((s, c) => music.seekMusic(s, c, to));
        }}
      />
      <View style={styles.controls}>
        <GlyphButton
          glyph="shuffle"
          label={t('shuffle')}
          disabled={busy || state.queue.length < 2 || state.revision === undefined}
          onPress={() => void change((s, c) => music.shuffleMusicQueue(s, c, state.revision!))}
          testID="music-shuffle"
        />
        <GlyphButton
          glyph={paused ? 'play' : 'pause'}
          label={t(paused ? 'resume' : 'pause')}
          disabled={busy}
          onPress={() => control(paused ? music.resumeMusic : music.pauseMusic)}
          testID="music-toggle"
        />
        <GlyphButton
          glyph="skip"
          label={t('skip')}
          disabled={busy}
          onPress={() => control(music.skipMusic)}
          testID="music-skip"
        />
        <GlyphButton
          glyph={repeat === 'one' ? 'repeatOne' : 'repeat'}
          label={t(`repeat_${repeat}`)}
          selected={repeat !== 'off'}
          disabled={busy}
          onPress={() => void change((s, c) => music.setMusicRepeatMode(s, c, nextRepeat[repeat]))}
          testID="music-repeat"
        />
        <GlyphButton
          glyph="stop"
          label={t('stop')}
          danger
          disabled={busy}
          onPress={() => control(music.stopMusic)}
          testID="music-stop"
        />
      </View>
      <PersonalVolume channelId={state.channel_id} />
    </>
  );
}

function Position({
  state,
  busy,
  onSeek,
}: {
  state: MusicBotChannelState;
  busy: boolean;
  onSeek: (seconds: number) => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const elapsed = useElapsed(state);
  const total = state.current_track?.duration_seconds || 0;
  if (total < 2) {
    return <Text style={styles.note}>{`${clock(elapsed)} · ${t('seekUnavailable')}`}</Text>;
  }
  return (
    <Slider
      title={t('seek')}
      value={Math.min(elapsed, total - 1)}
      min={0}
      max={total - 1}
      show={(at) => `${clock(at)} / ${clock(total)}`}
      disabled={busy}
      onDone={onSeek}
      testID="music-seek"
    />
  );
}

/** How loud the bot is for this person alone. */
function PersonalVolume({ channelId }: { channelId: string }) {
  const { t } = useTranslation('music');
  const identity = `${MUSIC_BOT_USER_ID}:${channelId}`;
  const volume = useVoiceStore((s) => voicePeerVolume(s.userVolumes, identity));
  const set = (value: number) => useVoiceStore.getState().setUserVolume(identity, value);
  return (
    <Slider
      title={t('personalVolume')}
      value={volume}
      min={VOICE_PEER_VOLUME_RANGE[0]}
      max={VOICE_PEER_VOLUME_RANGE[1]}
      step={5}
      show={(value) => `${value}%`}
      onChange={set}
      onDone={set}
      testID="music-volume"
    />
  );
}

const useStyles = themed((theme) => ({
  note: { paddingHorizontal: space[4], paddingVertical: space[2], color: theme.muted },
  box: {
    margin: space[4],
    padding: space[4],
    gap: space[2],
    borderRadius: radius.panel,
    backgroundColor: theme.raised,
  },
  now: { flexDirection: 'row', gap: space[3], padding: space[4], alignItems: 'center' },
  picture: { width: 64, height: 64, borderRadius: radius.control, backgroundColor: theme.field },
  grow: { flex: 1 },
  title: { color: theme.title, fontSize: 16, fontWeight: '700' },
  text: { color: theme.muted, fontSize: 14 },
  controls: { flexDirection: 'row', justifyContent: 'space-evenly', padding: space[2] },
}));
