import { useState } from 'react';
import { Platform } from 'react-native';
import { useTranslation } from 'react-i18next';
import { exportDiagnostics, submitDiagnosticsReport } from '../../../client/src/api/diagnostics';
import { Button, Field, Heading, Row } from '../ui/controls';
import { Form, Note } from './parts';
import { useRequests, useUnsaved } from './requests';

/** What the phone app can do of what the web client lists for its device. */
const capabilities = [
  ['media', true, 'capabilityMedia'],
  ['screen', Platform.OS === 'android', 'capabilityScreen'],
  ['systemAudio', false, 'capabilityScreenSound'],
  ['output', true, 'capabilityOutput'],
  ['notifications', false, 'capabilityNotifications'],
  ['startup', false, 'capabilityOnComputer'],
  ['tray', false, 'capabilityOnComputer'],
  ['globalShortcuts', false, 'capabilityOnComputer'],
  ['systemHelper', false, 'capabilityOnComputer'],
] as const;

function Capabilities() {
  const { t } = useTranslation('phone');
  return (
    <>
      <Heading>{t('settings:capabilities.title')}</Heading>
      {capabilities.map(([name, able, detail]) => {
        const text = name === 'screen' && !able ? 'capabilityNoScreen' : detail;
        const state = t(
          able ? 'settings:capabilities.available' : 'settings:capabilities.unavailable',
        );
        return (
          <Row
            key={name}
            title={t(`settings:capabilities.${name}`)}
            detail={`${state}. ${t(`preferences.${text}`)}`}
            icon={able ? 'check' : 'close'}
            testID={`capability-${name}`}
          />
        );
      })}
    </>
  );
}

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
      <Capabilities />
    </>
  );
}
