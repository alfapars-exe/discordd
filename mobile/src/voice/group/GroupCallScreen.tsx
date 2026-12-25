import { useEffect, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { RoomEvent, Track, type Participant, type Room } from 'livekit-client';
import { useGroupCallAudioControlStore } from '../../../../client/src/stores/groupCallAudioControlStore';
import { useGroupCallStore } from '../../../../client/src/stores/groupCallStore';
import { useGroupDMStore } from '../../../../client/src/stores/groupDMStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { resolveUserId } from '../../../../client/src/utils/constants';
import { memberName } from '../../people/names';
import { ConnectionBanner } from '../../ui/ConnectionBanner';
import { Sheet } from '../../ui/Sheet';
import { space, themed } from '../../ui/theme';
import { CallControls } from '../calls/CallControls';
import { PeerVolume } from '../calls/PeerVolume';
import { CaptureNotices, DeniedNotice, Notice } from '../Notice';
import type { VoiceRoutes } from '../routes';
import { Tile } from '../Tile';
import { FullScreen, Picture, useVideos } from '../video';
import { cameraOf } from '../useMediaControls';
import { useGroupRoom } from './liveGroup';

const changes = [
  RoomEvent.ParticipantConnected,
  RoomEvent.ParticipantDisconnected,
  RoomEvent.TrackPublished,
  RoomEvent.TrackUnpublished,
  RoomEvent.TrackSubscribed,
  RoomEvent.TrackUnsubscribed,
  RoomEvent.TrackMuted,
  RoomEvent.TrackUnmuted,
  RoomEvent.LocalTrackPublished,
  RoomEvent.LocalTrackUnpublished,
] as const;

type Person = { id: string; local: boolean; muted: boolean; sharesSound: boolean };

function peopleOf(room: Room): Person[] {
  const one = (person: Participant) => {
    const microphone = person.getTrackPublication(Track.Source.Microphone);
    return {
      id: resolveUserId(person.identity),
      local: person === room.localParticipant,
      muted: !microphone || microphone.isMuted,
      sharesSound: !!person.getTrackPublication(Track.Source.ScreenShareAudio),
    };
  };
  return [room.localParticipant, ...room.remoteParticipants.values()].map(one);
}

function useRoomPeople(room: Room | null) {
  const [people, setPeople] = useState<Person[]>([]);
  const [speakers, setSpeakers] = useState<string[]>([]);
  useEffect(() => {
    if (!room) return undefined;
    const look = () => setPeople(peopleOf(room));
    const listen = (loud: Participant[]) =>
      setSpeakers(loud.map(({ identity }) => resolveUserId(identity)));
    look();
    changes.forEach((event) => room.on(event, look));
    room.on(RoomEvent.ActiveSpeakersChanged, listen);
    return () => {
      changes.forEach((event) => room.off(event, look));
      room.off(RoomEvent.ActiveSpeakersChanged, listen);
      setPeople([]);
      setSpeakers([]);
    };
  }, [room]);
  return { people, speakers };
}

/** The call of a group conversation. */
export function GroupCallScreen() {
  const styles = useStyles();
  const { t } = useTranslation(['voice', 'common', 'e2ee', 'phone']);
  const insets = useSafeAreaInsets();
  const navigation = useNavigation();
  const { params } = useRoute<RouteProp<VoiceRoutes, 'GroupCall'>>();
  const { channelId } = params;
  const session = useGroupCallStore((s) => (s.session?.groupId === channelId ? s.session : null));
  const group = useGroupDMStore((s) => s.groups.find(({ id }) => id === channelId));
  const name = group?.name ?? params.name;
  useEffect(() => navigation.setOptions({ title: name }), [navigation, name]);

  const live = useGroupRoom();
  const { room } = live;
  const { people, speakers } = useRoomPeople(room);
  const videos = useVideos(room);
  const control = useGroupCallAudioControlStore((s) => s.control);
  const deafened = useVoiceStore((s) => s.isDeafened);
  const [chosen, setChosen] = useState<string>();
  const [full, setFull] = useState<string>();
  const [denied, setDenied] = useState(false);
  const shown = videos.find(({ id }) => id === full);
  const listener = people.find(({ id }) => id === chosen);

  const member = (id: string) => group?.members.find((one) => one.id === id);
  const nameOf = (id: string) => {
    const found = member(id);
    return found ? memberName(found) : '';
  };
  if (!session) {
    return (
      <View style={styles.screen}>
        <Text style={styles.text}>{t('common:callEnded')}</Text>
      </View>
    );
  }
  const { nonce, phase, credentials } = session;
  const { leave, retry } = useGroupCallStore.getState();
  return (
    <View style={styles.screen}>
      <ConnectionBanner />
      <FlatList
        data={people}
        numColumns={2}
        keyExtractor={({ id }) => id}
        contentContainerStyle={styles.list}
        testID="group-people"
        ListHeaderComponent={
          <>
            {live.unsafe && <Notice text={t('e2ee:voiceE2eeError')} />}
            {phase === 'error' && (
              <Notice
                text={t('common:somethingWentWrong')}
                actions={[
                  {
                    title: t('common:retry'),
                    onPress: () => void retry(nonce),
                    testID: 'group-retry',
                  },
                ]}
              />
            )}
            {control?.blocked && <Notice text={t('groupCaptureConflict')} />}
            {denied && <DeniedNotice device="camera" />}
            <CaptureNotices {...live} />
            {!room && !live.unsafe && phase !== 'error' && (
              <Text style={styles.text}>
                {t(credentials ? 'reconnectingToVoice' : 'connectingToVoice')}
              </Text>
            )}
            {videos
              .filter(({ source, local }) => source === Track.Source.ScreenShare && !local)
              .map((video) => (
                <Tile
                  key={video.id}
                  wide
                  name={nameOf(video.userId)}
                  detail={t('screenShare')}
                  video={video}
                  onFull={() => setFull(video.id)}
                  testID={`screen-${video.userId}`}
                />
              ))}
          </>
        }
        renderItem={({ item: { id, local, muted } }) => {
          const video = videos.find(
            (one) => one.userId === id && one.source === Track.Source.Camera,
          );
          return (
            <Tile
              name={nameOf(id)}
              url={member(id)?.avatar_url}
              speaking={speakers.includes(id)}
              signs={[muted && { icon: 'micMuted', label: t('phone:servers.muted') }]}
              video={video}
              onPress={local ? undefined : () => setChosen(id)}
              onFull={video && (() => setFull(video.id))}
              testID={`person-${member(id)?.username}`}
            />
          );
        }}
      />
      <View style={{ paddingBottom: insets.bottom }}>
        <CallControls
          muted={!!control?.manualMuted}
          silent={!!control?.manualMuted || deafened || !!control?.blocked || live.microphoneFailed}
          ready={!!room}
          microphoneBlocked={control?.blocked}
          onMute={() => control?.toggle()}
          camera={live.wantsCamera}
          cameraTrack={cameraOf(room)?.mediaStreamTrack}
          onCamera={() => {
            setDenied(false);
            live.setCamera(!live.wantsCamera);
          }}
          onDeniedCamera={() => setDenied(true)}
          sharing={live.sharing}
          onShare={() => live.setSharing(!live.sharing)}
          onEnd={() => leave(nonce)}
          endLabel={t('common:leaveCall')}
        />
      </View>
      <Sheet open={!!listener} onClose={() => setChosen(undefined)} title={nameOf(chosen ?? '')}>
        {listener && <PeerVolume id={listener.id} shares={listener.sharesSound} />}
      </Sheet>
      <FullScreen open={!!shown} onClose={() => setFull(undefined)}>
        {shown && <Picture video={shown} whole />}
      </FullScreen>
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  list: { padding: space[1], flexGrow: 1 },
  text: { padding: space[3], color: theme.muted, fontSize: 15, textAlign: 'center' },
}));
