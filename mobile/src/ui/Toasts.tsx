import { Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { radius, space, themed } from './theme';

/** The short notices the shared code raises, such as a message that was not sent. */
export function Toasts() {
  const styles = useStyles();
  const insets = useSafeAreaInsets();
  const toasts = useToastStore((s) => s.toasts);
  const remove = useToastStore((s) => s.removeToast);
  return (
    <View pointerEvents="box-none" style={[styles.stack, { top: insets.top + space[2] }]}>
      {toasts
        .filter((toast) => !toast.isExiting)
        .map((toast) => (
          <Pressable
            key={toast.id}
            accessibilityRole="alert"
            onPress={() => remove(toast.id)}
            style={[styles.toast, toast.type === 'error' && styles.error]}
          >
            {!!toast.title && <Text style={styles.title}>{toast.title}</Text>}
            <Text style={styles.text}>{toast.message}</Text>
            {toast.action && (
              <Text
                accessibilityRole="button"
                onPress={() => {
                  toast.action?.onClick();
                  remove(toast.id);
                }}
                style={styles.action}
              >
                {toast.action.label}
              </Text>
            )}
          </Pressable>
        ))}
    </View>
  );
}

const useStyles = themed((theme) => ({
  stack: { position: 'absolute', left: space[4], right: space[4], gap: space[2] },
  toast: {
    padding: space[3],
    borderRadius: radius.panel,
    borderWidth: 1,
    borderColor: theme.border,
    backgroundColor: theme.raised,
  },
  error: { borderColor: theme.danger },
  title: { color: theme.title, fontWeight: '700' },
  text: { color: theme.text },
  action: { paddingTop: space[2], color: theme.primary, fontWeight: '700' },
}));
