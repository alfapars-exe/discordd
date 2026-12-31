import { useCallback, useEffect } from 'react';
import { Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import * as keyStorage from '../../../client/src/crypto/keyStorage';
import { computeSafetyNumber } from '../../../client/src/crypto/safetyNumber';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { Button } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { Page } from '../ui/Screen';
import { radius, space, themed } from '../ui/theme';
import { useLoad } from '../ui/useLoad';
import { toastError } from './dms';
import { TRUST_TEXT } from './trust';

/**
 * The numbers to compare with someone over another way of talking. They come from the
 * keys this phone already trusts, never from ones just fetched: a server that swapped
 * the keys would otherwise show a number that fits its own.
 */
export function SafetyNumberScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'SafetyNumber'>) {
  const styles = useStyles();
  const { t } = useTranslation(['e2ee', 'common']);
  const { userId } = route.params;
  const { peerTrustAlerts, clearPeerTrustAlert } = useE2EEStore();
  const { busy, run } = useBusy();
  const { data, loading, failed, reload, change } = useLoad(
    useCallback(async () => {
      const [mine, trusted] = await Promise.all([
        keyStorage.getIdentityKeyPair(),
        keyStorage.getAllTrustedIdentities(),
      ]);
      return {
        success: true,
        data: { mine, devices: trusted.filter((device) => device.userId === userId) },
      };
    }, [userId]),
  );
  const title = t('trustPanelTitle');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  const alertOf = (deviceId: string) => peerTrustAlerts[`${userId}:${deviceId}`];
  const devices = [...(data?.devices ?? [])].sort(
    (a, b) =>
      Number(!!alertOf(b.deviceId)) - Number(!!alertOf(a.deviceId)) || b.firstSeen - a.firstSeen,
  );
  const verify = async (deviceId: string) => {
    const saved = await keyStorage
      .setTrustedIdentityVerified(userId, deviceId, true)
      .catch(() => false);
    if (!saved) return toastError();
    clearPeerTrustAlert(userId, deviceId);
    change((now) => ({
      ...now,
      devices: now.devices.map((device) =>
        device.deviceId === deviceId ? { ...device, verified: true } : device,
      ),
    }));
    useToastStore.getState().addToast('success', t('markVerifiedDone'));
  };

  return (
    <Page>
      <Text style={styles.text}>{t('trustPanelDescription')}</Text>
      {devices.length === 0 && (
        <ListState
          loading={loading}
          error={failed && t('common:somethingWentWrong')}
          empty={t('trustPanelEmpty')}
          onRetry={() => void reload()}
        />
      )}
      {devices.map((device) => {
        const alert = alertOf(device.deviceId);
        return (
          <View key={device.deviceId} style={styles.device} testID={`device-${device.deviceId}`}>
            {alert && <Text style={styles.warning}>{t(TRUST_TEXT[alert.kind])}</Text>}
            <Text style={styles.name}>
              {device.deviceId.slice(0, 8)} · {t(device.verified ? 'verified' : 'unverified')}
            </Text>
            {data?.mine && (
              <Text selectable style={styles.number} testID="safety-number">
                {computeSafetyNumber(data.mine.publicKey, device.identityKey)}
              </Text>
            )}
            {!device.verified && (
              <Button
                title={t('markVerified')}
                busy={busy}
                onPress={() => void run(() => verify(device.deviceId))}
                testID={`verify-${device.deviceId}`}
              />
            )}
          </View>
        );
      })}
      <Text style={styles.text}>{t('trustPanelHint')}</Text>
    </Page>
  );
}

const useStyles = themed((theme) => ({
  text: { padding: space[4], color: theme.muted, fontSize: 14 },
  device: {
    marginHorizontal: space[4],
    marginBottom: space[3],
    padding: space[4],
    gap: space[3],
    borderRadius: radius.field,
    backgroundColor: theme.raised,
  },
  warning: { color: theme.warning, fontSize: 14 },
  name: { color: theme.title, fontSize: 16, fontWeight: '700' },
  number: { color: theme.text, fontSize: 18, lineHeight: 28, fontVariant: ['tabular-nums'] },
}));
