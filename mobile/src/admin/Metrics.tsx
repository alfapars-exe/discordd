import { useCallback, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  getLiveKitInstanceMetrics,
  getLiveKitMetricsHistory,
  getLiveKitMetricsTimeSeries,
} from '../../../client/src/api/admin';
import type { MetricsTimeSeriesPoint } from '../../../client/src/types';
import { formatDate, formatTime } from '../../../client/src/utils/dateFormat';
import { ListState } from '../inbox/ListState';
import { Button, Heading } from '../ui/controls';
import { Segments } from '../ui/inputs';
import { space, themed, useTheme } from '../ui/theme';
import { Chart } from './Chart';
import { Facts } from './Facts';
import { useFreshLoad } from './useAdmin';

type Period = '24h' | '7d' | '30d';

const scaled = (value: number, step: number, units: string[]) => {
  let left = value;
  let unit = 0;
  while (left >= step && unit < units.length - 1) {
    left /= step;
    unit++;
  }
  return `${left.toFixed(unit ? 1 : 0)} ${units[unit]}`;
};
const bytes = (value: number) => scaled(value, 1024, ['B', 'KB', 'MB', 'GB', 'TB']);
/** The server counts bytes a second, people read bits. */
const speed = (value: number) => scaled(value * 8, 1000, ['bps', 'Kbps', 'Mbps', 'Gbps']);
const percent = (value: number) => `${value.toFixed(1)}%`;

export function Metrics({ id }: { id: string }) {
  const [period, setPeriod] = useState<Period>('24h');
  const { t } = useTranslation('settings');
  return (
    <>
      <Now id={id} />
      <Heading>{t('platformMetricsHistory')}</Heading>
      <Segments
        value={period}
        choices={[
          { value: '24h', title: t('platformMetricsPeriod24h') },
          { value: '7d', title: t('platformMetricsPeriod7d') },
          { value: '30d', title: t('platformMetricsPeriod30d') },
        ]}
        onChange={setPeriod}
        testID="metrics-period"
      />
      <History key={`history-${period}`} id={id} period={period} />
      <Charts key={`charts-${period}`} id={id} period={period} />
    </>
  );
}

function Now({ id }: { id: string }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const load = useCallback(() => getLiveKitInstanceMetrics(id), [id]);
  const { data, loading, failed, reload } = useFreshLoad(load);

  return (
    <>
      <Heading>{t('platformMetrics')}</Heading>
      {data?.available ? (
        <Facts
          facts={[
            ...(data.hetzner_avail
              ? ([
                  [t('platformMetricsCPU'), percent(data.cpu_pct)],
                  [t('platformMetricsBwIn'), speed(data.bw_in_bps)],
                  [t('platformMetricsBwOut'), speed(data.bw_out_bps)],
                ] as [string, string][])
              : []),
            [t('platformMetricsRooms'), data.room_count],
            [t('platformMetricsParticipants'), data.participant_count],
            [
              t('platformMetricsTracks'),
              `${t('platformMetricsPublished')} ${data.track_publish_count} · ${t(
                'platformMetricsSubscribed',
              )} ${data.track_subscribe_count}`,
            ],
            [
              t('platformMetricsScreenShares'),
              `${t('platformMetricsStreamers')} ${data.screen_share_count} · ${t(
                'platformMetricsViewers',
              )} ${data.screen_share_viewers}`,
            ],
            [t('platformMetricsMemoryUsed'), bytes(data.memory_used)],
            [t('platformMetricsGoroutines'), data.goroutines],
            [t('platformMetricsBytesIn'), bytes(data.bytes_in)],
            [t('platformMetricsBytesOut'), bytes(data.bytes_out)],
            [t('platformMetricsPacketsIn'), data.packets_in],
            [t('platformMetricsPacketsOut'), data.packets_out],
            [t('platformMetricsNack'), data.nack_total],
          ]}
        />
      ) : (
        <ListState
          loading={loading}
          error={failed && t('platformMetricsLoadError')}
          empty={t('platformMetricsUnavailable')}
          onRetry={() => void reload()}
        />
      )}
      <View style={styles.refresh}>
        {data?.available && failed && (
          <Text accessibilityRole="alert" style={styles.error}>
            {t('platformMetricsLoadError')}
          </Text>
        )}
        {data?.available && (
          <Text style={styles.note}>
            {t('platformMetricsLastUpdated', { time: formatTime(data.fetched_at) })}
          </Text>
        )}
        <Button
          title={t('platformMetricsRefresh')}
          kind="plain"
          busy={loading}
          onPress={() => void reload()}
          testID="metrics-refresh"
        />
      </View>
    </>
  );
}

