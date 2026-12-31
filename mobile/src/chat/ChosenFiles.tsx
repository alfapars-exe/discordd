import { useEffect, useState } from 'react';
import { Image, ScrollView, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { IconButton } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { radius, space, themed } from '../ui/theme';
import { readableSize } from './Attachments';

type Props = { files: File[]; disabled: boolean; onRemove: (file: File) => void };

/** What goes along with the next message. */
export function ChosenFiles({ files, disabled, onRemove }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  return (
    <ScrollView horizontal keyboardShouldPersistTaps="handled" style={styles.row}>
      {files.map((file, index) => (
        <View key={index} style={styles.file}>
          {file.type.startsWith('image/') ? <Thumbnail file={file} /> : <Icon name="attach" />}
          <Text numberOfLines={1} style={styles.name}>
            {file.name} · {readableSize(file.size)}
          </Text>
          <IconButton
            icon="close"
            label={`${t('remove')} ${file.name}`}
            disabled={disabled}
            onPress={() => onRemove(file)}
          />
        </View>
      ))}
    </ScrollView>
  );
}

function Thumbnail({ file }: { file: File }) {
  const styles = useStyles();
  const [uri, setUri] = useState<string>();
  useEffect(() => {
    const mine = URL.createObjectURL(file);
    setUri(mine);
    return () => URL.revokeObjectURL(mine);
  }, [file]);
  return uri ? (
    <Image accessibilityIgnoresInvertColors source={{ uri }} style={styles.picture} />
  ) : null;
}

const useStyles = themed((theme) => ({
  row: { flexGrow: 0, paddingHorizontal: space[3], paddingTop: space[2] },
  file: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    marginRight: space[2],
    paddingLeft: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  name: { maxWidth: 180, color: theme.text },
  picture: { width: 40, height: 40, borderRadius: 4 },
}));
