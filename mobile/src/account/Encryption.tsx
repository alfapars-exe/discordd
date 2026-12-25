import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getIdentityKeyPair } from '../../../client/src/crypto/keyStorage';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { formatDateTime } from '../../../client/src/utils/dateFormat';
import { Button, Heading, Row } from '../ui/controls';
import { useTask } from './hooks';
import { Form, Note } from './parts';
import { RecoveryPassword } from './Recovery';

export function Encryption() {
  const { t } = useTranslation('e2ee');
  const ready = useE2EEStore((s) => s.initStatus === 'ready');
  return (
    <>
      <Form>
        <Note>{t('description')}</Note>
        <Note tone={ready ? 'good' : 'error'} testID="encryption-state">
          {ready ? t('encryptionActive') : t('encryptionNotSetup')}
        </Note>
        {!ready && <Note>{t('setupRequired')}</Note>}
      </Form>
      {ready && <Fingerprint />}
      {ready && <RecoveryPassword />}
      {ready && <Devices />}
    </>
  );
}

/** What the person at the other end can compare: the start of the key's SHA-256. */
async function fingerprint() {
  const identity = await getIdentityKeyPair();
  if (!identity) return;
  const hash = await crypto.subtle.digest('SHA-256', identity.publicKey as BufferSource);
  return [...new Uint8Array(hash).slice(0, 16)]
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('')
    .replace(/(.{4})(?=.)/g, '$1 ');
}

function Fingerprint() {
  const { t } = useTranslation(['e2ee', 'expressions']);
  const toast = useToastStore((s) => s.addToast);
  const [text, setText] = useState<string>();
  useEffect(() => {
    let shown = true;
    fingerprint().then(
      (value) => shown && setText(value),
      () => {}, // Without it the rest of the page still works.
    );
    return () => {
      shown = false;
    };
  }, []);
  if (!text) return null;
  return (
    <>
      <Heading>{t('keyFingerprint')}</Heading>
      <Form>
        <Note>{t('keyFingerprintDescription')}</Note>
        <Note testID="fingerprint">{text}</Note>
        <Button
          title={t('expressions:copy')}
          kind="plain"
          onPress={() => {
            navigator.clipboard.writeText(text).then(
              () => toast('success', t('fingerprintCopied')),
              () => toast('error', t('fingerprintCopyFailed')),
            );
          }}
          testID="copy-fingerprint"
        />
      </Form>
    </>
  );
}

function Devices() {
  const { t } = useTranslation('e2ee');
  const confirm = useConfirm();
  const toast = useToastStore((s) => s.addToast);
  const here = useE2EEStore((s) => s.localDeviceId);
  const devices = useE2EEStore((s) => s.devices);
  const status = useE2EEStore((s) => s.devicesStatus);
  const alerts = useE2EEStore((s) => s.peerTrustAlerts);
  const trust = useE2EEStore((s) => s.clearPeerTrustAlert);
  const [busy, run] = useTask();
  const load = () => void useE2EEStore.getState().fetchDevices();
  useEffect(load, []);

  type Device = (typeof devices)[number];
  const unknown = (device: Device) =>
    alerts[`${device.user_id}:${device.device_id}`]?.kind === 'own_new_device';
  const nameOf = (device: Device) => device.display_name ?? device.device_id.slice(0, 8);

  const remove = (device: Device) =>
    run(async () => {
      const sure = await confirm({
        title: t('removeDevice'),
        message: nameOf(device),
        confirmLabel: t('removeDevice'),
        danger: true,
      });
      if (!sure) return;
      const { removeDevice } = useE2EEStore.getState();
      await removeDevice(device.device_id).catch(() => {});
      // The store says nothing of a refusal; the device is then still there.
      if (useE2EEStore.getState().devices.some((one) => one.id === device.id)) {
        toast('error', t('removeDeviceError'));
        return;
      }
      trust(device.user_id, device.device_id);
      toast('success', t('removeDeviceSuccess'));
    });

  // The ones nobody has vouched for come first.
  const sorted = [...devices.filter(unknown), ...devices.filter((device) => !unknown(device))];
  return (
    <>
      <Heading>{t('devicesTitle')}</Heading>
      <Form>
        <Note>{t('devicesDescription')}</Note>
        {status === 'loading' && !devices.length && <Note>{t('settings:loading')}</Note>}
        {status === 'ready' && !devices.length && <Note>{t('noDevices')}</Note>}
        {status === 'error' && (
          <>
            <Note tone="error">{t('phone:account.devicesError')}</Note>
            <Button
              title={t('phone:people.retry')}
              kind="plain"
              onPress={load}
              testID="devices-retry"
            />
          </>
        )}
      </Form>
      {sorted.map((device) => {
        const { device_id: id } = device;
        return (
          <Form key={device.id}>
            <Row
              title={nameOf(device) + (id === here ? ` (${t('thisDevice')})` : '')}
              detail={t('lastSeen', { time: formatDateTime(device.last_seen_at) })}
              icon="phone"
              testID={`device-${id}`}
            />
            {unknown(device) && (
              <>
                <Note tone="error">{`${t('ownDeviceAlertBadge')} · ${t(
                  'ownDeviceAlertHint',
                )}`}</Note>
                <Button
                  title={t('ownDeviceAcknowledge')}
                  kind="plain"
                  onPress={() => trust(device.user_id, id)}
                  testID={`trust-${id}`}
                />
              </>
            )}
            {id !== here && (
              <Button
                title={t('removeDevice')}
                kind="danger"
                disabled={busy}
                onPress={() => void remove(device)}
                testID={`remove-${id}`}
              />
            )}
          </Form>
        );
      })}
    </>
  );
}
