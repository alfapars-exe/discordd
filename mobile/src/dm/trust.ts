import {
  useE2EEStore,
  type PeerTrustAlert,
  type PeerTrustAlertKind,
} from '../../../client/src/stores/e2eeStore';

/** What each warning about someone's keys says. */
export const TRUST_TEXT = {
  identity_changed: 'trustAlertIdentityChanged',
  new_device: 'trustAlertNewDevice',
  own_new_device: 'trustAlertOwnNewDevice',
} as const satisfies Record<PeerTrustAlertKind, string>;

/** The gravest warning about this person's devices: a changed key before a new device. */
export function useTrustAlert(userId: string | undefined): PeerTrustAlert | undefined {
  const alerts = useE2EEStore((s) => s.peerTrustAlerts);
  const theirs = Object.entries(alerts)
    .filter(([device]) => device.startsWith(`${userId}:`))
    .map(([, alert]) => alert);
  return theirs.find((alert) => alert.kind === 'identity_changed') ?? theirs[0];
}
