import { useEffect, useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Track } from 'livekit-client';
import { useChannelPermissions } from '../../../client/src/hooks/useChannelPermissions';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import type { VoiceState } from '../../../client/src/types';
import { Permissions } from '../../../client/src/utils/permissions';
import { useLoadedMembers, useMe } from '../people/access';
import { useVoicePeople } from '../servers/ChannelRow';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { Button } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { mayUse, useVoiceActions } from './actions';
import { Controls } from './Controls';
import { useLiveRoom } from './liveRoom';
import { NowPlaying } from './music';
import { ClipNotice } from './ClipNotice';
import { DeniedNotice, VoiceNotices } from './Notice';
import { PersonSheet } from './PersonSheet';
import type { VoiceRoutes } from './routes';
import { Tile } from './Tile';
import { FullScreen, Picture, useVideos, type Video } from './video';
import { useChannelName } from './VoiceBar';

const nobody: VoiceState[] = [];

/** One voice channel. Opening it joins it, as a tap on the channel does on the web. */
export function VoiceScreen() {
  const styles = useStyles();
  const { t } = useTranslation(['voice', 'phone']);
  const insets = useSafeAreaInsets();
  const navigation = useNavigation();
  const { params } = useRoute<RouteProp<VoiceRoutes, 'Voice'>>();
  const { channelId } = params;
  const active = useServerStore((s) => s.activeServerId);
  const serverId = params.serverId ?? active ?? '';
  const name = useChannelName(channelId) ?? params.name;
  useEffect(() => navigation.setOptions({ title: name }), [navigation, name]);

  const { joinVoice } = useVoiceActions();
  const pending = useVoiceStore((s) => s.pendingVoiceChannelId);
  const current = useVoiceStore((s) => s.currentVoiceChannelId);
  const here = (pending ?? current) === channelId;
  const room = useLiveRoom((s) => s.room);
  const connected = current === channelId && !pending && !!room;
  const [denied, setDenied] = useState<'microphone' | 'camera'>();

  useLoadedMembers(serverId);
  const known = !!useMe(serverId);
  const locked =
    !useChannelPermissions(channelId, serverId).hasChannelPerm(Permissions.ConnectVoice) && known;

  const join = async () => {
    setDenied(undefined);
    if (!(await mayUse('microphone'))) return setDenied('microphone');
    const { activeServerId, setActiveServer } = useServerStore.getState();
    // The shared code asks for a place in a channel of the active server.
    if (serverId && activeServerId !== serverId) setActiveServer(serverId);
    return joinVoice(channelId);
  };
  const first = useRef(here || locked ? undefined : join);
  useEffect(() => {
    const go = first.current;
    first.current = undefined;
    void go?.();
  }, []);

  const people = useVoicePeople(serverId)[channelId] ?? nobody;
  const me = useAuthStore((s) => s.user?.id);
  const speakers = useVoiceStore((s) => s.activeSpeakers);
  const quality = useVoiceStore((s) => s.connectionQuality);
  const viewers = useVoiceStore((s) => s.screenShareViewers);
  const quiet = useVoiceStore((s) => s.localMutedUsers);
  const watching = useVoiceStore((s) => s.watchingScreenShares);
  // Someone the server no longer lists here is not shown either.
  const videos = useVideos(connected ? room : null).filter((video) =>
    people.some((person) => person.user_id === video.userId),
  );
  const screens = videos.filter(
    ({ source, userId, local }) =>
      source === Track.Source.ScreenShare && !local && watching[userId],
  );
  const cameras = videos.filter(({ source }) => source === Track.Source.Camera);
  const [chosen, setChosen] = useState<string>();
  const [full, setFull] = useState<string>();
  const shown = videos.find(({ id }) => id === full);
  const person = chosen && people.find(({ user_id: id }) => id === chosen);

  const nameOf = (id: string) => {
    const found = people.find(({ user_id: other }) => other === id);
    return found?.display_name || found?.username || '';
  };
  const tile = (state: VoiceState) => {
    const id = state.user_id;
    const video: Video | undefined = cameras.find(({ userId }) => userId === id);
    const link = quality[id];
    return (
      <Tile
        name={state.display_name || state.username}
        url={state.avatar_url}
        speaking={!!speakers[id]}
        video={video}
        signs={[
          state.is_streaming && { icon: 'screen', label: t('liveBadge') },
          quiet[id] && { icon: 'speakerMuted', label: t('localMuted') },
          state.is_server_muted
            ? { icon: 'micMuted', label: t('serverMuted'), danger: true }
            : state.is_muted && { icon: 'micMuted', label: t('phone:servers.muted') },
          state.is_server_deafened
            ? { icon: 'headphonesMuted', label: t('serverDeafened'), danger: true }
            : state.is_deafened && {
                icon: 'headphonesMuted',
                label: t('phone:servers.deafened'),
              },
          (link === 'poor' || link === 'lost') && {
            icon: 'bell',
            label: t(link === 'poor' ? 'connectionQualityPoor' : 'connectionQualityLost'),
            danger: true,
          },
        ]}
        onPress={id === me ? undefined : () => setChosen(id)}
        onFull={video && (() => setFull(video.id))}
        testID={`person-${state.username}`}
      />
    );
  };

  return (
    <View style={styles.screen}>
      <ConnectionBanner />
      <FlatList
        data={people}
        numColumns={2}
        keyExtractor={(state) => state.user_id}
        renderItem={({ item }) => tile(item)}
        contentContainerStyle={styles.list}
        ListHeaderComponent={
          <>
            {here && <VoiceNotices />}
            {here && <ClipNotice />}
            {denied && <DeniedNotice device={denied} />}
            {connected && <NowPlaying serverId={serverId} channelId={channelId} />}
            {screens.map((video) => (
              <Tile
                key={video.id}
                wide
                name={nameOf(video.userId)}
                detail={t('viewerListTooltip', { count: viewers[video.userId]?.length ?? 1 })}
                video={video}
                onPress={() => setChosen(video.userId)}
                onFull={() => setFull(video.id)}
                testID={`screen-${video.userId}`}
              />
            ))}
          </>
        }
        ListEmptyComponent={<Text style={styles.empty}>{t('noOneInVoice')}</Text>}
        testID="voice-people"
      />
      <View style={{ paddingBottom: insets.bottom }}>
        {here ? (
          <>
            {!connected && <Text style={styles.empty}>{t('connectingToVoice')}</Text>}
            <Controls
              serverId={serverId}
              channelId={channelId}
              onDeniedCamera={() => setDenied('camera')}
            />
          </>
        ) : (
          <View style={styles.join}>
            {locked && <Text style={styles.empty}>{t('voiceChannelLocked')}</Text>}
            <Button
              title={t('joinVoice')}
              disabled={locked}
              onPress={() => void join()}
              testID="voice-join"
            />
          </View>
        )}
      </View>
      {person && (
        <PersonSheet serverId={serverId} person={person} onClose={() => setChosen(undefined)} />
      )}
      <FullScreen open={!!shown} onClose={() => setFull(undefined)}>
        {shown && <Picture video={shown} whole />}
      </FullScreen>
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  list: { padding: space[1], flexGrow: 1 },
  empty: { padding: space[3], color: theme.muted, fontSize: 15, textAlign: 'center' },
  join: { padding: space[4], gap: space[2] },
}));
