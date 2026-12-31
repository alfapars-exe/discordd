import { useEffect } from 'react';
import { Modal, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { Avatar } from '../../ui/Avatar';
import { Button } from '../../ui/controls';
import { space, themed } from '../../ui/theme';
import { mayUse } from '../actions';
import { ring } from './ringing';

/** Someone is calling: over every page, until it is answered or they give up. */
export function IncomingCall() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const me = useAuthStore((s) => s.user?.id);
  const incoming = useP2PCallStore((s) => s.incomingCall);
  const acceptCall = useP2PCallStore((s) => s.acceptCall);
  const declineCall = useP2PCallStore((s) => s.declineCall);
  const call = incoming && incoming.caller_id !== me ? incoming : null;
  const id = call?.id;
  useEffect(() => (id ? ring() : undefined), [id]);
  if (!call) return null;
  const name = call.caller_display_name ?? call.caller_username;
  const accept = async () => {
    await mayUse('microphone');
    // They may have given up meanwhile.
    if (useP2PCallStore.getState().incomingCall?.id === call.id) acceptCall(call.id);
  };
  const decline = () => declineCall(call.id);
  return (
    <Modal visible animationType="fade" onRequestClose={decline}>
      <View accessibilityViewIsModal style={styles.screen} testID="incoming-call">
        <View style={styles.who}>
          <Avatar name={name} url={call.caller_avatar} size={120} />
          <Text accessibilityRole="header" style={styles.name}>
            {name}
          </Text>
          <Text style={styles.kind}>
            {t(call.call_type === 'video' ? 'incomingVideoCall' : 'incomingCall')}
          </Text>
        </View>
        <View style={styles.buttons}>
          <Button title={t('acceptCall')} onPress={() => void accept()} testID="incoming-accept" />
          <Button
            title={t('declineCall')}
            kind="danger"
            onPress={decline}
            testID="incoming-decline"
          />
        </View>
      </View>
    </Modal>
  );
}

const useStyles = themed((theme) => ({
  screen: {
    flex: 1,
    justifyContent: 'space-between',
    padding: space[4],
    paddingVertical: space[4] * 4,
    backgroundColor: theme.background,
  },
  who: { alignItems: 'center', gap: space[3] },
  name: { color: theme.title, fontSize: 26, fontWeight: '800', textAlign: 'center' },
  kind: { color: theme.muted, fontSize: 16 },
  buttons: { gap: space[3] },
}));
