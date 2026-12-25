import { useEffect, useState, type ReactNode } from 'react';
import { Modal, Pressable, StyleSheet, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  RoomEvent,
  Track,
  type Participant,
  type Room,
  type TrackPublication,
} from 'livekit-client';
import { VideoTrack } from '@livekit/react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { resolveUserId } from '../../../client/src/utils/constants';
import { IconButton } from '../ui/controls';
import { radius, themed } from '../ui/theme';

export type Video = {
  id: string;
  userId: string;
  local: boolean;
  participant: Participant;
  publication: TrackPublication;
  source: Track.Source;
};

const changes = [
  RoomEvent.TrackSubscribed,
  RoomEvent.TrackUnsubscribed,
  RoomEvent.TrackMuted,
  RoomEvent.TrackUnmuted,
  RoomEvent.TrackUnpublished,
  RoomEvent.LocalTrackPublished,
  RoomEvent.LocalTrackUnpublished,
  RoomEvent.ParticipantDisconnected,
] as const;

const videosOf = (room: Room): Video[] =>
  [room.localParticipant, ...room.remoteParticipants.values()].flatMap((participant) =>
    [...participant.trackPublications.values()]
      .filter((publication) => publication.kind === Track.Kind.Video)
      // A camera that is off may not leave its last picture behind.
      .filter((publication) => publication.track && !publication.isMuted)
      .map((publication) => ({
        id: publication.trackSid,
        userId: resolveUserId(participant.identity),
        local: participant === room.localParticipant,
        participant,
        publication,
        source: publication.source,
      })),
  );

/** The cameras and screens that can be shown now. */
export function useVideos(room: Room | null): Video[] {
  const [videos, setVideos] = useState<Video[]>([]);
  useEffect(() => {
    if (!room) return undefined;
    const look = () => setVideos(videosOf(room));
    look();
    changes.forEach((event) => room.on(event, look));
    return () => {
      changes.forEach((event) => room.off(event, look));
      setVideos([]);
    };
  }, [room]);
  return videos;
}

export function Picture({ video, whole }: { video: Video; whole?: boolean }) {
  const front =
    video.local &&
    video.source === Track.Source.Camera &&
    video.publication.track?.mediaStreamTrack.getSettings().facingMode !== 'environment';
  return (
    <VideoTrack
      trackRef={video}
      style={StyleSheet.absoluteFill as object}
      objectFit={whole || video.source === Track.Source.ScreenShare ? 'contain' : 'cover'}
      mirror={front}
    />
  );
}

/** One picture over everything; a tap anywhere, Back or the button closes it. */
type FullProps = { open: boolean; onClose: () => void; children: ReactNode };

export function FullScreen({ open, onClose, children }: FullProps) {
  const styles = useStyles();
  const { t } = useTranslation('voice');
  const insets = useSafeAreaInsets();
  return (
    <Modal
      visible={open}
      supportedOrientations={['portrait', 'landscape']}
      onRequestClose={onClose}
    >
      <Pressable accessible={false} onPress={onClose} style={styles.screen} testID="voice-full">
        {children}
        <View style={[styles.close, { top: insets.top }]}>
          <IconButton
            icon="close"
            color="#ffffff"
            label={t('exitFullscreen')}
            onPress={onClose}
            testID="voice-full-close"
          />
        </View>
      </Pressable>
    </Modal>
  );
}

const useStyles = themed(() => ({
  // Beside a picture there is always black.
  screen: { flex: 1, backgroundColor: '#000000' },
  close: {
    position: 'absolute',
    right: 0,
    backgroundColor: '#00000080',
    borderRadius: radius.panel,
  },
}));
