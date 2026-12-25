import { useTranslation } from 'react-i18next';
import { useP2PCallStore } from '../../../client/src/stores/p2pCallStore';
import { useDm } from '../dm/dms';
import { IconButton } from '../ui/controls';

/** Calls the other person of a direct conversation. Whether they may be called, the server says. */
export function CallButtons({ channelId }: { channelId: string }) {
  const { t } = useTranslation('common');
  const other = useDm(channelId)?.other_user.id;
  const busy = useP2PCallStore((s) => !!s.activeCall);
  if (!other) return null;
  const call = useP2PCallStore.getState().initiateCall;
  return (
    <>
      <IconButton
        icon="phone"
        label={t('voiceCall')}
        disabled={busy}
        onPress={() => call(other, 'voice')}
        testID="call-voice"
      />
      <IconButton
        icon="camera"
        label={t('videoCall')}
        disabled={busy}
        onPress={() => call(other, 'video')}
        testID="call-video"
      />
    </>
  );
}
