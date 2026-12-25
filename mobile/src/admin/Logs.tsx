import { useCallback, useEffect, useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  clearAppLogs,
  getAppLogHealth,
  listAppLogs,
  type AppLogQuery,
} from '../../../client/src/api/admin';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import type { AppLog, AppLogHealth } from '../../../client/src/types';
import { formatDateTime } from '../../../client/src/utils/dateFormat';
import { normalizeLogTimestamp } from '../../../client/src/utils/logTimestamp';
import { DateField } from '../inbox/DateField';
import { ListState } from '../inbox/ListState';
import { useLoad } from '../inbox/useLoad';
import { Button, Field, Row } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';
import { Facts } from './Facts';
import { PAGE_SIZE, Pager } from './Pager';
import { useChange } from './useAdmin';

const LEVELS = {
  '': 'platformLogsAllLevels',
  error: 'platformLogsLevelError',
  warn: 'platformLogsLevelWarn',
  info: 'platformLogsLevelInfo',
};
const CATEGORIES = {
  '': 'platformLogsAllCategories',
  voice: 'platformLogsCategoryVoice',
  livekit: 'platformLogsCategoryLiveKit',
  video: 'platformLogsCategoryVideo',
  screen_share: 'platformLogsCategoryScreenShare',
  ws: 'platformLogsCategoryWs',
  auth: 'platformLogsCategoryAuth',
  general: 'platformLogsCategoryGeneral',
  feedback: 'platformLogsCategoryFeedback',
  client: 'platformLogsCategoryClient',
};
const DETAILS = ['request_id', 'event_code', 'component'] as const;
const DATES = ['from', 'to'] as const;
const moment = (time: string) => formatDateTime(normalizeLogTimestamp(time));

export function Logs() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { busy, run } = useChange();
  const [filters, setFilters] = useState<AppLogQuery>({});
  const [asked, setAsked] = useState<AppLogQuery>({ limit: PAGE_SIZE, offset: 0 });
  const [page, setPage] = useState(0);
  const [detailed, setDetailed] = useState(false);
  const [opened, setOpened] = useState<string>();
  const list = useRef<FlatList<AppLog>>(null);

  useEffect(() => {
    const timer = setTimeout(
      () => setAsked({ ...filters, limit: PAGE_SIZE, offset: page * PAGE_SIZE }),
      300,
    );
    return () => clearTimeout(timer);
  }, [filters, page]);

  const load = useCallback(() => listAppLogs(asked), [asked]);
  const { data, loading, failed, reload } = useLoad(load);
  const { data: health, reload: reloadHealth } = useLoad(getAppLogHealth);
  const refresh = () => void Promise.all([reload(), reloadHealth()]);
  const total = data?.total ?? 0;
  const logs = data?.logs ?? [];

  const filter = (change: AppLogQuery) => {
    setFilters((now) => ({ ...now, ...change }));
    setPage(0);
  };
  const turn = (next: number) => {
    setPage(next);
    list.current?.scrollToOffset({ offset: 0, animated: false });
  };
  const clear = async () => {
    const sure = await confirm({
      title: t('platformLogsClearAll'),
      message: t('platformLogsClearConfirm'),
      confirmLabel: t('platformLogsClearAll'),
      danger: true,
    });
    if (!sure) return;
    const done = await run(clearAppLogs, {
      done: t('platformLogsCleared'),
      failed: 'settings:platformLogsClearError',
    });
    if (!done) return;
    setPage(0);
    refresh();
  };
  const choices = (all: Record<string, string>) =>
    Object.entries(all).map(([value, title]) => ({ value, title: t(title) }));

  return (
    <>
      <FlatList
        ref={list}
        data={failed ? [] : logs}
        keyExtractor={(log) => log.id}
        keyboardShouldPersistTaps="handled"
        onRefresh={refresh}
        refreshing={loading && logs.length > 0}
        ListHeaderComponent={
          <>
            {health && <Health health={health} />}
            <View style={styles.form}>
              <Field
                label={t('platformLogsSearchPlaceholder')}
                value={filters.search ?? ''}
                autoCapitalize="none"
                onChangeText={(search) => filter({ search })}
                testID="logs-search"
              />
            </View>
            <SelectRow
              title={t('phone:admin.level')}
              value={filters.level ?? ''}
              choices={choices(LEVELS)}
              onChange={(level) => filter({ level })}
              testID="logs-level"
            />
            <SelectRow
              title={t('phone:admin.category')}
              value={filters.category ?? ''}
              choices={choices(CATEGORIES)}
              onChange={(category) => filter({ category })}
              testID="logs-category"
            />
            <View style={styles.form}>
              <Button
                title={t('phone:admin.moreFilters')}
                kind="plain"
                onPress={() => setDetailed(true)}
                testID="logs-more-filters"
              />
              <Button
                title={t('platformLogsRefresh')}
                kind="plain"
                onPress={refresh}
                testID="logs-refresh"
              />
              <Button
                title={t('platformLogsClearAll')}
                kind="danger"
                busy={busy}
                disabled={total === 0}
                onPress={() => void clear()}
                testID="logs-clear"
              />
            </View>
          </>
        }
        ListEmptyComponent={
          <ListState
            loading={loading}
            error={failed && t('platformLogsLoadError')}
            empty={t('platformLogsEmpty')}
            onRetry={refresh}
          />
        }
        ListFooterComponent={<Pager page={page} total={total} onChange={turn} />}
        renderItem={({ item }) => (
          <Log
            log={item}
            open={opened === item.id}
            onPress={() => setOpened(opened === item.id ? undefined : item.id)}
          />
        )}
      />
      <Sheet
        open={detailed}
        onClose={() => setDetailed(false)}
        title={t('phone:admin.moreFilters')}
      >
        <View style={styles.form}>
          {DETAILS.map((key) => (
            <Field
              key={key}
              label={t(`platformLogsFilter_${key}`)}
              value={filters[key] ?? ''}
              autoCapitalize="none"
              autoCorrect={false}
              onChangeText={(text) => filter({ [key]: text })}
              testID={`logs-${key}`}
            />
          ))}
          {DATES.map((key) => (
            <DateField
              key={key}
              label={t(`platformLogsFilter_${key}`)}
              start={filters[key] ? new Date(filters[key]) : null}
              onChange={(date) => filter({ [key]: date?.toISOString() })}
              testID={`logs-${key}`}
            />
          ))}
          <Button title={t('common:close')} kind="plain" onPress={() => setDetailed(false)} />
        </View>
      </Sheet>
    </>
  );
}

