import { useEffect } from 'react';
import { ActivityIndicator, StatusBar, Text, View } from 'react-native';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { DarkTheme, DefaultTheme, NavigationContainer } from '@react-navigation/native';
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import '../../client/src/i18n';
import '../../client/src/bootstrapPreferences';
import { usePreferencesSync } from '../../client/src/hooks/usePreferencesSync';
import { useReducedMotion } from '../../client/src/hooks/useReducedMotion';
import { useAuthStore } from '../../client/src/stores/authStore';
import { initAppLifecycle } from './client/nativePlugins';
import { SessionProvider } from './Session';
import { LoginScreen } from './account/LoginScreen';
import { RecoveryPrompt } from './account/Recovery';
import { accountPages } from './account/routes';
import { Welcome } from './account/Welcome';
import { adminPages } from './admin/routes';
import { chatPages } from './chat/routes';
import { dmPages } from './dm/routes';
import { inboxPages } from './inbox/routes';
import { followPages, navigation } from './navigation';
import { peoplePages } from './people/routes';
import type { Routes } from './routes';
import { serverPages } from './servers/routes';
import { Tabs } from './Tabs';
import { Confirm } from './ui/Confirm';
import { Toasts } from './ui/Toasts';
import { themed, useTheme } from './ui/theme';
import { voicePages } from './voice/routes';
import { VoiceLayer } from './voice/VoiceLayer';

const Stack = createNativeStackNavigator<Routes>();

const pages = [
  ...serverPages,
  ...chatPages,
  ...dmPages,
  ...voicePages,
  ...inboxPages,
  ...peoplePages,
  ...accountPages,
  ...adminPages,
];

export default function App() {
  const theme = useTheme();
  const styles = useStyles();
  const initialize = useAuthStore((s) => s.initialize);
  const ready = useAuthStore((s) => s.isInitialized);
  const userId = useAuthStore((s) => s.user?.id);

  usePreferencesSync();

  useEffect(() => {
    void initialize();
  }, [initialize]);
  useEffect(() => {
    void initAppLifecycle();
  }, []);

  return (
    <SafeAreaProvider>
      <StatusBar barStyle={theme.light ? 'dark-content' : 'light-content'} />
      <View style={styles.app} onTouchStart={active}>
        {!ready ? <Starting /> : userId ? <Session key={userId} /> : <LoginScreen />}
        <Confirm />
        <Toasts />
      </View>
    </SafeAreaProvider>
  );
}

/** The shared code tells by such events whether someone is there. */
const active = () => void window.dispatchEvent(new Event('touchstart'));

function Starting() {
  const styles = useStyles();
  const theme = useTheme();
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
  const theme = useTheme();
  const still = useReducedMotion();
  const base = theme.light ? DefaultTheme : DarkTheme;
  const colors = {
    ...base,
    colors: {
      ...base.colors,
      primary: theme.primary,
      background: theme.background,
      card: theme.surface,
      text: theme.title,
      border: theme.border,
      notification: theme.danger,
    },
  };
  return (
    <SessionProvider>
      <VoiceLayer>
        <NavigationContainer ref={navigation} theme={colors} onStateChange={followPages}>
          <Stack.Navigator screenOptions={{ animation: still ? 'none' : 'default' }}>
            <Stack.Screen name="Tabs" component={Tabs} options={{ headerShown: false }} />
            {pages.map((page) => (
              <Stack.Screen key={page.name} {...page} />
            ))}
          </Stack.Navigator>
        </NavigationContainer>
        <Welcome />
        <RecoveryPrompt />
      </VoiceLayer>
    </SessionProvider>
  );
}

const useStyles = themed((theme) => ({
  app: { flex: 1 },
  starting: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 12,
    backgroundColor: theme.background,
  },
  text: { color: theme.muted },
}));
