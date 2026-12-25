import { Image, Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { pauseMusic, resumeMusic } from '../../../../client/src/api/music';
import { useChannelStore } from '../../../../client/src/stores/channelStore';
import { useServerStore } from '../../../../client/src/stores/serverStore';
import { useUIStore } from '../../../../client/src/stores/uiStore';
import type { MusicBotChannelState } from '../../../../client/src/types/music';
import { Icon } from '../../ui/Icon';
import { radius, space, target, themed } from '../../ui/theme';
import { GlyphButton } from './glyphs';
import { latestMusic, playingKey, useElapsed, useMusic } from './useMusic';

type Props = { serverId: string; channelId: string };

/** One strip with the track of the voice channel; nothing when nothing plays. */
export function NowPlaying({ serverId, channelId }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('music');
  const { state, busy, change } = useMusic(serverId, channelId);
  const track = state?.current_track;
  if (!state?.is_active || !track) return null;

  const paused = state.is_paused;
  const toggle = () => {
    const now = latestMusic(channelId);
    if (playingKey(now) !== playingKey(state) || now?.is_paused !== paused) return;
    void change<unknown>(paused ? resumeMusic : pauseMusic);
  };
  const open = () => {
    const server = useServerStore.getState().servers.find(({ id }) => id === serverId);
    if (!server) return;
    const channel = useChannelStore
      .getState()
      .categoriesByServer[serverId]?.flatMap((group) => group.channels)
      .find(({ id }) => id === channelId);
    useUIStore.getState().openTab(channelId, 'voice', channel?.name ?? track.title, {
      serverId,
      serverName: server.name,
      serverIconUrl: server.icon_url,
    });
  };

  const status = t(paused ? 'paused' : state.started_at ? 'nowPlaying' : 'buffering');
  return (
    <View style={styles.strip} testID="now-playing">
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={[status, track.title, track.artist].filter(Boolean).join(', ')}
        onPress={open}
        style={styles.track}
        testID="now-playing-open"
      >
        {track.thumbnail ? (
          <Image source={{ uri: track.thumbnail }} style={styles.picture} />
        ) : (
          <Icon name="music" />
        )}
        <View style={styles.grow}>
          <Text numberOfLines={1} style={styles.title}>
            {track.title}
          </Text>
          <Text numberOfLines={1} style={styles.status}>
            {status}
          </Text>
          <Progress state={state} />
        </View>
      </Pressable>
      <GlyphButton
        glyph={paused ? 'play' : 'pause'}
        label={t(paused ? 'resume' : 'pause')}
        disabled={busy}
        onPress={toggle}
        testID="now-playing-toggle"
      />
    </View>
  );
}

function Progress({ state }: { state: MusicBotChannelState }) {
  const styles = useStyles();
  const elapsed = useElapsed(state);
  const total = state.current_track?.duration_seconds || 0;
  if (!total) return null;
  return (
    <View style={styles.line}>
      <View style={[styles.done, { width: `${(elapsed / total) * 100}%` }]} />
    </View>
  );
}

const useStyles = themed((theme) => ({
  strip: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    paddingHorizontal: space[3],
    backgroundColor: theme.raised,
  },
  track: {
    flex: 1,
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
  },
  picture: { width: 36, height: 36, borderRadius: radius.control, backgroundColor: theme.field },
  grow: { flex: 1 },
  title: { color: theme.title, fontSize: 14, fontWeight: '700' },
  status: { color: theme.muted, fontSize: 12 },
  line: { height: 2, marginTop: 2, backgroundColor: theme.selected },
  done: { height: 2, backgroundColor: theme.primary },
}));
