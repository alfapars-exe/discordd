import { useState, type ReactNode } from 'react';
import { Pressable, Text, View, type TextInputProps } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Button, Field } from '../ui/controls';
import { space, target, themed } from '../ui/theme';

/** Fields and buttons of a page, with room around them. */
export function Form({ children }: { children: ReactNode }) {
  const styles = useStyles();
  return <View style={styles.form}>{children}</View>;
}

type Tone = 'plain' | 'error' | 'good';

export function Note({
  children,
  tone = 'plain',
  testID,
}: {
  children?: ReactNode;
  tone?: Tone;
  testID?: string;
}) {
  const styles = useStyles();
  if (!children) return null;
  return (
    <Text
      accessibilityRole={tone === 'error' ? 'alert' : undefined}
      accessibilityLiveRegion={tone === 'plain' ? undefined : 'polite'}
      style={[styles.note, tone !== 'plain' && styles[tone]]}
      testID={testID}
    >
      {children}
    </Text>
  );
}

/** For names, addresses and codes: the keyboard changes nothing in them. */
export function ExactField(props: TextInputProps & { label: string; error?: string | null }) {
  return <Field autoCapitalize="none" autoCorrect={false} spellCheck={false} {...props} />;
}

export function PasswordField(props: TextInputProps & { label: string }) {
  const { t } = useTranslation('auth');
  const [shown, setShown] = useState(false);
  return (
    <View>
      <ExactField autoComplete="current-password" secureTextEntry={!shown} {...props} />
      <TextButton
        title={t(shown ? 'hidePassword' : 'showPassword')}
        onPress={() => setShown(!shown)}
      />
    </View>
  );
}

/** The password, and the second factor where the account has one. */
export function Proof({
  password,
  code,
  onPassword,
  onCode,
}: {
  password: string;
  code: string;
  onPassword: (value: string) => void;
  onCode: (value: string) => void;
}) {
  const { t } = useTranslation('settings');
  return (
    <>
      <PasswordField
        label={t('currentPassword')}
        value={password}
        onChangeText={onPassword}
        testID="proof-password"
      />
      <ExactField
        label={t('mfa.code')}
        value={code}
        onChangeText={onCode}
        autoComplete="one-time-code"
        maxLength={64}
        testID="proof-code"
      />
      <Note>{t('sessions.factorHint')}</Note>
    </>
  );
}

/** Why there is nothing to show yet, and the way to ask again. */
export function Loaded({
  loading,
  failed,
  error,
  refresh,
  onRefresh,
}: {
  loading: boolean;
  failed: boolean;
  error: string;
  refresh: string;
  onRefresh: () => void;
}) {
  return (
    <>
      {failed && !loading && (
        <Note tone="error" testID="load-error">
          {error}
        </Note>
      )}
      <Button title={refresh} kind="plain" busy={loading} onPress={onRefresh} testID="refresh" />
    </>
  );
}

export function TextButton({
  title,
  onPress,
  testID,
}: {
  title: string;
  onPress: () => void;
  testID?: string;
}) {
  const styles = useStyles();
  return (
    <Pressable accessibilityRole="button" onPress={onPress} style={styles.link} testID={testID}>
      <Text style={styles.linkText}>{title}</Text>
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  form: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[3] },
  note: { color: theme.muted, fontSize: 14, lineHeight: 20 },
  error: { color: theme.danger },
  good: { color: theme.good },
  link: { minHeight: target.touch, justifyContent: 'center', alignSelf: 'flex-start' },
  linkText: { color: theme.primary, fontWeight: '700' },
}));
