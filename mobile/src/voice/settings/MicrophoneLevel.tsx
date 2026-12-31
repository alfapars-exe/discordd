import { useEffect, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useTrackVolume } from '@livekit/react-native';
import { RoomEvent, Track, type LocalAudioTrack, type Room } from 'livekit-client';
import { Note } from '../../preferences/parts';
import { radius, space, themed } from '../../ui/theme';
import { useGroupRoom } from '../group/liveGroup';
import { useLiveRoom } from '../liveRoom';

const changes = [RoomEvent.LocalTrackPublished, RoomEvent.LocalTrackUnpublished] as const;

const microphoneOf = (room: Room) =>
  room.localParticipant.getTrackPublication(Track.Source.Microphone)?.track as
    | LocalAudioTrack
    | undefined;

/** How loud the microphone of the running voice channel or group call is. */
export function MicrophoneLevel() {
  const { t } = useTranslation();
  const channel = useLiveRoom((s) => s.room);
  const group = useGroupRoom((s) => s.room);
  const room = channel ?? group;
  const [track, setTrack] = useState<LocalAudioTrack>();
  useEffect(() => {
    if (!room) return undefined;
    const look = () => setTrack(microphoneOf(room));
    look();
    changes.forEach((event) => room.on(event, look));
    return () => {
      changes.forEach((event) => room.off(event, look));
      setTrack(undefined);
    };
  }, [room]);
  if (!track) return <Note>{t('phone:voice.levelLater')}</Note>;
  return <Meter track={track} />;
}

function Meter({ track }: { track: LocalAudioTrack }) {
  const styles = useStyles();
  const { t } = useTranslation();
  const level = Math.round(Math.min(1, useTrackVolume(track)) * 100);
  return (
    <View
      accessible
      accessibilityRole="progressbar"
      accessibilityLabel={t('phone:voice.level')}
      accessibilityValue={{ min: 0, max: 100, now: level }}
      style={styles.track}
      testID="voice-level"
    >
      <View style={[styles.level, { width: `${level}%` }]} />
    </View>
  );
}

const useStyles = themed((theme) => ({
  track: {
    height: space[2],
    margin: space[3],
    borderRadius: radius.panel,
    backgroundColor: theme.border,
    overflow: 'hidden',
  },
  level: { height: '100%', backgroundColor: theme.good },
}));
