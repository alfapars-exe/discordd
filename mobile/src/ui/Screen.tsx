import type { ReactNode } from 'react';
import { ScrollView, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { ConnectionBanner } from './ConnectionBanner';
import { space, type, themed } from './theme';

/** The page of a bottom tab: its own title, clear of the status bar. */
export function TabScreen({
  title,
  actions,
  children,
}: {
  title: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  const styles = useStyles();
  const insets = useSafeAreaInsets();
  return (
    <View style={[styles.screen, { paddingTop: insets.top }]}>
      <ConnectionBanner />
      <View style={styles.header}>
        <Text accessibilityRole="header" numberOfLines={1} style={styles.title}>
          {title}
        </Text>
        {actions}
      </View>
      {children}
    </View>
  );
}

/** The scrolling body of a page that the navigator gives a header. */
export function Page({ children }: { children: ReactNode }) {
  const styles = useStyles();
  const insets = useSafeAreaInsets();
  return (
    <ScrollView
      keyboardShouldPersistTaps="handled"
      style={styles.screen}
      contentContainerStyle={{ paddingBottom: insets.bottom + space[4] }}
    >
      {children}
    </ScrollView>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  header: { minHeight: 56, flexDirection: 'row', alignItems: 'center', paddingLeft: space[4] },
  title: { flex: 1, color: theme.title, fontSize: type.title.size, fontWeight: '800' },
}));
