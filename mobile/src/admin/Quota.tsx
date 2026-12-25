import { useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getLiveKitQuota, updateLiveKitQuotaSettings } from '../../../client/src/api/admin';
import type {
  LiveKitInstanceQuotaView,
  UpdateLiveKitQuotaSettingsRequest,
} from '../../../client/src/types';
import { formatDate } from '../../../client/src/utils/adminFormat';
import { ListState } from '../inbox/ListState';
import { Field, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Page } from '../ui/Screen';
import { radius, space, themed, useTheme } from '../ui/theme';
import { Facts } from './Facts';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin } from './useAdmin';

function useMinutes() {
  const { t } = useTranslation('phone');
  return (all: number) => {
    const hours = Math.floor(Math.max(all, 0) / 60);
    const minutes = Math.max(all, 0) % 60;
    if (!hours) return t('admin.minutes', { count: minutes });
    return minutes
      ? t('admin.hoursMinutes', { hours, minutes })
      : t('admin.hours', { count: hours });
  };
}

export function Quota({ id }: AdminProps) {
  const { t } = useTranslation(['settings', 'phone']);
  const { data, loading, failed, reload, change } = useFreshLoad(getLiveKitQuota);
  const open = useOpenAdmin();
  const minutes = useMinutes();
  const state = {
    loading,
    error: failed && t('phone:admin.quotaLoadFailed'),
    onRetry: () => void reload(),
  };

  if (id) {
    const quota = data?.find((one) => one.id === id);
    if (!quota) return <ListState {...state} empty={t('phone:admin.gone')} />;
    return (
      <OneQuota
        quota={quota}
        onChanged={(next) => change((all) => all.map((one) => (one.id === id ? next : one)))}
      />
    );
  }
  return (
    <FlatList
      data={data ?? []}
      keyExtractor={(one) => one.id}
      ListEmptyComponent={<ListState {...state} empty={t('platformNoInstances')} />}
      onRefresh={() => void reload()}
      refreshing={loading && !!data?.length}
      renderItem={({ item }) => (
        <Row
          title={item.url}
          detail={
            item.is_platform_managed
              ? `${minutes(item.used_minutes)} / ${minutes(item.monthly_quota_minutes)}`
              : t('phone:admin.selfHosted')
          }
          end={<Icon name="forward" />}
          onPress={() => open('platform-quota', item.id)}
          testID={`quota-${item.id}`}
        />
      )}
    />
  );
}

type OneProps = {
  quota: LiveKitInstanceQuotaView;
  onChanged: (next: LiveKitInstanceQuotaView) => void;
};

function OneQuota({ quota, onChanged }: OneProps) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['settings', 'phone']);
  const minutes = useMinutes();
  const { busy, run } = useChange();
  const cloud = quota.is_platform_managed;
  const { remaining_minutes: left, switch_threshold_minutes: threshold } = quota;
  const color =
    left <= threshold ? theme.danger : left <= threshold * 3 ? theme.warning : theme.good;
  const used = quota.monthly_quota_minutes ? quota.used_minutes / quota.monthly_quota_minutes : 0;

  const save = async (settings: UpdateLiveKitQuotaSettingsRequest) => {
    const answer = await run(() => updateLiveKitQuotaSettings(quota.id, settings));
    if (answer?.data) onChanged(answer.data);
    return !!answer;
  };

  return (
    <Page>
      <Facts
        facts={[
          [t('platformInstanceUrl'), quota.url],
          [
            t('phone:admin.instanceType'),
            t(cloud ? 'phone:admin.cloud' : 'phone:admin.selfHosted'),
          ],
          [t('platformServerCreated'), formatDate(quota.created_at)],
          [t('platformInstanceServerCount'), quota.server_count],
          ...(cloud
            ? ([
                [
                  t('phone:admin.quotaUsed'),
                  `${minutes(quota.used_minutes)} / ${minutes(quota.monthly_quota_minutes)}`,
                ],
                [t('phone:admin.quotaRemaining'), minutes(left)],
                [
                  t('phone:admin.quotaReset'),
                  t('phone:admin.days', { count: quota.days_until_reset }),
                ],
              ] as [string, string][])
            : []),
        ]}
      />
      {cloud ? (
        <>
          <View style={styles.bar}>
            <View
              style={[
                styles.filled,
                { width: `${Math.min(Math.max(used, 0), 1) * 100}%`, backgroundColor: color },
              ]}
            />
          </View>
          <View style={styles.form}>
            <NumberField
              label={t('phone:admin.priority')}
              value={quota.priority}
              busy={busy}
              onSave={(priority) => save({ priority })}
              testID="quota-priority"
            />
            <NumberField
              label={t('phone:admin.monthlyMinutes')}
              value={quota.monthly_quota_minutes}
              busy={busy}
              onSave={(monthly_quota_minutes) => save({ monthly_quota_minutes })}
              testID="quota-monthly"
            />
            <NumberField
              label={t('phone:admin.resetDay')}
              value={quota.quota_reset_day}
              min={1}
              max={28}
              busy={busy}
              onSave={(quota_reset_day) => save({ quota_reset_day })}
              testID="quota-reset-day"
            />
            <NumberField
              label={t('phone:admin.threshold')}
              value={threshold}
              busy={busy}
              onSave={(switch_threshold_minutes) => save({ switch_threshold_minutes })}
              testID="quota-threshold"
            />
          </View>
          <SwitchRow
            title={t('phone:admin.autoSwitch')}
            value={quota.auto_switch_enabled}
            disabled={busy}
            onChange={(auto_switch_enabled) => void save({ auto_switch_enabled })}
            testID="quota-auto-switch"
          />
        </>
      ) : (
        <Text style={styles.note}>{t('phone:admin.selfHostedHint')}</Text>
      )}
    </Page>
  );
}

type NumberProps = {
  label: string;
  value: number;
  min?: number;
  max?: number;
  busy: boolean;
  onSave: (value: number) => Promise<boolean>;
  testID: string;
};

/** Saved when the person leaves the field; goes back to the old number if refused. */
function NumberField({ label, value, min = 0, max = Infinity, busy, onSave, testID }: NumberProps) {
  const { t } = useTranslation('phone');
  const [text, setText] = useState(String(value));
  const next = /^\d+$/.test(text.trim()) ? Number(text) : NaN;
  const right = next >= min && next <= max;
  const save = async () => {
    if (!right || next === value) return;
    if (!(await onSave(next))) setText(String(value));
  };
  return (
    <Field
      label={label}
      keyboardType="number-pad"
      value={text}
      editable={!busy}
      error={right ? undefined : t('admin.numberWrong')}
      onChangeText={setText}
      onEndEditing={() => void save()}
      testID={testID}
    />
  );
}

const useStyles = themed((theme) => ({
  bar: {
    height: 10,
    marginHorizontal: space[4],
    overflow: 'hidden',
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  filled: { height: 10 },
  form: { padding: space[4], gap: space[3] },
  note: { padding: space[4], color: theme.muted },
}));
