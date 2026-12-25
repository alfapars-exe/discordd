import { useState } from 'react';
import { Linking, Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  beginMFA,
  cancelMFA,
  confirmMFA,
  disableMFA,
  getMFAStatus,
  regenerateMFA,
  type MFASetup,
} from '../../../../client/src/api/mfa';
import { useConfirm } from '../../../../client/src/hooks/useConfirm';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { APIResponse } from '../../../../client/src/types';
import { Button } from '../../ui/controls';
import { radius, space, themed } from '../../ui/theme';
import { useLoad, useOwner, useTask } from '../hooks';
import { ExactField, Form, Loaded, Note, PasswordField } from '../parts';
import { QrImage } from './QrImage';

const problems: Record<string, string> = {
  MFA_INVALID: 'mfa.invalid',
  MFA_RATE_LIMITED: 'mfa.rateLimited',
  ACCOUNT_MISMATCH: 'securityAccountChanged',
};

export function Mfa() {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { id, current } = useOwner();
  const { data: status, setData: setStatus, loading, failed, refresh } = useLoad(getMFAStatus);
  const [setup, setSetup] = useState<MFASetup>();
  const [codes, setCodes] = useState<string[]>();
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  /** Sends one request; clears the fields when it worked. */
  const ask = <T,>(request: () => Promise<APIResponse<T>>, done: (data: T) => void) =>
    run(async () => {
      setError('');
      const result = await request();
      if (!current()) return;
      if (!result.success || !result.data) {
        setError(t(problems[result.code ?? ''] ?? 'mfa.operationError'));
        return;
      }
      setPassword('');
      setCode('');
      done(result.data);
    });

  const showCodes = ({ recovery_codes }: { recovery_codes: string[] }) => {
    setSetup(undefined);
    setCodes(recovery_codes);
    setStatus({ enabled: true, recovery_remaining: recovery_codes.length });
  };
  const disable = async () => {
    const sure = await confirm({
      title: t('mfa.disable'),
      message: t('mfa.disableWarning'),
      confirmLabel: t('mfa.confirmDisable'),
      cancelLabel: t('mfa.keepEnabled'),
      danger: true,
    });
    if (sure && current()) await ask(() => disableMFA(id, password, code.trim()), setStatus);
  };

  if (codes) {
    return (
      <Form>
        <Note>{t('mfa.saveCodes')}</Note>
        <Secret label={t('mfa.recoveryCodes')} text={codes.join('\n')} testID="recovery-codes" />
        <Button
          title={t('mfa.codesSaved')}
          onPress={() => setCodes(undefined)}
          testID="codes-saved"
        />
      </Form>
    );
  }

  const known = status && !failed;
  return (
    <Form>
      <Note>{t('mfa.description')}</Note>
      {known && (
        <Note tone={status.enabled ? 'good' : 'plain'} testID="mfa-state">
          {status.enabled
            ? t('mfa.enabled', { count: status.recovery_remaining })
            : t('mfa.disabled')}
        </Note>
      )}

      {setup && (
        <>
          <Note>{t('phone:account.scanCode')}</Note>
          <QrImage text={setup.uri} label={t('phone:account.qrCode')} testID="mfa-qr" />
          <Note>{t('mfa.setupInstructions')}</Note>
          <Secret label={t('mfa.setupKey')} text={setup.secret} testID="mfa-secret" />
          <Button
            title={t('phone:account.openAuthenticator')}
            kind="plain"
            onPress={() => {
              Linking.openURL(setup.uri).catch(() => setError(t('phone:account.noAuthenticator')));
            }}
            testID="open-authenticator"
          />
          <Note>{t('mfa.setupExpiry')}</Note>
        </>
      )}
      {known && !setup && (
        <PasswordField
          label={t('currentPassword')}
          value={password}
          onChangeText={setPassword}
          testID="proof-password"
        />
      )}
      {(setup || (known && status.enabled)) && (
        <ExactField
          label={t('mfa.code')}
          value={code}
          onChangeText={setCode}
          autoComplete="one-time-code"
          maxLength={64}
          testID="proof-code"
        />
      )}
      <Note tone="error" testID="error">
        {error}
      </Note>

      {setup && (
        <>
          <Button
            title={t('mfa.confirm')}
            busy={busy}
            disabled={!code.trim()}
            onPress={() => void ask(() => confirmMFA(id, setup.setup_id, code.trim()), showCodes)}
            testID="mfa-confirm"
          />
          <Button
            title={t('mfa.cancelSetup')}
            kind="plain"
            disabled={busy}
            onPress={() =>
              void ask(
                () => cancelMFA(id, setup.setup_id),
                () => setSetup(undefined),
              )
            }
            testID="mfa-cancel"
          />
        </>
      )}
      {known && !setup && !status.enabled && (
        <Button
          title={t('mfa.begin')}
          busy={busy}
          disabled={!password}
          onPress={() => void ask(() => beginMFA(id, password), setSetup)}
          testID="mfa-begin"
        />
      )}
      {known && status.enabled && (
        <>
          <Button
            title={t('mfa.regenerate')}
            busy={busy}
            disabled={!password || !code.trim()}
            onPress={() => void ask(() => regenerateMFA(id, password, code.trim()), showCodes)}
            testID="mfa-regenerate"
          />
          <Button
            title={t('mfa.disable')}
            kind="danger"
            disabled={busy || !password || !code.trim()}
            onPress={() => void disable()}
            testID="mfa-disable"
          />
        </>
      )}
      {!setup && (
        <Loaded
          loading={loading}
          failed={failed}
          error={t('mfa.loadError')}
          refresh={t('mfa.refresh')}
          onRefresh={() => void refresh()}
        />
      )}
    </Form>
  );
}

function Secret({ label, text, testID }: { label: string; text: string; testID: string }) {
  const styles = useStyles();
  const { t } = useTranslation(['common', 'expressions']);
  const toast = useToastStore((s) => s.addToast);
  return (
    <>
      <Note>{label}</Note>
      <Text selectable style={styles.secret} testID={testID}>
        {text}
      </Text>
      <Button
        title={t('expressions:copy')}
        kind="plain"
        onPress={() => {
          navigator.clipboard.writeText(text).then(
            () => toast('success', t('copySuccess')),
            () => toast('error', t('phone:account.copyFailed')),
          );
        }}
        testID={`${testID}-copy`}
      />
    </>
  );
}

const useStyles = themed((theme) => ({
  secret: {
    padding: space[3],
    borderRadius: radius.field,
    backgroundColor: theme.field,
    color: theme.title,
    fontFamily: 'monospace',
    fontSize: 16,
    lineHeight: 26,
  },
}));
