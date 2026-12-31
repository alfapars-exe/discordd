import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { reportUser, type ReportReason } from '../../../client/src/api/report';
import type { SpamEntry } from '../../../client/src/api/spam';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { classifyApiError } from '../../../client/src/utils/apiError';
import { Button, Field, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';
import { PictureField } from '../ui/PictureField';

const REASONS = [
  ['spam', 'reportReasonSpam'],
  ['harassment', 'reportReasonHarassment'],
  ['inappropriate_content', 'reportReasonInappropriate'],
  ['impersonation', 'reportReasonImpersonation'],
  ['other', 'reportReasonOther'],
] as const;

/** Reports the author of a message in the spam box; only its reference is sent. */
export function ReportSheet({ entry, onClose }: { entry: SpamEntry; onClose: () => void }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('dm');
  const addToast = useToastStore((s) => s.addToast);
  const [reason, setReason] = useState<ReportReason>('spam');
  const [description, setDescription] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const text = description.trim();

  const send = async () => {
    setBusy(true);
    setError('');
    const answer = await reportUser(
      entry.author_id!,
      {
        reason,
        description: text,
        source_kind: entry.source_kind,
        source_server_id: entry.server_id,
        source_channel_id: entry.channel_id,
        source_message_id: entry.message_id,
        evidence_consent: false,
      },
      files,
    );
    setBusy(false);
    if (answer.success) {
      onClose();
      addToast('success', t('reportSubmitted'));
    } else if (answer.error?.includes('already')) {
      onClose();
      addToast('warning', t('alreadyReported'));
    } else {
      const { messageKey, values } = classifyApiError(answer);
      setError(t(messageKey, values ?? {}));
    }
  };

  return (
    <Sheet open onClose={onClose} title={t('reportTitle', { username: t('inbox:spamAuthor') })}>
      <Text style={styles.label}>{t('reportReasonLabel')}</Text>
      {REASONS.map(([value, title]) => (
        <Row
          key={value}
          title={t(title)}
          selected={value === reason}
          end={value === reason && <Icon name="check" color={theme.primary} />}
          onPress={() => setReason(value)}
          testID={`report-${value}`}
        />
      ))}
      <View style={styles.form}>
        <Field
          label={t('reportDescriptionLabel')}
          placeholder={t('reportDescriptionPlaceholder')}
          multiline
          maxLength={1000}
          value={description}
          onChangeText={setDescription}
          testID="report-text"
        />
        <Text style={styles.hint}>{t('reportEncryptedMessageHint')}</Text>
        <Text style={styles.hint}>{t('reportEvidenceLabel')}</Text>
        <PictureField files={files} onChange={setFiles} testID="report-pictures" />
        {!!error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {error}
          </Text>
        )}
        <Button
          title={t('reportSubmit')}
          kind="danger"
          busy={busy}
          disabled={text.length < 10}
          onPress={() => void send()}
          testID="report-send"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  label: { paddingHorizontal: space[4], color: theme.muted, fontWeight: '700' },
  form: { padding: space[4], gap: space[3] },
  hint: { color: theme.muted },
  error: { color: theme.danger },
}));
