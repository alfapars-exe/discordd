import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  checkRecoveryPassphrase,
  RECOVERY_PASSPHRASE_MAX_LENGTH as max,
  RECOVERY_PASSPHRASE_MIN_LENGTH as min,
  WeakRecoveryPassphraseError,
} from '../../../client/src/crypto/recoveryPassphrase';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { Button, Heading } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { useTask } from './hooks';
import { Form, Note, PasswordField } from './parts';

/** In the settings: sets the password that protects the backup of the keys, or changes it. */
export function RecoveryPassword() {
  const { t } = useTranslation('e2ee');
  const exists = useE2EEStore((s) => s.hasRecoveryBackup);
  const save = useE2EEStore((s) => s.setRecoveryPassword);
  return (
    <>
      <Heading>{t('recoveryPasswordTitle')}</Heading>
      <Form>
        <Note>{t('recoveryPasswordDescription')}</Note>
        {!exists && <Note tone="error">{t('noRecoveryWarning')}</Note>}
        <NewPassword
          title={t(exists ? 'changeRecoveryPassword' : 'setRecoveryPassword')}
          save={save}
        />
      </Form>
    </>
  );
}

const strengths = {
  weak: 'recoveryPasswordStrengthWeak',
  fair: 'recoveryPasswordStrengthFair',
  good: 'recoveryPasswordStrengthGood',
  strong: 'recoveryPasswordStrengthStrong',
} as const;

function NewPassword({
  title,
  save,
}: {
  title: string;
  save: (password: string) => Promise<void>;
}) {
  const { t } = useTranslation('e2ee');
  const toast = useToastStore((s) => s.addToast);
  const [typed, setTyped] = useState('');
  const [again, setAgain] = useState('');
  const [error, setError] = useState('');
  const [busy, run] = useTask();
  const password = typed.trim();
  const check = checkRecoveryPassphrase(password);

  const submit = () =>
    run(async () => {
      if (typed !== again) return setError(t('recoveryPasswordMismatch'));
      if (!check.ok) return setError(t(check.i18nKey, { min, max }));
      setError('');
      try {
        await save(password);
        setTyped('');
        setAgain('');
        toast('success', t('recoveryPasswordSet'));
      } catch (reason) {
        setError(
          reason instanceof WeakRecoveryPassphraseError
            ? t(reason.i18nKey, { min, max })
            : t('recoveryPasswordSaveError'),
        );
      }
    });

  return (
    <>
      <PasswordField
        label={t('recoveryPasswordPlaceholder')}
        value={typed}
        onChangeText={setTyped}
        autoComplete="new-password"
        testID="recovery-password"
      />
      <Note tone={password && check.ok ? 'good' : 'plain'} testID="recovery-strength">
        {password
          ? `${t('recoveryPasswordStrengthLabel')}: ${t(strengths[check.strength])}` +
            (check.ok ? '' : ` · ${t(check.i18nKey, { min, max })}`)
          : t('recoveryPasswordPolicyHint', { min, max })}
      </Note>
      <PasswordField
        label={t('recoveryPasswordConfirmPlaceholder')}
        value={again}
        onChangeText={setAgain}
        autoComplete="new-password"
        testID="recovery-password-again"
      />
      <Note tone="error" testID="recovery-error">
        {error}
      </Note>
      <Button
        title={title}
        busy={busy}
        disabled={!password || !again}
        onPress={() => void submit()}
        testID="save-recovery-password"
      />
    </>
  );
}

/** Offers the old keys where there is a backup, and to make one where a conversation is encrypted. */
export function RecoveryPrompt() {
  const { t } = useTranslation('e2ee');
  const wanted = useE2EEStore((s) => s.showRecoveryPrompt);
  const welcomed = useAuthStore((s) => s.user?.has_seen_welcome);
  const close = useE2EEStore((s) => s.dismissRecoveryPrompt);
  return (
    <Sheet open={wanted && !!welcomed} onClose={close} title={t('recoveryPromptTitle')}>
      <Form>
        <Choices />
      </Form>
    </Sheet>
  );
}

function Choices() {
  const { t } = useTranslation('e2ee');
  const exists = useE2EEStore((s) => s.hasRecoveryBackup);
  const close = useE2EEStore((s) => s.dismissRecoveryPrompt);
  const save = useE2EEStore((s) => s.completeRecoverySetup);
  const [view, setView] = useState<'choice' | 'restore' | 'new'>('choice');

  if (view === 'choice')
    return (
      <>
        <Note>{t(exists ? 'recoveryPromptDescriptionRestore' : 'recoveryPromptDescription')}</Note>
        <Note>{t('recoveryPromptHint')}</Note>
        {exists && (
          <Button
            title={t('restoreFromRecovery')}
            onPress={() => setView('restore')}
            testID="recovery-restore"
          />
        )}
        <Button
          title={t(exists ? 'recoveryPromptContinueNewKeys' : 'recoveryPromptSetPassword')}
          kind={exists ? 'plain' : 'primary'}
          onPress={() => setView('new')}
          testID="recovery-new"
        />
        <Button
          title={t('recoveryPromptDismiss')}
          kind="plain"
          onPress={close}
          testID="recovery-later"
        />
      </>
    );
  return (
    <>
      {view === 'restore' ? (
        <Restore onDone={close} />
      ) : (
        <>
          <Note>{t('recoveryPasswordDescription')}</Note>
          <NewPassword title={t('setRecoveryPassword')} save={save} />
        </>
      )}
      <Button
        title={t('setupBackToChoice')}
        kind="plain"
        onPress={() => setView('choice')}
        testID="recovery-back"
      />
    </>
  );
}

function Restore({ onDone }: { onDone: () => void }) {
  const { t } = useTranslation('e2ee');
  const toast = useToastStore((s) => s.addToast);
  const restore = useE2EEStore((s) => s.restoreFromRecovery);
  const [password, setPassword] = useState('');
  const [failed, setFailed] = useState(false);
  const [busy, run] = useTask();
  const submit = () =>
    run(async () => {
      setFailed(false);
      // Not held to today's rules: it may be older than they are.
      if (!(await restore(password.trim()))) return setFailed(true);
      onDone();
      toast('success', t('restoreSuccess'));
    });
  return (
    <>
      <Note>{t('restoreDescription')}</Note>
      <PasswordField
        label={t('recoveryPasswordPlaceholder')}
        value={password}
        onChangeText={setPassword}
        testID="restore-password"
      />
      <Note tone="error" testID="restore-error">
        {failed && t('restoreInvalidPassword')}
      </Note>
      <Button
        title={t('restoreButton')}
        busy={busy}
        disabled={!password.trim()}
        onPress={() => void submit()}
        testID="restore-keys"
      />
    </>
  );
}
