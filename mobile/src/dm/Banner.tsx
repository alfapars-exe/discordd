import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { space, themed } from '../ui/theme';

/** Something to know about the conversation, with what can be done about it. */
export function Banner({
  text,
  warning,
  children,
  testID,
}: {
  text: string;
  warning?: boolean;
  children?: ReactNode;
  testID?: string;
}) {
  const styles = useStyles();
  return (
    <View accessibilityLiveRegion="polite" style={styles.banner} testID={testID}>
      <Text style={[styles.text, warning && styles.warning]}>{text}</Text>
      {!!children && <View style={styles.actions}>{children}</View>}
    </View>
  );
}

const useStyles = themed((theme) => ({
  banner: { padding: space[3], gap: space[2], backgroundColor: theme.raised },
  text: { color: theme.text, fontSize: 14 },
  warning: { color: theme.warning },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2] },
}));
