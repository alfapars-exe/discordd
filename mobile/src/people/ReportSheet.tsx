import { useState } from 'react';
import { Image, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { reportUser, type ReportReason } from '../../../client/src/api/report';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { pickPictures } from '../client/pick';
import { Button, Field, IconButton, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { radius, space, themed, useTheme } from '../ui/theme';
import { errorText, useBusy } from './actions';

export type ReportTarget = {
  userId: string;
  name: string;
  reason?: ReportReason;
  /** Where a message is what the report is about. */
  message?: {
    kind: 'channel' | 'dm' | 'group';
    serverId?: string;
    channelId: string;
    messageId: string;
    content: string;
    encrypted: boolean;
  };
};

const REASONS: Record<ReportReason, string> = {
  spam: 'reportReasonSpam',
  harassment: 'reportReasonHarassment',
  inappropriate_content: 'reportReasonInappropriate',
  impersonation: 'reportReasonImpersonation',
  other: 'reportReasonOther',
};
const PICTURES = 4;
const TYPES = ['image/jpeg', 'image/png', 'image/gif', 'image/webp'];

type Props = { target: ReportTarget; onClose: () => void };

/** Reports a person, or a message with its writer. Show it only while it is open. */
export function ReportSheet({ target, onClose }: Props) {
  const { userId, name, message } = target;
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('dm');
  const [reason, setReason] = useState(target.reason);
  const [text, setText] = useState('');
  const [share, setShare] = useState(false);
  const [pictures, setPictures] = useState<File[]>([]);
  const [error, setError] = useState<string>();
  const { busy, run } = useBusy();

  const add = async () => {
    setError(undefined);
    try {
      const picked = await pickPictures(PICTURES - pictures.length);
      const usable = picked.filter(({ type }) => TYPES.includes(type));
      if (usable.length < picked.length) setError(t('phone:people.pictureError'));
      setPictures((now) => [...now, ...usable].slice(0, PICTURES));
    } catch {
      setError(t('phone:people.pictureError'));
    }
  };

  const send = async () => {
    if (!reason) return;
    setError(undefined);
    const answer = await reportUser(
      userId,
      {
        reason,
        description: text.trim(),
        ...(message && {
          source_kind: message.kind,
          source_server_id: message.serverId,
          source_channel_id: message.channelId,
          source_message_id: message.messageId,
          evidence_consent: share,
          evidence_content: share ? message.content : undefined,
        }),
      },
      pictures,
    );
    const known = !answer.success && answer.error?.includes('already');
    if (!answer.success && !known) {
      setError(errorText(answer));
      return;
    }
    useToastStore
      .getState()
      .addToast(known ? 'warning' : 'success', t(known ? 'alreadyReported' : 'reportSubmitted'));
    onClose();
  };

  return (
    <Sheet open onClose={onClose} title={t('reportTitle', { username: name })}>
      <Text style={styles.label}>{t('reportReasonLabel')}</Text>
      {(Object.keys(REASONS) as ReportReason[]).map((id) => (
        <Row
          key={id}
          title={t(REASONS[id])}
          selected={reason === id}
          end={reason === id && <Icon name="check" color={theme.primary} />}
          onPress={() => setReason(id)}
          testID={`reason-${id}`}
        />
      ))}
      <View style={styles.form}>
        <Field
          label={t('reportDescriptionLabel')}
          placeholder={t('reportDescriptionPlaceholder')}
          value={text}
          onChangeText={setText}
          maxLength={1000}
          multiline
          testID="report-text"
        />
      </View>
      {message && (
        <>
          <Text style={styles.label}>{t('reportMessageContextLabel')}</Text>
          <Text style={styles.hint}>
            {t(message.encrypted ? 'reportEncryptedMessageHint' : 'reportMessageHint')}
          </Text>
          {!!message.content && (
            <SwitchRow
              title={t('reportShareMessageContent')}
              value={share}
              onChange={setShare}
              testID="report-share"
            />
          )}
        </>
      )}
      <Text style={styles.label}>{t('reportEvidenceLabel')}</Text>
      <Text style={styles.hint}>{t('phone:people.pictureHint')}</Text>
      <View style={styles.pictures}>
        {pictures.map((picture, index) => (
          <View key={URL.createObjectURL(picture)} style={styles.picture}>
            <Image source={{ uri: URL.createObjectURL(picture) }} style={styles.image} />
            <IconButton
              icon="close"
              label={t('phone:people.removePicture', { number: index + 1 })}
              onPress={() => setPictures((now) => now.filter((other) => other !== picture))}
              testID={`report-picture-${index}`}
            />
          </View>
        ))}
      </View>
      <View style={styles.form}>
        <Button
          title={t('phone:people.addPicture')}
          kind="plain"
          disabled={busy || pictures.length >= PICTURES}
          onPress={() => void add()}
          testID="report-add"
        />
        {!!error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {error}
          </Text>
        )}
        <Button
          title={t('reportSubmit')}
          kind="danger"
          busy={busy}
          disabled={!reason || text.trim().length < 10}
          onPress={() => void run(send)}
          testID="report-send"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  label: { paddingHorizontal: space[4], paddingTop: space[2], color: theme.muted, fontSize: 13 },
  hint: { paddingHorizontal: space[4], color: theme.text, fontSize: 14 },
  form: { padding: space[4], gap: space[3] },
  pictures: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2], paddingHorizontal: space[4] },
  picture: { alignItems: 'center' },
  image: { width: 72, height: 72, borderRadius: radius.control },
  error: { color: theme.danger },
}));