function History({ id, period }: { id: string; period: Period }) {
  const { t } = useTranslation('settings');
  const load = useCallback(() => getLiveKitMetricsHistory(id, period), [id, period]);
  const { data, loading, failed, reload } = useFreshLoad(load);
  if (!data?.sample_count) {
    return (
      <ListState
        loading={loading}
        error={failed && t('platformMetricsHistoryLoadError')}
        empty={t('platformMetricsHistoryNoData')}
        onRetry={() => void reload()}
      />
    );
  }
  return (
    <Facts
      facts={[
        [t('platformMetricsPeakParticipants'), data.peak_participants],
        [t('platformMetricsAvgParticipants'), data.avg_participants.toFixed(1)],
        [t('platformMetricsPeakRooms'), data.peak_rooms],
        [t('platformMetricsPeakCPU'), percent(data.peak_cpu_pct)],
        [t('platformMetricsAvgCPU'), percent(data.avg_cpu_pct)],
        [t('platformMetricsPeakMemory'), bytes(data.peak_memory_bytes)],
        [t('platformMetricsAvgBandwidthIn'), speed(data.avg_bandwidth_in_bps)],
        [t('platformMetricsAvgBandwidthOut'), speed(data.avg_bandwidth_out_bps)],
        [t('platformMetricsHistory'), t('platformMetricsSamples', { count: data.sample_count })],
      ]}
    />
  );
}

function Charts({ id, period }: { id: string; period: Period }) {
  const theme = useTheme();
  const { t } = useTranslation('settings');
  const load = useCallback(() => getLiveKitMetricsTimeSeries(id, period), [id, period]);
  const { data, loading, failed, reload } = useFreshLoad(load);
  if (!data?.length) {
    return (
      <ListState
        loading={loading}
        error={failed && t('platformMetricsHistoryLoadError')}
        empty={t('platformMetricsChartNoData')}
        onRetry={() => void reload()}
      />
    );
  }
  const moment = ({ ts }: MetricsTimeSeriesPoint) => {
    const time = formatTime(ts, { hour: '2-digit', minute: '2-digit' });
    return period === '24h'
      ? time
      : `${formatDate(ts, { month: '2-digit', day: '2-digit' })} ${time}`;
  };
  const line = (
    name: string,
    of: (point: MetricsTimeSeriesPoint) => number,
    color = theme.primary,
  ) => ({ name, color, values: data.map(of) });
  const times = { from: moment(data[0]!), to: moment(data.at(-1)!) };

  return (
    <>
      <Chart
        {...times}
        title={t('platformMetricsChartVoiceActivity')}
        format={String}
        lines={[
          line(t('platformMetricsParticipants'), (point) => point.participants),
          line(t('platformMetricsScreenShares'), (point) => point.screen_shares, theme.warning),
        ]}
      />
      <Chart
        {...times}
        title={t('platformMetricsChartCPU')}
        format={percent}
        lines={[line(t('platformMetricsCPU'), (point) => point.cpu_pct)]}
      />
      <Chart
        {...times}
        title={t('platformMetricsChartBandwidth')}
        format={speed}
        lines={[
          line(t('platformMetricsBwIn'), (point) => point.bw_in),
          line(t('platformMetricsBwOut'), (point) => point.bw_out, theme.warning),
        ]}
      />
      <Chart
        {...times}
        title={t('platformMetricsChartMemory')}
        format={bytes}
        lines={[line(t('platformMetricsMemoryUsed'), (point) => point.memory_bytes)]}
      />
    </>
  );
}

const useStyles = themed((theme) => ({
  refresh: { padding: space[4], gap: space[2] },
  note: { color: theme.muted },
  error: { color: theme.danger },
}));
