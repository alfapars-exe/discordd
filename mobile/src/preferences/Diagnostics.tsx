import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { exportDiagnostics, submitDiagnosticsReport } from '../../../client/src/api/diagnostics';
import { Button, Field, Heading } from '../ui/controls';
import { Form, Note } from './parts';
import { useRequests, useUnsaved } from './requests';

export function Diagnostics() {
  const { t } = useTranslation('phone');
  const { busy, problem, notice, setNotice, isCurrent, run } = useRequests();
  const [description, setDescription] = useState('');
  const length = description.trim().length;
  useUnsaved(length > 0);

  const report = () =>
    run(t('preferences.diagnosticsSendFailed'), async () => {
      const res = await submitDiagnosticsReport(description);
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      setDescription('');
      setNotice(t('preferences.diagnosticsSent'));
    });
  const save = () =>
    run(t('preferences.diagnosticsSaveFailed'), async () => {
      const { saved } = await exportDiagnostics();
      if (saved && isCurrent()) setNotice(t('preferences.diagnosticsSaved'));
    });

  return (
    <>
      <Note>{t('preferences.diagnosticsIntro')}</Note>
      {!!problem && (
        <Note problem testID="diagnostics-problem">
          {problem}
        </Note>
      )}
      {!!notice && <Note testID="diagnostics-notice">{notice}</Note>}
      <Heading>{t('preferences.diagnosticsReport')}</Heading>
      <Note>{t('preferences.diagnosticsReportHint')}</Note>
      <Form>
        <Field
          label={t('preferences.diagnosticsDescription')}
          placeholder={t('preferences.diagnosticsPlaceholder')}
          value={description}
          onChangeText={setDescription}
          maxLength={5000}
          multiline
          editable={!busy}
          testID="diagnostics-description"
        />
        <Button
          title={t('preferences.diagnosticsSend')}
          busy={busy}
          // The server refuses less; without any text the report says so itself.
          disabled={length > 0 && length < 10}
          onPress={() => void report()}
          testID="diagnostics-send"
        />
      </Form>
      <Heading>{t('preferences.diagnosticsExport')}</Heading>
      <Note>{t('preferences.diagnosticsExportHint')}</Note>
      <Form>
        <Button
          title={t('preferences.diagnosticsExport')}
          kind="plain"
          disabled={busy}
          onPress={() => void save()}
          testID="diagnostics-save"
        />
      </Form>
      <Note>{t('preferences.diagnosticsPrivacy')}</Note>
    </>
  );
}
