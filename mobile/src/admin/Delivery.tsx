import { useTranslation } from 'react-i18next';
import { apiClient } from '../../../client/src/api/client';
import { ListState } from '../inbox/ListState';
import { Button } from '../ui/controls';
import { Page } from '../ui/Screen';
import { Facts } from './Facts';
import { useFreshLoad } from './useAdmin';

type DeliveryHealth = {
  pending: number;
  preparing: number;
  retrying: number;
  oldest_pending_seconds: number;
  max_attempts: number;
};

const load = () => apiClient<DeliveryHealth>('/admin/channel-delivery/health');

/** How far behind the server is with handing out channel messages. */
export function Delivery() {
  const { t } = useTranslation('phone');
  const { data, loading, failed, reload } = useFreshLoad(load);
  if (!data || failed) {
    return (
      <ListState
        loading={loading}
        error={failed && t('admin.deliveryFailed')}
        empty={t('admin.deliveryFailed')}
        onRetry={() => void reload()}
      />
    );
  }
  return (
    <Page>
      <Facts
        facts={[
          [t('admin.deliveryPending'), data.pending],
          [t('admin.deliveryPreparing'), data.preparing],
          [t('admin.deliveryRetrying'), data.retrying],
          [
            t('admin.deliveryOldest'),
            t('admin.seconds', { count: Math.round(data.oldest_pending_seconds) }),
          ],
          [t('admin.deliveryAttempts'), data.max_attempts],
        ]}
      />
      <Button
        title={t('settings:platformLogsRefresh')}
        kind="plain"
        busy={loading}
        onPress={() => void reload()}
        testID="delivery-refresh"
      />
    </Page>
  );
}
