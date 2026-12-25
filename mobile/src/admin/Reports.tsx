import { useCallback, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { updateReportStatus } from '../../../client/src/api/admin';
import { apiClient } from '../../../client/src/api/client';
import type { AdminReportListItem } from '../../../client/src/types';
import { formatDateTime } from '../../../client/src/utils/adminFormat';
import { ListState } from '../ui/ListState';
import { Button, Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { AdminList } from './AdminList';
import { Facts } from './Facts';
import { Files } from './Files';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin, useWriteTo } from './useAdmin';
import { BanOrDelete } from './UserActions';

const STATUS: Record<string, string> = {
  pending: 'platformReportStatusPending',
  reviewed: 'platformReportStatusReviewed',
  resolved: 'platformReportStatusResolved',
  dismissed: 'platformReportStatusDismissed',
};
const REASON: Record<string, string> = {
  spam: 'platformReportReasonSpam',
  harassment: 'platformReportReasonHarassment',
  inappropriate_content: 'platformReportReasonInappropriate',
  impersonation: 'platformReportReasonImpersonation',
  other: 'platformReportReasonOther',
};
const reporterOf = (r: AdminReportListItem) => r.reporter_display_name || r.reporter_username;
const reportedOf = (r: AdminReportListItem) => r.reported_display_name || r.reported_username;

/** The most reports the server gives at once. */
const PART = 100;
const reportsFrom = (offset: number, status?: string) =>
  apiClient<{ reports: AdminReportListItem[]; total: number }>(
    `/admin/reports?limit=${PART}&offset=${offset}${status ? `&status=${status}` : ''}`,
  );

/** The newest reports in so many parts, and whether there are older ones. */
async function newestReports(parts: number, status: string) {
  const reports = new Map<string, AdminReportListItem>();
  let more = true;
  for (let part = 0; part < parts && more; part++) {
    const answer = await reportsFrom(part * PART, status);
    if (!answer.success || !answer.data) return { ...answer, data: undefined };
    // A new report moves the others along, so one can come twice.
    for (const report of answer.data.reports) reports.set(report.id, report);
    more = answer.data.reports.length > 0 && (part + 1) * PART < answer.data.total;
  }
  // The server knows only the pending ones apart; for the other states it gives them all.
  const wanted = [...reports.values()].filter((one) => !status || one.status === status);
  return { success: true, data: { reports: wanted, more } };
}

async function findReport(id: string) {
  for (let offset = 0; ; offset += PART) {
    const answer = await reportsFrom(offset);
    const report = answer.data?.reports.find((one) => one.id === id);
    const isLast = !answer.data?.reports.length || offset + PART >= answer.data.total;
    if (!answer.success || report || isLast) return { ...answer, data: report };
  }
}

export function Reports({ id }: AdminProps) {
  return id ? <OneReport id={id} /> : <AllReports />;
}

function OneReport({ id }: { id: string }) {
  const { t } = useTranslation('settings');
  const load = useCallback(() => findReport(id), [id]);
  const { data, loading, failed, reload, change } = useFreshLoad(load);
  if (!data) {
    return (
      <ListState
        loading={loading}
        error={failed && t('platformReportLoadError')}
        empty={t('phone:admin.gone')}
        onRetry={() => void reload()}
      />
    );
  }
  return (
    <Report
      report={data}
      onStatus={(status) => change((report) => report && { ...report, status })}
      onPersonChanged={() => void reload()}
    />
  );
}

function AllReports() {
  const { t } = useTranslation('settings');
  const [status, setStatus] = useState('');
  const [parts, setParts] = useState(1);
  const load = useCallback(() => newestReports(parts, status), [parts, status]);
  const { data, loading, failed, reload } = useFreshLoad(load);
  const open = useOpenAdmin();
  const error = failed && t('platformReportLoadError');

  return (
    <AdminList
      rows={data?.reports}
      loading={loading}
      error={error}
      empty={t(data?.more ? 'platformReportNoResults' : 'platformReportNoReports')}
      noResults={t('platformReportNoResults')}
      onReload={() => void reload()}
      onMore={data?.more ? () => setParts(parts + 1) : undefined}
      searchHint={t('platformReportSearchPlaceholder')}
      words={(r) => [
        r.reporter_username,
        r.reporter_display_name,
        r.reported_username,
        r.reported_display_name,
        r.description,
      ]}
      sorts={[
        { key: 'date', title: t('platformReportDate'), of: (r) => r.created_at },
        { key: 'reporter', title: t('platformReportReporter'), of: (r) => r.reporter_username },
        { key: 'reported', title: t('platformReportReported'), of: (r) => r.reported_username },
        { key: 'reason', title: t('platformReportReason'), of: (r) => r.reason },
        { key: 'status', title: t('platformReportStatus'), of: (r) => r.status },
      ]}
      sortDown
      filters={
        <SelectRow
          title={t('platformReportStatus')}
          value={status}
          choices={[
            { value: '', title: t('platformReportStatusAll') },
            ...Object.entries(STATUS).map(([value, title]) => ({ value, title: t(title) })),
          ]}
          onChange={(next) => {
            setStatus(next);
            setParts(1);
          }}
          testID="report-filter"
        />
      }
      renderRow={(report) => (
        <Row
          title={`${reporterOf(report)} → ${reportedOf(report)}`}
          detail={[
            t(REASON[report.reason] ?? REASON.other!),
            t(STATUS[report.status] ?? STATUS.pending!),
            formatDateTime(report.created_at, { assumeUTC: true }),
          ].join(' · ')}
          end={<Icon name="forward" />}
          onPress={() => open('platform-reports', report.id)}
          testID={`report-${report.id}`}
        />
      )}
    />
  );
}

type ReportProps = {
  report: AdminReportListItem;
  onStatus: (status: AdminReportListItem['status']) => void;
  onPersonChanged: () => void;
};

function Report({ report, onStatus, onPersonChanged }: ReportProps) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const writeTo = useWriteTo();
  const { busy, run } = useChange();
  const [status, setStatus] = useState(report.status);
  const [asking, setAsking] = useState<'ban' | 'delete'>();

  const save = async () => {
    const done = await run(() => updateReportStatus(report.id, status), {
      done: t('platformReportStatusUpdated'),
      failed: 'settings:platformReportStatusUpdateError',
    });
    if (done) onStatus(status);
    else setStatus(report.status);
  };

  return (
    <Page>
      <Facts
        facts={[
          [t('platformReportReporter'), `${reporterOf(report)} (@${report.reporter_username})`],
          [t('platformReportReported'), `${reportedOf(report)} (@${report.reported_username})`],
          [t('platformReportReason'), t(REASON[report.reason] ?? REASON.other!)],
          [t('platformReportDescription'), report.description],
          [t('platformReportDate'), formatDateTime(report.created_at, { assumeUTC: true })],
        ]}
      />
      <Evidence report={report} />
      <Heading>{t('platformReportAttachments')}</Heading>
      {report.attachments?.length ? (
        <Files files={report.attachments} />
      ) : (
        <Text style={styles.text}>{t('platformReportNoAttachments')}</Text>
      )}
      <Heading>{t('phone:admin.actions')}</Heading>
      <SelectRow
        title={t('platformReportStatus')}
        value={status}
        choices={Object.entries(STATUS).map(([value, title]) => ({ value, title: t(title) }))}
        disabled={busy}
        onChange={setStatus}
        testID="report-status"
      />
      {status !== report.status && (
        <View style={styles.buttons}>
          <Button
            title={t('common:save')}
            busy={busy}
            onPress={() => void save()}
            testID="report-status-save"
          />
          <Button
            title={t('common:cancel')}
            kind="plain"
            disabled={busy}
            onPress={() => setStatus(report.status)}
          />
        </View>
      )}
      <Row
        title={t('platformReportDMReporter')}
        icon="message"
        onPress={() => void writeTo(report.reporter_id, reporterOf(report))}
        testID="write-reporter"
      />
      <Row
        title={t('platformReportDMReported')}
        icon="message"
        onPress={() => void writeTo(report.reported_user_id, reportedOf(report))}
        testID="write-reported"
      />
      <Row
        title={t('platformReportBanReported')}
        icon="lock"
        danger
        onPress={() => setAsking('ban')}
        testID="ban-reported"
      />
      <Row
        title={t('platformReportDeleteReported')}
        icon="trash"
        danger
        onPress={() => setAsking('delete')}
        testID="delete-reported"
      />
      {asking && (
        <BanOrDelete
          person={{ id: report.reported_user_id, username: report.reported_username }}
          action={asking}
          onClose={() => setAsking(undefined)}
          onDone={onPersonChanged}
        />
      )}
    </Page>
  );
}

/** The words of the message only when the reporter chose to share them. */
function Evidence({ report }: { report: AdminReportListItem }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  if (!report.source_message_id) return null;
  const source = [
    report.source_kind,
    report.source_server_id,
    report.source_channel_id,
    report.source_message_id,
  ].filter(Boolean);
  return (
    <>
      <Heading>{t('platformReportMessageContext')}</Heading>
      <Facts facts={[[t('platformReportSource'), source.join(' / ')]]} />
      {report.evidence_shared && report.evidence_content ? (
        <>
          <Text style={styles.text}>{t('platformReportEvidenceProvenance')}</Text>
          <Text selectable style={styles.quote}>
            {report.evidence_content}
          </Text>
        </>
      ) : (
        <Text style={styles.text}>{t('platformReportNoSharedText')}</Text>
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  text: { paddingHorizontal: space[4], paddingVertical: space[1], color: theme.muted },
  quote: {
    marginHorizontal: space[4],
    marginVertical: space[2],
    padding: space[3],
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 16,
  },
  buttons: { padding: space[4], gap: space[2] },
}));
