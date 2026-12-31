import type { ReactNode } from 'react';
import { KeyboardAvoidingView, Modal, Platform, Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { IconButton } from '../ui/controls';
import { radius, space, themed, type } from '../ui/theme';

type Props = { title: string; onClose: () => void; children: ReactNode; testID?: string };

/** Like a Sheet, for what brings its own long list. */
export function Panel({ title, onClose, children, testID }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const insets = useSafeAreaInsets();
  return (
    <Modal visible transparent animationType="slide" onRequestClose={onClose}>
      <KeyboardAvoidingView
        style={styles.fill}
        behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      >
        <Pressable
          accessibilityLabel={t('close')}
          onPress={onClose}
          style={[styles.behind, { height: insets.top + 80 }]}
        />
        <View
          accessibilityViewIsModal
          style={[styles.panel, { paddingBottom: insets.bottom }]}
          testID={testID}
        >
          <View style={styles.head}>
            <Text accessibilityRole="header" style={styles.title}>
              {title}
            </Text>
            <IconButton icon="close" label={t('close')} onPress={onClose} />
          </View>
          {children}
        </View>
      </KeyboardAvoidingView>
    </Modal>
  );
}

const useStyles = themed((theme) => ({
  fill: { flex: 1 },
  behind: { backgroundColor: 'rgba(0,0,0,0.5)' },
  panel: { flex: 1, backgroundColor: theme.raised, borderRadius: radius.control },
  head: { flexDirection: 'row', alignItems: 'center', paddingLeft: space[4] },
  title: { flex: 1, color: theme.title, fontSize: type.section.size, fontWeight: '800' },
}));
