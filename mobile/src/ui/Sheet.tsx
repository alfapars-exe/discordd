import type { ReactNode } from 'react';
import { KeyboardAvoidingView, Modal, Platform, Pressable, ScrollView, Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useReducedMotion } from '../../../client/src/hooks/useReducedMotion';
import { radius, space, type, themed } from './theme';

type Props = { open: boolean; onClose: () => void; title?: string; children: ReactNode };

/** A panel from the bottom, for menus and short forms. Back and a tap beside it close it. */
export function Sheet({ open, onClose, title, children }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const insets = useSafeAreaInsets();
  const still = useReducedMotion();
  return (
    <Modal
      visible={open}
      transparent
      animationType={still ? 'none' : 'slide'}
      onRequestClose={onClose}
    >
      <KeyboardAvoidingView
        style={styles.fill}
        behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      >
        <Pressable accessibilityLabel={t('close')} onPress={onClose} style={styles.behind} />
        <ScrollView
          accessibilityViewIsModal
          keyboardShouldPersistTaps="handled"
          style={styles.panel}
          contentContainerStyle={{ paddingBottom: insets.bottom + space[4] }}
        >
          {!!title && (
            <Text accessibilityRole="header" style={styles.title}>
              {title}
            </Text>
          )}
          {children}
        </ScrollView>
      </KeyboardAvoidingView>
    </Modal>
  );
}

const useStyles = themed((theme) => ({
  fill: { flex: 1 },
  behind: { flex: 1, minHeight: 80, backgroundColor: 'rgba(0,0,0,0.5)' },
  panel: {
    flexGrow: 0,
    flexShrink: 1,
    paddingTop: space[3],
    borderTopLeftRadius: radius.panel,
    borderTopRightRadius: radius.panel,
    backgroundColor: theme.raised,
  },
  title: {
    paddingHorizontal: space[4],
    paddingBottom: space[2],
    color: theme.title,
    fontSize: type.section.size,
    fontWeight: '800',
  },
}));