function Health({ health }: { health: AppLogHealth }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const lost =
    health.dropped_error + health.dropped_warn + health.dropped_info + health.failed_events;
  return (
    <View style={styles.form}>
      <Text style={styles.note}>
        {t('platformLogsHealth', {
          errors: health.error_queue,
          errorCapacity: health.error_capacity,
          normal: health.normal_queue,
          normalCapacity: health.normal_capacity,
          days: health.retention_days,
        })}
      </Text>
      <Text style={styles.note}>
        {t('platformLogsLastWrite', {
          time: health.last_success_at ? moment(health.last_success_at) : t('platformLogsNoWrite'),
        })}
      </Text>
      {lost > 0 && (
        <Text style={styles.lost}>
          {t('platformLogsLoss', {
            errors: health.dropped_error,
            warnings: health.dropped_warn,
            info: health.dropped_info,
            failed: health.failed_events,
            writes: health.write_failures,
          })}
        </Text>
      )}
    </View>
  );
}

function Log({ log, open, onPress }: { log: AppLog; open: boolean; onPress: () => void }) {
  const { t } = useTranslation('settings');
  const about = [
    t(LEVELS[log.level]),
    CATEGORIES[log.category] ? t(CATEGORIES[log.category]) : log.category,
    log.user_id && (log.display_name || log.username || log.user_id.slice(0, 8)),
    moment(log.created_at),
  ].filter(Boolean);
  const facts: [string, string][] = [
    [t('platformLogsFilter_event_code'), log.event_code ?? ''],
    [t('platformLogsFilter_component'), log.component ?? ''],
    [t('platformLogsFilter_request_id'), log.request_id ?? ''],
    ['user_id', log.user_id ?? ''],
    ...metadata(log.metadata),
  ];
  const shown = facts.filter(([, value]) => value);
  const notes = [
    (log.occurrence_count ?? 1) > 1 &&
      t('platformLogsOccurrences', { count: log.occurrence_count }),
    log.last_seen_at &&
      log.last_seen_at !== log.created_at &&
      t('platformLogsLastSeen', { time: moment(log.last_seen_at) }),
  ].filter(Boolean);
  return (
    <>
      <Row
        title={log.message}
        detail={[about.join(' · '), ...notes].join('\n')}
        danger={log.level === 'error'}
        onPress={shown.length ? onPress : undefined}
        testID={`log-${log.id}`}
      />
      {open && <Facts facts={shown} />}
    </>
  );
}

function metadata(raw: string): [string, string][] {
  try {
    return Object.entries(JSON.parse(raw) ?? {}).map(([key, value]) => [
      key,
      typeof value === 'string' ? value : JSON.stringify(value),
    ]);
  } catch {
    return [];
  }
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  note: { color: theme.muted },
  lost: { color: theme.danger },
}));
