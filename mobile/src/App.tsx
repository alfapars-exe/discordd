import { useEffect } from 'react';
import { ActivityIndicator, StatusBar, StyleSheet, Text, View } from 'react-native';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { DarkTheme, NavigationContainer } from '@react-navigation/native';
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import '../../client/src/i18n';
import { useAuthStore } from '../../client/src/stores/authStore';
import { initAppLifecycle } from '../../client/src/utils/nativePlugins';
import { SessionProvider } from './Session';
import { ChannelsScreen } from './screens/ChannelsScreen';
import { ChatScreen } from './screens/ChatScreen';
import { LoginScreen } from './screens/LoginScreen';
import { Toasts } from './ui/Toasts';
import { theme } from './ui/theme';

export type Routes = {
  Channels: undefined;
  Chat: { serverId: string; channelId: string; name: string };
};

const Stack = createNativeStackNavigator<Routes>();

const navigationTheme = {
  ...DarkTheme,
  colors: {
    ...DarkTheme.colors,
    primary: theme.primary,
    background: theme.background,
    card: theme.surface,
    text: theme.title,
    border: theme.border,
  },
};

export default function App() {
  const initialize = useAuthStore((s) => s.initialize);
  const ready = useAuthStore((s) => s.isInitialized);
  const userId = useAuthStore((s) => s.user?.id);

  useEffect(() => {
    void initialize();
  }, [initialize]);
  useEffect(() => {
    void initAppLifecycle();
  }, []);

  return (
    <SafeAreaProvider>
      <StatusBar barStyle="light-content" />
      {!ready ? <Starting /> : userId ? <Session key={userId} /> : <LoginScreen />}
      <Toasts />
    </SafeAreaProvider>
  );
}

function Starting() {
  const { t } = useTranslation('common');
  const waking = useAuthStore((s) => s.initPhase === 'waking');
  return (
    <View style={styles.starting}>
      <ActivityIndicator color={theme.primary} />
      <Text style={styles.text}>{waking ? t('serverWaking') : t('restoringSession')}</Text>
    </View>
  );
}

function Session() {
  return (
    <SessionProvider>
      <NavigationContainer theme={navigationTheme}>
        <Stack.Navigator>
          <Stack.Screen
            name="Channels"
            component={ChannelsScreen}
            options={{ headerShown: false }}
          />
          <Stack.Screen
            name="Chat"
            component={ChatScreen}
            options={({ route }) => ({ title: `# ${route.params.name}` })}
          />
        </Stack.Navigator>
      </NavigationContainer>
    </SessionProvider>
  );
}

const styles = StyleSheet.create({
  starting: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 12,
    backgroundColor: theme.background,
  },
  text: { color: theme.muted },
});
