import { useState } from 'react';
import {
  ActivityIndicator,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  Text,
  TextInput,
  type TextInputProps,
} from 'react-native';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { radius, space, target, type, themed, useTheme } from '../ui/theme';

export function LoginScreen() {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('auth');
  const login = useAuthStore((s) => s.login);
  const clearError = useAuthStore((s) => s.clearError);
  const busy = useAuthStore((s) => s.isLoading);
  const error = useAuthStore((s) => s.error);
  const mfaRequired = useAuthStore((s) => s.mfaRequired);
  const [name, setName] = useState('');
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const ready = !!name.trim() && !!password && (!mfaRequired || !!code.trim()) && !busy;

  const submit = () => {
    if (ready) void login(name.trim(), password, code.trim() || undefined);
  };
  const edit = (set: (value: string) => void) => (value: string) => {
    if (error) clearError();
    set(value);
  };

  return (
    <KeyboardAvoidingView
      style={styles.screen}
      behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
    >
      <ScrollView contentContainerStyle={styles.form} keyboardShouldPersistTaps="handled">
        <Text accessibilityRole="header" style={styles.title}>
          {t('welcomeBack')}
        </Text>
        <Text style={styles.subtitle}>{t('excitedToSeeYou')}</Text>
        <Field
          label={t('usernameOrEmail')}
          testID="login-name"
          value={name}
          onChangeText={edit(setName)}
          autoComplete="username"
        />
        <Field
          label={t('password')}
          testID="login-password"
          value={password}
          onChangeText={edit(setPassword)}
          autoComplete="current-password"
          secureTextEntry
          onSubmitEditing={submit}
        />
        {mfaRequired && (
          <>
            <Text style={styles.subtitle}>{t('mfaRequired')}</Text>
            <Field
              label={t('mfaCode')}
              testID="login-code"
              value={code}
              onChangeText={setCode}
              autoComplete="one-time-code"
              onSubmitEditing={submit}
            />
          </>
        )}
        {!!error && (
          <Text accessibilityRole="alert" testID="login-error" style={styles.error}>
            {error}
          </Text>
        )}
        <Pressable
          accessibilityRole="button"
          accessibilityState={{ disabled: !ready, busy }}
          disabled={!ready}
          onPress={submit}
          style={[styles.button, !ready && styles.disabled]}
          testID="login-submit"
        >
          {busy ? (
            <ActivityIndicator color={theme.onPrimary} />
          ) : (
            <Text style={styles.buttonText}>{t('login')}</Text>
          )}
        </Pressable>
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

function Field({ label, ...input }: TextInputProps & { label: string }) {
  const styles = useStyles();
  return (
    <>
      <Text style={styles.label}>{label}</Text>
      <TextInput
        accessibilityLabel={label}
        autoCapitalize="none"
        autoCorrect={false}
        style={styles.input}
        {...input}
      />
    </>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  form: { flexGrow: 1, justifyContent: 'center', padding: space[5], gap: space[2] },
  title: { color: theme.title, fontSize: type.title.size, fontWeight: '800', textAlign: 'center' },
  subtitle: { color: theme.muted, textAlign: 'center', marginBottom: space[3] },
  label: { color: theme.muted, fontSize: 13, fontWeight: '700', marginTop: space[2] },
  input: {
    minHeight: target.touch,
    paddingHorizontal: space[3],
    borderRadius: radius.field,
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 16,
  },
  error: { color: theme.danger, marginTop: space[2] },
  button: {
    minHeight: target.touch,
    marginTop: space[4],
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: radius.control,
    backgroundColor: theme.primary,
  },
  disabled: { opacity: 0.5 },
  buttonText: { color: theme.onPrimary, fontSize: 16, fontWeight: '700' },
}));
