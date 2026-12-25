import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { pickPictures } from '../client/pick';
import { Button, IconButton } from '../ui/controls';
import { space, themed } from '../ui/theme';

const MAX = 4;
const TYPES = new Set(['image/jpeg', 'image/png', 'image/gif', 'image/webp']);

type Props = { files: File[]; onChange: (files: File[]) => void; testID: string };

/** Up to four pictures that go with a report or a feedback message. */
export function PictureField({ files, onChange, testID }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const [error, setError] = useState('');

  const add = async () => {
    setError('');
    try {
      const picked = (await pickPictures(MAX - files.length)).filter((file) =>
        TYPES.has(file.type),
      );
      if (files.length + picked.length > MAX) setError(t('dm:reportMaxFiles'));
      onChange([...files, ...picked].slice(0, MAX));
    } catch {
      setError(t('phone:inbox.pictureFailed'));
    }
  };

  return (
    <View style={styles.box}>
      {files.map((file, index) => (
        <View key={`${file.name}-${index}`} style={styles.file}>
          <Text numberOfLines={1} style={styles.name}>
            {file.name}
          </Text>
          <IconButton
            icon="close"
            label={`${t('common:remove')} ${file.name}`}
            onPress={() => onChange(files.filter((_, at) => at !== index))}
          />
        </View>
      ))}
      <Button
        title={`${t('feedbackAddImage')} (${files.length}/${MAX})`}
        kind="plain"
        disabled={files.length >= MAX}
        onPress={() => void add()}
        testID={testID}
      />
      {!!error && (
        <Text accessibilityRole="alert" style={styles.error}>
          {error}
        </Text>
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  box: { gap: space[2] },
  file: { flexDirection: 'row', alignItems: 'center' },
  name: { flex: 1, color: theme.text },
  error: { color: theme.danger },
}));
