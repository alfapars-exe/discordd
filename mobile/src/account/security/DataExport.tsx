import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  createDataExport,
  downloadDataExport,
  downloadDataExportAttachments,
  getDataExport,
  type DataExportJob,
} from '../../../../client/src/api/dataExport';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { formatDateTime } from '../../../../client/src/utils/dateFormat';
import { Button } from '../../ui/controls';
import { useOwner, useTask } from '../hooks';
import { Form, Note } from '../parts';

/** The server no longer has the export, or not for this sign-in. */
const gone = (status?: number) => status === 401 || status === 403 || status === 404;

export function DataExport() {
  const { t } = useTranslation('settings');
  const { current } = useOwner();
  const toast = useToastStore((s) => s.addToast);
  const [job, setJob] = useState<DataExportJob>();
  const [busy, run] = useTask();
  const state = job?.attachments_status;
  const building = state === 'pending' || state === 'building';
  const jobId = job?.id;

  useEffect(() => {
    if (!jobId || !building) return;
    let stopped = false;
    let timer = setTimeout(poll, 1000);
    async function poll() {
      const isCurrent = () => !stopped && current();
      const result = await getDataExport(jobId!, isCurrent);
      if (!isCurrent()) return;
      if (result.success && result.data?.id === jobId) {
        setJob(result.data);
        timer = setTimeout(poll, 1500);
      } else if (result.success || gone(result.status)) {
        setJob(undefined);
        toast('error', t('dataExport.jobUnavailable'));
      } else timer = setTimeout(poll, 3000);
    }
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [jobId, building, current, t, toast]);

  const create = () =>
    run(async () => {
      setJob(undefined);
      const result = await createDataExport(current);
      if (!current()) return;
      if (result.data?.status !== 'ready') return toast('error', t('dataExport.error'));
      setJob(result.data);
      toast('success', t('dataExport.ready'));
    });

  const download = (ready: DataExportJob) =>
    run(async () => {
      const result = await downloadDataExport(ready, current);
      if (current() && !result.success) toast('error', t('dataExport.downloadError'));
    });

  const downloadAttachments = (ready: DataExportJob) =>
    run(async () => {
      let result: { success: boolean; status?: number } = await downloadDataExportAttachments(
        ready,
        current,
      );
      if (!current() || result.success) return;
      if (result.status === 404) {
        // Only the archive may be gone: the JSON stays, unless the job went too.
        setJob({ ...ready, attachments_ready: false });
        const again = await getDataExport(ready.id, current);
        if (!current()) return;
        if (again.data?.id === ready.id) return setJob(again.data);
        result = again;
      }
      if (gone(result.status)) {
        setJob(undefined);
        toast('error', t('dataExport.jobUnavailable'));
      } else toast('error', t('dataExport.downloadError'));
    });

  return (
    <Form>
      <Note>{t('dataExport.description')}</Note>
      {job && <Note>{t('dataExport.expires', { date: formatDateTime(job.expires_at) })}</Note>}
      {building && <Note>{t('dataExport.attachmentsPreparing')}</Note>}
      {(state === 'failed' || state === 'not_configured') && (
        <Note>{t('dataExport.attachmentsUnavailable')}</Note>
      )}
      {state === 'ready' && !job?.attachments_ready && (
        <Note testID="attachments-missing">{t('dataExport.attachmentsMissing')}</Note>
      )}
      <Button
        title={t('dataExport.create')}
        busy={busy}
        onPress={() => void create()}
        testID="create-export"
      />
      {job && (
        <Button
          title={t('dataExport.download')}
          kind="plain"
          disabled={busy}
          onPress={() => void download(job)}
          testID="download-export"
        />
      )}
      {job?.attachments_ready && (
        <Button
          title={t('dataExport.downloadAttachments')}
          kind="plain"
          disabled={busy}
          onPress={() => void downloadAttachments(job)}
          testID="download-attachments"
        />
      )}
    </Form>
  );
}
