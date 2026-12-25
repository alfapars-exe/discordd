import { useEffect } from 'react';
import { View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { themed } from '../ui/theme';
import { MusicPanel } from './music';
import type { VoiceRoutes } from './routes';

/** The music of a voice channel. A page, because its queue scrolls by itself. */
export function MusicScreen() {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  const navigation = useNavigation();
  const { params } = useRoute<RouteProp<VoiceRoutes, 'Music'>>();
  useEffect(() => navigation.setOptions({ title: t('voice.music') }), [navigation, t]);
  return (
    <View style={styles.screen}>
      <MusicPanel serverId={params.serverId} channelId={params.channelId} />
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
}));
