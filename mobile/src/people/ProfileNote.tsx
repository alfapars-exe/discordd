import { useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { USER_NOTE_MAX_LENGTH } from '../../../client/src/api/userNotes';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUserNoteStore } from '../../../client/src/stores/userNoteStore';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { Field } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { Note } from './Person';

/** A note that only its writer sees. It is saved when they leave the field or the page. */
export function ProfileNote({ userId }: { userId: string }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('common');
  const saved = useUserNoteStore((s) => s.notesByUserId[userId]);
  const loading = useUserNoteStore((s) => s.loadingByUserId[userId]);
  const [draft, setDraft] = useState<string>();
  const load = () => void useUserNoteStore.getState().fetchNote(userId);
  useEffect(() => void useUserNoteStore.getState().fetchNote(userId), [userId]);

  const save = async () => {
    const text = draft?.trim();
    if (text === undefined || text === saved?.note) return;
    const ok = await useUserNoteStore.getState().saveNote(userId, text);
    // Written on while it was being saved: that is still to be saved.
    if (ok) setDraft((now) => (now === draft ? undefined : now));
    useToastStore
      .getState()
      .addToast(ok ? 'success' : 'error', t(ok ? 'userNoteSaved' : 'userNoteSaveError'));
  };
  const latest = useRef(save);
  useEffect(() => {
    latest.current = save;
  });
  // Going back takes the field away without it losing the focus first.
  useEffect(() => () => void latest.current(), []);

  if (!saved) {
    return loading === false ? <Note text={t('phone:people.noteError')} onRetry={load} /> : null;
  }
  const text = draft ?? saved.note;
  return (
    <View style={styles.note}>
      <Field
        label={t('userNote')}
        placeholder={t('userNotePlaceholder')}
        value={text}
        onChangeText={setDraft}
        onBlur={() => void save()}
        maxLength={USER_NOTE_MAX_LENGTH}
        multiline
        testID="profile-note"
      />
      <Text style={styles.quiet}>
        {text.length}/{USER_NOTE_MAX_LENGTH}
        {!!saved.updated_at &&
          ` · ${t('userNoteLastEdited', {
            when: formatFullDateTime(saved.updated_at, i18n.language),
          })}`}
      </Text>
    </View>
  );
}

const useStyles = themed((theme) => ({
  note: { padding: space[4], gap: space[1] },
  quiet: { color: theme.muted, fontSize: 12 },
}));
