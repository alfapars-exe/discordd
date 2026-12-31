import { Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { MAX_RECONNECT_ATTEMPTS } from '../../../client/src/hooks/useWebSocket';
import { useSocket } from '../Session';
import { space, themed } from './theme';

/** Says that the live connection is down; nothing while it is up. */
export function ConnectionBanner() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const { connectionStatus: status, reconnectAttempt: attempt } = useSocket();
  if (status === 'connected') return null;
  const text =
    status === 'offline'
      ? t('connectionOffline')
      : status === 'disconnected'
      ? t('connectionFailed')
      : attempt > 0
      ? t('connectionRetrying', { attempt, max: MAX_RECONNECT_ATTEMPTS })
      : t('connectionConnecting');
  return (
    <Text accessibilityLiveRegion="polite" testID="connection" style={styles.banner}>
      {text}
    </Text>
  );
}

const useStyles = themed((theme) => ({
  banner: {
    padding: space[2],
    backgroundColor: theme.selected,
    color: theme.title,
    textAlign: 'center',
  },
}));
