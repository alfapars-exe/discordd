import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { createSound, deleteSound, updateSound } from '../../../../client/src/api/soundboard';
import { useSoundboardStore } from '../../../../client/src/stores/soundboardStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { APIResponse, SoundboardSound } from '../../../../client/src/types';
import { EmojiPicker } from '../../chat/Pickers';
import { Button, Field, IconButton, Row } from '../../ui/controls';
import { space, themed, type } from '../../ui/theme';
import { ClipTrimmer } from './ClipTrimmer';
import { useClip } from './useClip';

export const DEFAULT_EMOJI = '🔊';
const MAX_MS = 7000;
const NAME_LENGTH = 32;

/** As loud as the others' sounds are in a call. */
function previewVolume() {
  const { volume, muted } = useSoundboardStore.getState();
  const { masterVolume, isDeafened, isServerDeafened } = useVoiceStore.getState();
  return muted || isDeafened || isServerDeafened ? 0 : Math.min(1, (volume * masterVolume) / 100);
}

type Props = {
  serverId: string;
  /** None for a new sound. */
  sound?: SoundboardSound;
  onClose: () => void;
  onSaved: (sound: SoundboardSound) => void;
  onDeleted: (id: string) => void;
};

/**
 * Adds a sound, or renames or deletes one. It asks and complains in its own
 * place, since a question or a toast would stay behind the sheet of a call.
 */
export function SoundEditor({ serverId, sound, onClose, onSaved, onDeleted }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('soundboard');
  const clip = useClip(MAX_MS, previewVolume);
  const [name, setName] = useState(sound?.name ?? '');
  const [emoji, setEmoji] = useState(sound?.emoji ?? '');
  const [picking, setPicking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState('');
  const [deleting, setDeleting] = useState(false);

  const run = async <T,>(
    failure: string,
    request: () => Promise<APIResponse<T>>,
    done: (data?: T) => void,
  ) => {
    clip.stop();
    setBusy(true);
    setProblem('');
    const answer = await request().catch(() => undefined);
    setBusy(false);
    if (!answer?.success) return setProblem((!sound && answer?.error) || t(failure));
    done(answer.data);
    onClose();
  };
  const save = () =>
    run(
      sound ? 'common:somethingWentWrong' : 'uploadFailed',
      async () => {
        const wanted = name.trim();
        if (sound) {
          const changed = emoji !== (sound.emoji ?? '');
          // An empty emoji would leave the web client's button without a sign.
          return updateSound(serverId, sound.id, {
            name: wanted,
            ...(changed && { emoji: emoji || DEFAULT_EMOJI }),
          });
        }
        const { start, end, file } = clip;
        const wav = await clip.render();
        const upload = new File([wav], `${withoutEnding(file!.name)}.wav`, { type: 'audio/wav' });
        return createSound(serverId, upload, wanted, Math.round(end - start), emoji || undefined);
      },
      (saved) => saved && onSaved(saved),
    );

  if (sound && deleting) {
    return (
      <View style={styles.form}>
        <Text style={styles.question}>{t('deleteConfirm', { name: sound.name })}</Text>
        {!!problem && <Problem>{problem}</Problem>}
        <Button
          title={t('delete')}
          kind="danger"
          busy={busy}
          onPress={() =>
            void run(
              'deleteFailed',
              () => deleteSound(serverId, sound.id),
              () => onDeleted(sound.id),
            )
          }
          testID="sound-delete-yes"
        />
        <Button
          title={t('cancel')}
          kind="plain"
          disabled={busy}
          onPress={() => setDeleting(false)}
          testID="sound-delete-no"
        />
      </View>
    );
  }
  return (
    <View style={styles.form}>
      {!sound && (
        <>
          <Text accessibilityRole="header" style={styles.title}>
            {t('uploadSound')}
          </Text>
          <Text style={styles.hint}>{t('maxDuration')}</Text>
          <ClipTrimmer
            clip={clip}
            disabled={busy}
            onFile={(file) =>
              setName((now) => now || withoutEnding(file.name).slice(0, NAME_LENGTH))
            }
          />
          {clip.problem === 'silent' && <Problem>{t('previewUnavailable')}</Problem>}
        </>
      )}
      <Field
        label={t('soundName')}
        placeholder={t('soundNamePlaceholder')}
        value={name}
        onChangeText={setName}
        maxLength={NAME_LENGTH}
        editable={!busy}
        testID="sound-name"
      />
      <View style={styles.line}>
        <View style={styles.grow}>
          <Row
            title={t('emoji')}
            disabled={busy}
            end={<Text style={styles.emoji}>{emoji || DEFAULT_EMOJI}</Text>}
            onPress={() => setPicking(true)}
            testID="sound-emoji"
          />
        </View>
        {!!emoji && (
          <IconButton
            icon="close"
            label={t('phone:voice.removeEmoji')}
            disabled={busy}
            onPress={() => setEmoji('')}
            testID="sound-emoji-remove"
          />
        )}
      </View>
      {picking && <EmojiPicker onPick={setEmoji} onClose={() => setPicking(false)} />}
      {!!problem && <Problem>{problem}</Problem>}
      <Button
        title={t(sound ? 'save' : 'upload')}
        busy={busy}
        disabled={!name.trim() || (!sound && !clip.file)}
        onPress={() => void save()}
        testID="sound-save"
      />
      {sound && (
        <Button
          title={t('delete')}
          kind="danger"
          disabled={busy}
          onPress={() => setDeleting(true)}
          testID="sound-delete"
        />
      )}
      <Button
        title={t('cancel')}
        kind="plain"
        disabled={busy}
        onPress={onClose}
        testID="sound-cancel"
      />
    </View>
  );
}

const withoutEnding = (name: string) => name.replace(/\.[^.]+$/, '');

export function Problem({ children }: { children: string }) {
  const styles = useStyles();
  return (
    <Text accessibilityRole="alert" style={styles.problem} testID="sound-problem">
      {children}
    </Text>
  );
}

const useStyles = themed((theme) => ({
  form: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[3] },
  title: { color: theme.title, fontSize: type.section.size, fontWeight: '800' },
  question: { color: theme.title, fontSize: 16 },
  hint: { color: theme.muted, fontSize: 14 },
  problem: { color: theme.danger },
  line: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
  emoji: { color: theme.title, fontSize: 28 },
}));
