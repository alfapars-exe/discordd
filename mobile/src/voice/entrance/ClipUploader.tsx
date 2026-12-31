import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { entranceErrorKey } from '../../../../client/src/api/entrance';
import { MAX_ENTRANCE_CLIPS, useEntranceStore } from '../../../../client/src/stores/entranceStore';
import { Button, Field } from '../../ui/controls';
import { space, themed } from '../../ui/theme';
import { ClipTrimmer } from '../soundboard/ClipTrimmer';
import { useClip } from '../soundboard/useClip';
import { previewVolume } from './previews';

const MIN_MS = 100;
const MAX_MS = 5000;
const MAX_BYTES = 1024 * 1024;
const NAME_LENGTH = 32;

/** Adds a clip to the person's own entrance sounds. */
export function ClipUploader() {
  const styles = useStyles();
  const { t } = useTranslation(['entrance', 'soundboard']);
  const full = useEntranceStore((s) => s.sounds.length >= MAX_ENTRANCE_CLIPS);
  const [round, setRound] = useState(0);
  if (full) return <Text style={[styles.form, styles.hint]}>{t('errors.limit')}</Text>;
  // A new form after each clip.
  return <UploadForm key={round} onDone={() => setRound(round + 1)} />;
}

function UploadForm({ onDone }: { onDone: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation(['entrance', 'soundboard']);
  const clip = useClip(MAX_MS, previewVolume);
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState('');
  const length = clip.end - clip.start;
  const letters = [...name.trim()].length;
  const named = letters >= 1 && letters <= NAME_LENGTH;

  const upload = async () => {
    clip.stop();
    setBusy(true);
    setProblem('');
    const wav = await clip.render().catch(() => undefined);
    let wrong = 'errors.invalidAudio';
    if (wav && wav.size > MAX_BYTES) wrong = 'errors.tooLarge';
    else if (wav) {
      const answer = await useEntranceStore.getState().upload(wav, name.trim());
      if (answer.success) return onDone();
      wrong = entranceErrorKey(answer);
    }
    setBusy(false);
    setProblem(t(wrong));
  };

  return (
    <View style={styles.form}>
      <ClipTrimmer
        clip={clip}
        disabled={busy}
        onFile={(file) =>
          setName(
            (now) => now || [...file.name.replace(/\.[^.]+$/, '')].slice(0, NAME_LENGTH).join(''),
          )
        }
      />
      {!!clip.file && (
        <>
          <Text style={styles.hint}>
            {t('trim', { seconds: (length / 1000).toFixed(1), max: MAX_MS / 1000 })}
          </Text>
          <Field
            label={t('name')}
            value={name}
            onChangeText={setName}
            error={named ? null : t('errors.nameInvalid')}
            editable={!busy}
            testID="clip-new-name"
          />
        </>
      )}
      {!!(problem || clip.problem === 'silent') && (
        <Text accessibilityRole="alert" style={styles.problem} testID="clip-problem">
          {problem || t('soundboard:playbackFailed')}
        </Text>
      )}
      {!!clip.file && (
        <Button
          title={t('upload')}
          busy={busy}
          disabled={!named || length < MIN_MS}
          onPress={() => void upload()}
          testID="clip-upload"
        />
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  form: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[3] },
  hint: { color: theme.muted, fontSize: 14 },
  problem: { color: theme.danger },
}));
