import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  mediaLabels,
  type usePrivateMediaLabel,
} from '../../../client/src/hooks/usePrivateMediaLabel';
import { Button, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';

type Props = {
  media: ReturnType<typeof usePrivateMediaLabel>;
  open: boolean;
  onClose: () => void;
};

/** What the reader calls a picture, for their own account only. A choice is saved at once. */
export function LabelSheet({ media, open, onClose }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('chat');
  const { status, loaded, selection, save, reload } = media;
  const failed = status === 'error' || status === 'conflict';
  return (
    <Sheet open={open} onClose={onClose} title={t('mediaAnnotationTitle')}>
      <Text style={styles.note}>{t('mediaAnnotationPrivate')}</Text>
      {failed && (
        <View style={styles.failed}>
          <Text accessibilityRole="alert" style={styles.text}>
            {t(status === 'conflict' ? 'mediaAnnotationConflict' : 'mediaAnnotationError')}
          </Text>
          <Button
            kind="plain"
            title={t('mediaAnnotationRetry')}
            onPress={reload}
            testID="media-label-again"
          />
        </View>
      )}
      {loaded &&
        ([...mediaLabels, ''] as const).map((value) => (
          <Row
            key={value}
            title={t(value ? `mediaAnnotation_${value}` : 'mediaAnnotationUnset')}
            selected={value === selection}
            end={value === selection && <Icon name="check" color={theme.primary} />}
            disabled={status !== 'ready'}
            onPress={() => value !== selection && void save(value)}
            testID={`media-label-${value || 'none'}`}
          />
        ))}
      {(status === 'loading' || status === 'saving') && (
        <Text accessibilityLiveRegion="polite" style={styles.note}>
          {t(status === 'saving' ? 'mediaAnnotationSaving' : 'mediaAnnotationLoading')}
        </Text>
      )}
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  note: {
    paddingHorizontal: space[4],
    paddingBottom: space[2],
    color: theme.muted,
    fontSize: 13,
  },
  failed: { gap: space[2], paddingHorizontal: space[4], paddingBottom: space[2] },
  text: { color: theme.text, fontSize: 15 },
}));
